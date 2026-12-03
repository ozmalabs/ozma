// SPDX-License-Identifier: AGPL-3.0-only
//! Live TURN acceptance for native QUIC sessions.
//!
//! These tests need a real TURN server (coturn) and are driven by
//! `scripts/transport-live-matrix.sh`; they are `#[ignore]`d and additionally
//! guarded by `OZMA_LIVE_TURN=1` so an ordinary `cargo test` neither runs them
//! nor fails when no relay is configured.
//!
//! Environment:
//! - `OZMA_TURN_SERVERS` (for example `turn:127.0.0.1:3478?transport=udp`,
//!   `...?transport=tcp` or `turns:127.0.0.1:5349`)
//! - `OZMA_STUN_SERVERS` (optional, UDP TURN only)
//! - `OZMA_TURN_USERNAME` / `OZMA_TURN_PASSWORD`
//! - `OZMA_TURN_TLS_CA_DER` / `OZMA_TURN_TLS_WRONG_CA_DER` for the TLS rows
//! - `OZMA_CROSS_TURN_SERVERS` / `OZMA_CROSS_TURN_PERMISSION_IP` for the
//!   cross-server permission row
//! - `OZMA_LIVE_TURN_QUOTA=1` for the quota/expiry rows
//!
//! The node and client each allocate a relay on the same TURN server. TURN
//! permissions are per-IP; both allocations present the server's relay address
//! as the peer, which is what the production node listener authorizes.

use std::net::IpAddr;
use std::time::Duration;

use bytes::Bytes;
use ozma_transport::{
    ChannelId, ChannelMap, QuicClient, QuicConfig, QuicServer, SelfSignedCertificate,
    SessionTransport, TransportEvent,
};
use ozma_turn::message::{Class, Message, Method};
use ozma_turn::{
    StunClient, StunServer, TurnClient, TurnConfig, TurnCredentials, TurnRelayConfig, TurnServer,
    TurnTransport,
};

const STEP_TIMEOUT: Duration = Duration::from_secs(20);

fn live_enabled() -> bool {
    std::env::var("OZMA_LIVE_TURN").as_deref() == Ok("1")
}

fn live_relay() -> TurnRelayConfig {
    let mut relay = TurnRelayConfig::from_env()
        .expect("OZMA_TURN_* must be valid")
        .expect("OZMA_TURN_SERVERS must be set for the live TURN test");
    relay.turn = TurnConfig::default()
        .with_request_timeout(Duration::from_secs(5))
        .with_request_retries(3)
        .with_lifetime(Duration::from_secs(120));
    if let Ok(path) = std::env::var("OZMA_TURN_TLS_CA_DER") {
        let ca = std::fs::read(&path)
            .unwrap_or_else(|error| panic!("read TURN TLS CA {path}: {error}"));
        relay.turn = relay.turn.with_tls_root_ca_der(ca);
    }
    relay
}

async fn wait_for(transport: &mut ozma_transport::QuicTransport, channel: ChannelId) -> Bytes {
    tokio::time::timeout(STEP_TIMEOUT, async {
        loop {
            match transport.recv().await {
                TransportEvent::Payload {
                    channel: got,
                    payload,
                } if got == channel => return payload,
                TransportEvent::Closed { reason } => {
                    panic!("transport closed while waiting for {channel}: {reason:?}")
                }
                TransportEvent::Error { error } => panic!("transport error: {error}"),
                _ => continue,
            }
        }
    })
    .await
    .expect("timed out waiting for the relayed session echo")
}

