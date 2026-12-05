// SPDX-License-Identifier: AGPL-3.0-only
//! Namespace-driven direct/TURN fallback probe for the live NAT matrix.
//!
//! `scripts/transport-live-matrix.sh nat` creates client/router/node network
//! namespaces, then runs this test binary twice: a server role inside the node
//! namespace and a client role inside the client namespace. The state directory
//! (`OZMA_LIVE_NAT_STATE`) carries the bound address and DER certificate
//! between the two processes.
//!
//! Roles (`OZMA_LIVE_NAT_ROLE`):
//! - `server-direct` / `server-relay` — bind and echo one control message.
//! - `client-direct` — connect to the node's direct address and echo.
//! - `client-direct-blocked` — assert the direct connection fails after the
//!   router drops the node's QUIC UDP port.
//! - `client-relay` — connect through a real coturn allocation.
//!
//! `OZMA_LIVE_NAT_FAMILY=ipv6` binds the direct listener on `[::]` and uses
//! the advertised IPv6 address; the TURN URL carries the IPv6 server address.
//! The test is `#[ignore]`d and skips when the role is unset, so a normal
//! `cargo test` never depends on namespaces or root.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::path::PathBuf;
use std::time::Duration;

use bytes::Bytes;
use ozma_transport::{
    ChannelId, ChannelMap, QuicClient, QuicConfig, QuicServer, SelfSignedCertificate,
    SessionTransport, TransportEvent,
};
use ozma_turn::TurnRelayConfig;

const STEP_TIMEOUT: Duration = Duration::from_secs(30);

fn state_dir() -> PathBuf {
    PathBuf::from(std::env::var_os("OZMA_LIVE_NAT_STATE").expect("OZMA_LIVE_NAT_STATE must be set"))
}

fn write_state(name: &str, bytes: &[u8]) {
    let path = state_dir().join(name);
    let tmp = state_dir().join(format!(".{name}.tmp"));
    std::fs::write(&tmp, bytes).expect("write NAT state file");
    std::fs::rename(tmp, path).expect("publish NAT state file");
}

fn read_state(name: &str) -> Vec<u8> {
    let path = state_dir().join(name);
    for _ in 0..600 {
        match std::fs::read(&path) {
            Ok(bytes) => return bytes,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                std::thread::sleep(Duration::from_millis(100));
            }
            Err(error) => panic!("read NAT state file {}: {error}", path.display()),
        }
    }
    panic!("timed out waiting for NAT state file {}", path.display());
}

fn read_addr(name: &str) -> SocketAddr {
    String::from_utf8(read_state(name))
        .expect("NAT address is UTF-8")
        .trim()
        .parse()
        .expect("NAT address is IP:PORT")
}

async fn wait_for(transport: &mut ozma_transport::QuicTransport, channel: ChannelId) -> Bytes {
    tokio::time::timeout(STEP_TIMEOUT, async {
        match transport.recv().await {
            TransportEvent::Payload {
                channel: got,
                payload,
            } if got == channel => payload,
            other => panic!("unexpected transport event: {other:?}"),
        }
    })
    .await
    .expect("timed out waiting for a NAT-path echo")
}

fn config() -> QuicConfig {
    QuicConfig::default().with_handshake_timeout(Duration::from_secs(10))
}

fn family() -> &'static str {
    match std::env::var("OZMA_LIVE_NAT_FAMILY").as_deref() {
        Ok("ipv6") => "ipv6",
        _ => "ipv4",
    }
}

async fn server_direct() {
    let port: u16 = std::env::var("OZMA_LIVE_NAT_PORT")
        .expect("OZMA_LIVE_NAT_PORT must be set")
        .parse()
        .expect("OZMA_LIVE_NAT_PORT is a port");
    let bind = if family() == "ipv6" {
        SocketAddr::new(IpAddr::V6(Ipv6Addr::UNSPECIFIED), port)
    } else {
        SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), port)
    };
    let server = QuicServer::bind(bind).expect("bind the direct QUIC server in the node namespace");
    let bound = server.local_addr().expect("direct listener address");
    let address = match bound.ip() {
        std::net::IpAddr::V4(ip) if ip.is_unspecified() => {
            let advertise: std::net::IpAddr = std::env::var("OZMA_LIVE_NAT_ADVERTISE_IP")
                .expect("OZMA_LIVE_NAT_ADVERTISE_IP must be set for a wildcard bind")
                .parse()
                .expect("OZMA_LIVE_NAT_ADVERTISE_IP is an IP address");
            SocketAddr::new(advertise, bound.port())
        }
        std::net::IpAddr::V6(ip) if ip.is_unspecified() => {
            let advertise: std::net::IpAddr = std::env::var("OZMA_LIVE_NAT_ADVERTISE_IP")
                .expect("OZMA_LIVE_NAT_ADVERTISE_IP must be set for a wildcard bind")
                .parse()
                .expect("OZMA_LIVE_NAT_ADVERTISE_IP is an IP address");
            SocketAddr::new(advertise, bound.port())
        }
        _ => bound,
    };
    write_state("direct.addr", address.to_string().as_bytes());
    write_state("cert.der", server.certificate_der());
    eprintln!("direct server listening on {address} (bound {bound})");

    let mut transport = tokio::time::timeout(STEP_TIMEOUT, server.accept())
        .await
        .expect("direct accept timed out")
        .expect("accept the direct QUIC connection");
    let request = wait_for(&mut transport, ChannelId::CONTROL).await;
    assert_eq!(request, Bytes::from_static(b"nat-direct"));
    transport
        .send(ChannelId::CONTROL, Bytes::from_static(b"nat-direct-ack"))
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(100)).await;
}

