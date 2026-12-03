// SPDX-License-Identifier: AGPL-3.0-only
//! Live TURN acceptance for QUIC mesh tunnels.
//!
//! Drives a real coturn allocation from both peers, with no direct path, and
//! exchanges an inner IPv4 packet. Run through
//! `scripts/transport-live-matrix.sh turn`; the test is `#[ignore]`d and
//! guarded by `OZMA_LIVE_TURN=1`.
//!
//! Environment:
//! - `OZMA_MESH_RELAY` (for example `turn:127.0.0.1:3478?transport=udp`)
//! - `OZMA_MESH_RELAY_USERNAME` / `OZMA_MESH_RELAY_PASSWORD`

use std::net::SocketAddr;
use std::time::Duration;

use ozma_mesh::quic_tunnel::{
    MeshTlsIdentity, QuicTunnelConfig, QuicTunnelConnector, QuicTunnelListener, TrustedMeshPeer,
};
use ozma_mesh::relay::MeshRelayConfig;
use ozma_mesh::transport::{MeshLink, TunnelDescriptor};
use ozma_mesh::{MeshNode, TURN_RELAY_QUIC_MTU};

fn live_enabled() -> bool {
    std::env::var("OZMA_LIVE_TURN").as_deref() == Ok("1")
}

fn live_relay() -> MeshRelayConfig {
    let mut relay = MeshRelayConfig::from_env()
        .expect("OZMA_MESH_RELAY_* must be valid")
        .expect("OZMA_MESH_RELAY must be set for the live mesh relay test");
    relay.turn = ozma_turn::TurnConfig::default()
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

fn identity(name: &str) -> MeshTlsIdentity {
    let generated =
        rcgen::generate_simple_self_signed(vec![name.to_owned(), "ozma-mesh".to_owned()])
            .expect("generate test certificate");
    MeshTlsIdentity::from_pkcs8(
        generated.cert.der().to_vec(),
        generated.key_pair.serialize_der(),
    )
    .expect("load test identity")
}

fn node(id: &str, mesh_ip: &str) -> MeshNode {
    MeshNode::generate(id, mesh_ip, 0).0
}

fn ipv4_packet(tag: u8, length: usize) -> Vec<u8> {
    assert!(length >= 20, "IPv4 test packet needs a full header");
    let mut packet = vec![tag; length];
    packet[0] = 0x45;
    packet[2..4].copy_from_slice(&(length as u16).to_be_bytes());
    packet[8] = 64;
    packet[9] = 17;
    packet[12..16].copy_from_slice(&[10, 200, 91, 1]);
    packet[16..20].copy_from_slice(&[10, 200, 91, 2]);
    packet
}

async fn recv(link: &dyn MeshLink) -> Vec<u8> {
    tokio::time::timeout(Duration::from_secs(20), link.recv_packet())
        .await
        .expect("timed out receiving a relayed tunnel packet")
        .expect("relayed tunnel receive failed")
}

/// Two mesh peers exchange an inner packet through one real TURN server.
///
/// Run with:
/// `OZMA_LIVE_TURN=1 OZMA_MESH_RELAY=... OZMA_MESH_RELAY_USERNAME=... \
///  OZMA_MESH_RELAY_PASSWORD=... cargo test -p ozma-mesh --test live_turn \
///  -- --ignored --nocapture`
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires a live coturn server; set OZMA_LIVE_TURN=1"]
async fn live_mesh_quic_tunnel_forms_through_a_real_turn_server() {
    if !live_enabled() {
        eprintln!("skipping live mesh TURN test: OZMA_LIVE_TURN != 1");
        return;
    }
    let relay = live_relay();
    eprintln!(
        "live mesh TURN relay via {} ({})",
        relay.server_authority(),
        relay.transport()
    );

    let identity_a = identity("live-relay-node-a");
    let identity_b = identity("live-relay-node-b");
    let node_a = node("live-relay-node-a", "10.200.91.1");
    let node_b = node("live-relay-node-b", "10.200.91.2");
    let config = QuicTunnelConfig {
        mtu: 1200,
        ..QuicTunnelConfig::default()
    };

    let listener =
        QuicTunnelListener::bind_relayed_dynamic(identity_b.clone(), config.clone(), &relay)
            .await
            .expect("bind a mesh listener over the real TURN allocation");
    let relay_endpoint = listener.relay_endpoint().expect("relay endpoint");
    eprintln!("mesh listener relay endpoint: {relay_endpoint}");
    // Both allocations present the TURN server's relay address; TURN
    // permissions are per-IP, so authorize that address rather than a peer IP.
    listener
        .authorize_relay_peer(SocketAddr::new(relay_endpoint.ip(), 1))
        .await
        .expect("authorize the shared relay address");
    listener
        .trust_peer(
            TrustedMeshPeer::new(node_a.clone(), identity_a.fingerprint()).expect("trust peer"),
        )
        .expect("install mesh peer trust");

    let accept = tokio::spawn(async move { listener.accept().await });
    let connector = QuicTunnelConnector::new(identity_a, config).expect("connector");
    let descriptor = TunnelDescriptor::quic(
        relay_endpoint.to_string(),
        identity_b.fingerprint(),
        None,
        1200,
    );
    let client = tokio::time::timeout(
        Duration::from_secs(30),
        connector.connect_via_relay(node_b, &descriptor, &relay),
    )
    .await
    .expect("relayed mesh connect timed out")
    .expect("connect the mesh tunnel through the real TURN relay");
    let server_link = tokio::time::timeout(Duration::from_secs(20), accept)
        .await
        .expect("accept timed out")
        .expect("accept task panicked")
        .expect("accept the relayed mesh link");

    assert!(server_link.is_established());
    assert!(client.mtu() <= usize::from(TURN_RELAY_QUIC_MTU));

    let from_client = ipv4_packet(0x71, 700);
    client.send_packet(&from_client).await.unwrap();
    assert_eq!(recv(&server_link).await, from_client);

    let from_server = ipv4_packet(0x72, 500);
    server_link.send_packet(&from_server).await.unwrap();
    assert_eq!(recv(&client).await, from_server);

    client.close().await.unwrap();
    server_link.close().await.unwrap();
}