/// One reliable control round trip through two real TURN allocations.
///
/// Run with:
/// `OZMA_LIVE_TURN=1 OZMA_TURN_SERVERS=... OZMA_TURN_USERNAME=... \
///  OZMA_TURN_PASSWORD=... cargo test -p ozma-transport --features turn \
///  --test live_turn -- --ignored --nocapture`
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires a live coturn server; set OZMA_LIVE_TURN=1"]
async fn live_session_quic_echo_over_a_real_turn_server() {
    if !live_enabled() {
        eprintln!("skipping live TURN session test: OZMA_LIVE_TURN != 1");
        return;
    }
    let relay = live_relay();
    eprintln!(
        "live TURN session relay via {} ({})",
        relay.server_authority(),
        relay.transport()
    );

    let config = QuicConfig::default().with_handshake_timeout(Duration::from_secs(10));
    let certificate = SelfSignedCertificate::generate(&["localhost".to_owned()]).unwrap();
    let server = QuicServer::bind_relay(
        &relay,
        config.clone(),
        ChannelMap::default_session(),
        certificate,
    )
    .await
    .expect("bind a QUIC listener over the real TURN allocation");
    assert!(server.relay_lifetime().unwrap().as_secs() > 0);
    let relay_addr = server.relay_addr().expect("relay address");
    let certificate_der = server.certificate_der().to_vec();
    eprintln!("node relay endpoint: {relay_addr}");

    let server_task = tokio::spawn(async move {
        let mut transport = tokio::time::timeout(STEP_TIMEOUT, server.accept())
            .await
            .expect("accept timed out")
            .expect("accept a relayed session");
        let request = wait_for(&mut transport, ChannelId::CONTROL).await;
        assert_eq!(request, Bytes::from_static(b"live-ping-over-relay"));
        transport
            .send(
                ChannelId::CONTROL,
                Bytes::from_static(b"live-pong-over-relay"),
            )
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_millis(100)).await;
    });

    let mut client = tokio::time::timeout(
        STEP_TIMEOUT,
        QuicClient::connect_via_relay(
            relay_addr,
            &relay,
            "localhost",
            certificate_der,
            config,
            ChannelMap::default_session(),
        ),
    )
    .await
    .expect("relayed connect timed out")
    .expect("connect through the real TURN relay");
    assert_eq!(client.remote_address(), relay_addr);
    client
        .send(
            ChannelId::CONTROL,
            Bytes::from_static(b"live-ping-over-relay"),
        )
        .await
        .unwrap();
    assert_eq!(
        wait_for(&mut client, ChannelId::CONTROL).await,
        Bytes::from_static(b"live-pong-over-relay")
    );

    client.close().await.unwrap();
    tokio::time::timeout(Duration::from_secs(5), server_task)
        .await
        .expect("server task timed out")
        .unwrap();
}

/// STUN Binding against the live relay's STUN listener (the coturn port also
/// answers Binding requests). Proves server-reflexive gathering works before a
/// session is offered.
#[tokio::test]
#[ignore = "requires a live coturn server; set OZMA_LIVE_TURN=1"]
async fn live_stun_binding_reports_a_mapped_address() {
    if !live_enabled() {
        eprintln!("skipping live STUN test: OZMA_LIVE_TURN != 1");
        return;
    }
    let Some(value) = std::env::var("OZMA_STUN_SERVERS").ok() else {
        eprintln!("skipping live STUN test: OZMA_STUN_SERVERS is not set");
        return;
    };
    let first = value
        .split(',')
        .map(str::trim)
        .find(|entry| !entry.is_empty())
        .expect("OZMA_STUN_SERVERS has no server");
    let server = StunServer::parse(first).expect("parse OZMA_STUN_SERVERS");
    let binding = StunClient::binding(&server, Duration::from_secs(5))
        .await
        .expect("STUN binding against the live server");
    assert!(binding.mapped_addr.port() != 0);
    eprintln!(
        "live STUN binding via {} mapped {} in {:?}",
        server.authority(),
        binding.mapped_addr,
        binding.rtt
    );
}

/// A wrong credential is a typed authentication failure over every TURN
/// client transport, including TCP and TLS.
#[tokio::test]
#[ignore = "requires a live coturn server; set OZMA_LIVE_TURN=1"]
async fn live_wrong_password_is_a_typed_authentication_failure() {
    if !live_enabled() {
        eprintln!("skipping live TURN auth test: OZMA_LIVE_TURN != 1");
        return;
    }
    let relay = live_relay();
    let wrong = TurnCredentials::new(
        relay.credentials.username.clone(),
        "definitely-the-wrong-password",
    );
    let error = TurnClient::allocate_with_config(
        &relay.server,
        &wrong,
        relay.transport(),
        relay.turn.clone(),
    )
    .await
    .expect_err("a wrong TURN password must not allocate");
    assert!(error.is_authentication_failure(), "{error:?}");
    assert!(!error.to_string().contains("definitely-the-wrong-password"));
    eprintln!("live TURN {} auth rejection: {error}", relay.transport());
}