async fn server_relay() {
    let relay = TurnRelayConfig::from_env()
        .expect("OZMA_TURN_* must be valid")
        .expect("OZMA_TURN_SERVERS must be set for the NAT relay row");
    let certificate = SelfSignedCertificate::generate(&["localhost".to_owned()]).unwrap();
    let server =
        QuicServer::bind_relay(&relay, config(), ChannelMap::default_session(), certificate)
            .await
            .expect("bind the relayed QUIC server in the node namespace");
    let address = server.relay_addr().expect("relay listener address");
    write_state("relay.addr", address.to_string().as_bytes());
    write_state("cert.der", server.certificate_der());
    eprintln!("relay server listening on {address}");

    let mut transport = tokio::time::timeout(STEP_TIMEOUT, server.accept())
        .await
        .expect("relayed accept timed out")
        .expect("accept the relayed QUIC connection");
    let request = wait_for(&mut transport, ChannelId::CONTROL).await;
    assert_eq!(request, Bytes::from_static(b"nat-relay"));
    transport
        .send(ChannelId::CONTROL, Bytes::from_static(b"nat-relay-ack"))
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(100)).await;
}

async fn client_direct_blocked() {
    let address = read_addr("direct.addr");
    let certificate = read_state("cert.der");
    let result = tokio::time::timeout(
        Duration::from_secs(15),
        QuicClient::connect_with_config(
            address,
            "localhost",
            certificate,
            QuicConfig::default().with_handshake_timeout(Duration::from_secs(2)),
            ChannelMap::default_session(),
        ),
    )
    .await
    .expect("blocked direct connect did not terminate");
    assert!(
        result.is_err(),
        "direct QUIC unexpectedly succeeded after the router dropped UDP/{address}"
    );
    eprintln!("direct path stayed blocked for {address}");
}

async fn client_direct() {
    let address = read_addr("direct.addr");
    let certificate = read_state("cert.der");
    let mut client = QuicClient::connect_with_config(
        address,
        "localhost",
        certificate,
        config(),
        ChannelMap::default_session(),
    )
    .await
    .expect("connect the direct QUIC client through NAT");
    client
        .send(ChannelId::CONTROL, Bytes::from_static(b"nat-direct"))
        .await
        .unwrap();
    assert_eq!(
        wait_for(&mut client, ChannelId::CONTROL).await,
        Bytes::from_static(b"nat-direct-ack")
    );
    client.close().await.unwrap();
}

async fn client_relay() {
    let address = read_addr("relay.addr");
    let certificate = read_state("cert.der");
    let relay = TurnRelayConfig::from_env()
        .expect("OZMA_TURN_* must be valid")
        .expect("OZMA_TURN_SERVERS must be set for the NAT relay row");
    let mut client = QuicClient::connect_via_relay(
        address,
        &relay,
        "localhost",
        certificate,
        config(),
        ChannelMap::default_session(),
    )
    .await
    .expect("connect the QUIC client through TURN after direct was blocked");
    client
        .send(ChannelId::CONTROL, Bytes::from_static(b"nat-relay"))
        .await
        .unwrap();
    assert_eq!(
        wait_for(&mut client, ChannelId::CONTROL).await,
        Bytes::from_static(b"nat-relay-ack")
    );
    client.close().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "driven by scripts/transport-live-matrix.sh nat inside network namespaces"]
async fn live_nat_role() {
    let Ok(role) = std::env::var("OZMA_LIVE_NAT_ROLE") else {
        eprintln!("skipping live NAT role: OZMA_LIVE_NAT_ROLE is not set");
        return;
    };
    match role.as_str() {
        "server-direct" => server_direct().await,
        "server-relay" => server_relay().await,
        "client-direct" => client_direct().await,
        "client-direct-blocked" => client_direct_blocked().await,
        "client-relay" => client_relay().await,
        other => panic!("unknown OZMA_LIVE_NAT_ROLE: {other}"),
    }
}