/// TURN/TCP frames with the STUN header length (and ChannelData length), not
/// an extra two-byte prefix. A raw Binding request gets a framed response.
#[tokio::test]
#[ignore = "requires a live coturn server; set OZMA_LIVE_TURN=1"]
async fn live_tcp_stream_uses_standard_turn_framing() {
    if !live_enabled() {
        eprintln!("skipping live TURN TCP framing test: OZMA_LIVE_TURN != 1");
        return;
    }
    let relay = live_relay();
    if relay.transport() != TurnTransport::Tcp {
        eprintln!(
            "skipping live TURN TCP framing test: transport is {}",
            relay.transport()
        );
        return;
    }
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let mut stream = tokio::net::TcpStream::connect(relay.server.authority())
        .await
        .expect("connect the live TURN TCP listener");
    let request = Message::request(Method::Binding, [0x5a; 12]).encode();
    stream.write_all(&request).await.unwrap();
    stream.flush().await.unwrap();

    let mut header = [0u8; 20];
    tokio::time::timeout(Duration::from_secs(5), stream.read_exact(&mut header))
        .await
        .expect("timed out reading the TURN TCP STUN header")
        .expect("read the TURN TCP STUN header");
    let length = usize::from(u16::from_be_bytes([header[2], header[3]]));
    let mut body = vec![0u8; length];
    tokio::time::timeout(Duration::from_secs(5), stream.read_exact(&mut body))
        .await
        .expect("timed out reading the TURN TCP STUN body")
        .expect("read the TURN TCP STUN body");
    let mut payload = header.to_vec();
    payload.extend_from_slice(&body);
    let response = Message::decode(&payload).expect("decode the framed STUN response");
    assert_eq!(response.class, Class::Success);
}

/// A certificate from an unrelated CA must fail certificate validation; there
/// is no insecure mode in the client.
#[cfg(feature = "turn-tls")]
#[tokio::test]
#[ignore = "requires a live TLS coturn server; set OZMA_LIVE_TURN=1"]
async fn live_tls_wrong_ca_is_rejected() {
    if !live_enabled() {
        eprintln!("skipping live TURN TLS negative test: OZMA_LIVE_TURN != 1");
        return;
    }
    let Ok(path) = std::env::var("OZMA_TURN_TLS_WRONG_CA_DER") else {
        eprintln!("skipping live TURN TLS negative test: OZMA_TURN_TLS_WRONG_CA_DER is not set");
        return;
    };
    let wrong_ca = std::fs::read(&path)
        .unwrap_or_else(|error| panic!("read the wrong TURN TLS CA {path}: {error}"));
    let mut relay = live_relay();
    assert_eq!(relay.transport(), TurnTransport::Tls);
    relay.turn = relay.turn.with_tls_root_ca_der(wrong_ca);
    let error = TurnClient::allocate_with_config(
        &relay.server,
        &relay.credentials,
        relay.transport(),
        relay.turn.clone(),
    )
    .await
    .expect_err("a TURN TLS server must not validate against an unrelated CA");
    assert!(error.is_tls_failure(), "{error:?}");
    assert!(!error.to_string().contains(&relay.credentials.password));
    eprintln!("live TURN TLS wrong-CA rejection: {error}");
}

/// A listener on TURN server A admits a peer whose allocation is on TURN
/// server B. The controller signals B's relay IP as a runtime permission.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires two live coturn servers; set OZMA_CROSS_TURN_SERVERS"]
async fn live_cross_server_turn_permission_admits_peer_relay_ip() {
    if !live_enabled() {
        eprintln!("skipping cross-server TURN test: OZMA_LIVE_TURN != 1");
        return;
    }
    let (Ok(cross_url), Ok(permission_ip)) = (
        std::env::var("OZMA_CROSS_TURN_SERVERS"),
        std::env::var("OZMA_CROSS_TURN_PERMISSION_IP"),
    ) else {
        eprintln!("skipping cross-server TURN test: OZMA_CROSS_TURN_* is not set");
        return;
    };
    let permission_ip: IpAddr = permission_ip.parse().expect("permission IP");
    let username = std::env::var("OZMA_TURN_USERNAME").expect("OZMA_TURN_USERNAME");
    let password = std::env::var("OZMA_TURN_PASSWORD").expect("OZMA_TURN_PASSWORD");
    let cross_server = TurnServer::parse(&cross_url).expect("parse OZMA_CROSS_TURN_SERVERS");
    let cross = TurnRelayConfig::new(
        cross_server,
        TurnCredentials::new(username, password),
    )
    .expect("cross-server relay config");
    let mut listener_relay = live_relay();
    listener_relay.permission_ips = vec![permission_ip];

    let config = QuicConfig::default().with_handshake_timeout(Duration::from_secs(10));
    let certificate = SelfSignedCertificate::generate(&["localhost".to_owned()]).unwrap();
    let server = QuicServer::bind_relay(
        &listener_relay,
        config.clone(),
        ChannelMap::default_session(),
        certificate,
    )
    .await
    .expect("bind the listener on TURN server A");
    let relay_addr = server.relay_addr().expect("listener relay address");
    let certificate_der = server.certificate_der().to_vec();
    eprintln!(
        "cross-server listener on {} authorizes peer relay IP {}",
        listener_relay.server_authority(),
        permission_ip
    );

    let server_task = tokio::spawn(async move {
        let mut transport = tokio::time::timeout(STEP_TIMEOUT, server.accept())
            .await
            .expect("cross-server accept timed out")
            .expect("accept the cross-server relayed session");
        let request = wait_for(&mut transport, ChannelId::CONTROL).await;
        assert_eq!(request, Bytes::from_static(b"cross-server-ping"));
        transport
            .send(
                ChannelId::CONTROL,
                Bytes::from_static(b"cross-server-pong"),
            )
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_millis(100)).await;
    });

    let mut client = tokio::time::timeout(
        STEP_TIMEOUT,
        QuicClient::connect_via_relay(
            relay_addr,
            &cross,
            "localhost",
            certificate_der,
            config,
            ChannelMap::default_session(),
        ),
    )
    .await
    .expect("cross-server relayed connect timed out")
    .expect("connect through TURN server B to the listener on TURN server A");
    client
        .send(ChannelId::CONTROL, Bytes::from_static(b"cross-server-ping"))
        .await
        .unwrap();
    assert_eq!(
        wait_for(&mut client, ChannelId::CONTROL).await,
        Bytes::from_static(b"cross-server-pong")
    );
    client.close().await.unwrap();
    tokio::time::timeout(Duration::from_secs(5), server_task)
        .await
        .expect("cross-server server task timed out")
        .unwrap();
}

/// coturn's per-user and total allocation quotas produce a typed 486/508, and
/// closing an allocation releases the quota.
#[tokio::test]
#[ignore = "requires coturn quota flags; set OZMA_LIVE_TURN_QUOTA=1"]
async fn live_quota_limits_allocations_and_recovers() {
    if std::env::var("OZMA_LIVE_TURN_QUOTA").as_deref() != Ok("1") {
        eprintln!("skipping live TURN quota test: OZMA_LIVE_TURN_QUOTA != 1");
        return;
    }
    let relay = live_relay();
    let first = TurnClient::allocate(&relay.server, &relay.credentials, relay.transport())
        .await
        .expect("first allocation within quota");
    let second = TurnClient::allocate(&relay.server, &relay.credentials, relay.transport())
        .await
        .expect_err("a second allocation over the quota must fail");
    assert!(
        matches!(second.code(), Some(486) | Some(508)),
        "expected a typed quota rejection, got {second:?}"
    );
    assert!(!second.to_string().contains(&relay.credentials.password));
    first.close().await.expect("release the first allocation");
    // coturn marks a zero-lifetime allocation for deletion and reclaims the
    // quota on its next timer tick, not in the Refresh response.
    tokio::time::sleep(Duration::from_millis(1500)).await;
    let third = TurnClient::allocate(&relay.server, &relay.credentials, relay.transport())
        .await
        .expect("quota is released when an allocation closes");
    third.close().await.expect("release the third allocation");
    tokio::time::sleep(Duration::from_millis(1500)).await;
}

/// A refresh after the server-side lifetime lapsed is a typed 437, not a
/// silent success.
#[tokio::test]
#[ignore = "requires coturn max-allocate-lifetime; set OZMA_LIVE_TURN_QUOTA=1"]
async fn live_expired_allocation_refresh_is_a_typed_failure() {
    if std::env::var("OZMA_LIVE_TURN_QUOTA").as_deref() != Ok("1") {
        eprintln!("skipping live TURN expiry test: OZMA_LIVE_TURN_QUOTA != 1");
        return;
    }
    let relay = live_relay();
    let config = TurnConfig::default()
        .with_request_timeout(Duration::from_secs(5))
        .with_request_retries(2)
        .with_lifetime(Duration::from_secs(60))
        .without_auto_refresh();
    let allocation =
        TurnClient::allocate_with_config(&relay.server, &relay.credentials, relay.transport(), config)
            .await
            .expect("allocate under the server lifetime cap");
    tokio::time::sleep(Duration::from_secs(11)).await;
    let error = allocation
        .refresh()
        .await
        .expect_err("refresh after the server lifetime must fail");
    assert_eq!(error.code(), Some(437), "{error:?}");
    assert!(!error.to_string().contains(&relay.credentials.password));
}
