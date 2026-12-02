//! End-to-end QUIC mesh manager tests: two in-process nodes bind real QUIC
//! listeners, authenticate with certificate pins, and exchange IPv4 packets
//! without WireGuard or a kernel module.

use std::net::{Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use ozma_mesh::{
    MeshCa, MeshError, MeshManager, MeshNode, MeshQuicConfig, MeshQuicTrustMode, MeshTlsIdentity,
    MeshTransport, MeshTransportPreference, QuicTunnelConfig, WgPrivateKey,
};

fn node(id: &str, mesh_ip: &str) -> (MeshNode, WgPrivateKey) {
    let key = WgPrivateKey::generate();
    let mut node = MeshNode::generate(id, mesh_ip, 0).0;
    node.wg_pubkey = key.public_key();
    (node, key)
}

async fn manager(node: MeshNode, key: WgPrivateKey, identity: MeshTlsIdentity) -> MeshManager {
    manager_with_preference(node, key, identity, MeshTransportPreference::Auto).await
}

async fn manager_with_preference(
    node: MeshNode,
    key: WgPrivateKey,
    identity: MeshTlsIdentity,
    preference: MeshTransportPreference,
) -> MeshManager {
    MeshManager::new_with_capabilities_signer_transport_and_quic(
        node,
        key,
        Vec::new(),
        None,
        preference,
        Some(MeshQuicConfig::new(
            identity,
            SocketAddr::from(([127, 0, 0, 1], 0)),
            QuicTunnelConfig::default(),
            None,
        )),
    )
    .await
    .expect("create QUIC mesh manager")
}

fn peer_record(
    base: &MeshNode,
    manager: &MeshManager,
    fingerprint: Option<String>,
    transport: MeshTransport,
) -> MeshNode {
    let mut peer = base.clone();
    peer.wg_port = 51_820;
    peer.mesh_transports = vec![transport];
    peer.mesh_quic_port = manager.quic_port().expect("QUIC listener port");
    peer.mesh_quic_fingerprint = fingerprint;
    peer
}

fn ipv4_packet(source: [u8; 4], destination: [u8; 4], tag: u8) -> Vec<u8> {
    let mut packet = vec![tag; 64];
    packet[0] = 0x45;
    packet[2..4].copy_from_slice(&64u16.to_be_bytes());
    packet[8] = 64;
    packet[9] = 17;
    packet[12..16].copy_from_slice(&source);
    packet[16..20].copy_from_slice(&destination);
    packet
}

async fn received(receiver: &mut tokio::sync::mpsc::Receiver<Vec<u8>>) -> Vec<u8> {
    tokio::time::timeout(Duration::from_secs(5), receiver.recv())
        .await
        .expect("timed out waiting for a QUIC mesh packet")
        .expect("packet channel closed")
}

#[tokio::test]
async fn two_nodes_exchange_ipv4_packets_over_quic_without_wireguard() {
    let (node_a, key_a) = node("node-a", "10.200.77.1");
    let (node_b, key_b) = node("node-b", "10.200.77.2");

    let manager_b = manager(
        node_b.clone(),
        key_b,
        MeshTlsIdentity::generate("node-b").unwrap(),
    )
    .await;
    let manager_a = manager(
        node_a.clone(),
        key_a,
        MeshTlsIdentity::generate("node-a").unwrap(),
    )
    .await;
    assert_eq!(
        manager_a.node().mesh_quic_port,
        manager_a.quic_port().unwrap(),
        "the advertised port is the bound listener port"
    );
    assert_eq!(
        manager_a.node().mesh_quic_fingerprint,
        manager_a.quic_fingerprint()
    );
    assert!(manager_a
        .node()
        .mesh_transports
        .contains(&MeshTransport::Quic));

    let peer_b = peer_record(
        &node_b,
        &manager_b,
        manager_b.quic_fingerprint(),
        MeshTransport::Quic,
    );
    let peer_a = peer_record(
        &node_a,
        &manager_a,
        manager_a.quic_fingerprint(),
        MeshTransport::Quic,
    );

    manager_a.trust_quic_peer(&peer_b).expect("A trusts B");
    manager_b.trust_quic_peer(&peer_a).expect("B trusts A");

    manager_a
        .add_peer_with_endpoint(peer_b, SocketAddr::from(([127, 0, 0, 1], 51820)))
        .await
        .expect("A adds B over QUIC");
    assert!(
        manager_a.peer_statuses().await[0].established,
        "A's outbound QUIC link should be established before B dials"
    );
    manager_b
        .add_peer_with_endpoint(peer_a, SocketAddr::from(([127, 0, 0, 1], 51820)))
        .await
        .expect("B adds A over QUIC");

    assert_eq!(
        manager_a.active_transport("node-b"),
        Some(MeshTransport::Quic)
    );
    assert_eq!(
        manager_b.active_transport("node-a"),
        Some(MeshTransport::Quic)
    );
    let a_status = manager_a.peer_statuses().await;
    assert!(
        a_status[0].established,
        "A's outbound QUIC link should be established: {a_status:?}"
    );

    let mut receiver_b = manager_b.take_packet_receiver().expect("B packet receiver");
    let mut receiver_a = manager_a.take_packet_receiver().expect("A packet receiver");

    let to_b = ipv4_packet([10, 200, 77, 1], [10, 200, 77, 2], 0x11);
    manager_a.send_ipv4(&to_b).await.expect("A sends to B");
    assert_eq!(received(&mut receiver_b).await, to_b);

    let to_a = ipv4_packet([10, 200, 77, 2], [10, 200, 77, 1], 0x22);
    manager_b.send_ipv4(&to_a).await.expect("B sends to A");
    assert_eq!(received(&mut receiver_a).await, to_a);

    let statuses = manager_a.peer_statuses().await;
    assert_eq!(statuses.len(), 1);
    assert!(statuses[0].established, "QUIC link reports established");
    assert!(statuses[0].tx_bytes >= to_b.len());
    assert!(statuses[0].rx_bytes >= to_a.len());

    manager_a.shutdown().await;
    manager_b.shutdown().await;
}

#[tokio::test]
async fn missing_and_wrong_quic_fingerprints_are_typed_errors() {
    let (node_a, key_a) = node("node-a", "10.200.78.1");
    let (node_b, key_b) = node("node-b", "10.200.78.2");
    let manager_b = manager(
        node_b.clone(),
        key_b,
        MeshTlsIdentity::generate("node-b").unwrap(),
    )
    .await;
    let manager_a = manager(
        node_a.clone(),
        key_a,
        MeshTlsIdentity::generate("node-a").unwrap(),
    )
    .await;

    let mut missing = peer_record(&node_b, &manager_b, None, MeshTransport::Quic);
    missing.id = "missing".to_owned();
    let error = manager_a
        .add_peer_with_endpoint(missing, SocketAddr::from(([127, 0, 0, 1], 51820)))
        .await
        .unwrap_err();
    assert!(
        matches!(error, MeshError::TunnelUnauthenticated(_)),
        "missing pin must be typed: {error:?}"
    );

    let wrong = peer_record(
        &node_b,
        &manager_b,
        Some("00".repeat(32)),
        MeshTransport::Quic,
    );
    let error = manager_a
        .add_peer_with_endpoint(wrong, SocketAddr::from(([127, 0, 0, 1], 51820)))
        .await
        .unwrap_err();
    assert!(
        matches!(error, MeshError::TunnelUnauthenticated(_)),
        "wrong pin must be typed: {error:?}"
    );
    assert!(manager_a.list_peers().await.is_empty());
    assert_eq!(manager_a.active_transport("node-b"), None);

    manager_a.shutdown().await;
    manager_b.shutdown().await;
}

#[tokio::test]
async fn selection_prefers_wireguard_but_quic_only_selects_quic() {
    let (node_a, key_a) = node("node-a", "10.200.79.1");
    let (node_b, _) = node("node-b", "10.200.79.2");
    let manager = manager(node_a, key_a, MeshTlsIdentity::generate("node-a").unwrap()).await;

    let mut both = node_b.clone();
    both.mesh_transports = vec![MeshTransport::WireGuard, MeshTransport::Quic];
    assert_eq!(
        manager.select_transport(&both).unwrap(),
        MeshTransport::WireGuard
    );

    let mut quic_only = node_b.clone();
    quic_only.mesh_transports = vec![MeshTransport::Quic];
    assert_eq!(
        manager.select_transport(&quic_only).unwrap(),
        MeshTransport::Quic
    );

    let mut wg_only = node_b;
    wg_only.mesh_transports = vec![MeshTransport::WireGuard];
    let explicit = MeshManager::new_with_capabilities_signer_transport_and_quic(
        MeshNode::generate("explicit", "10.200.79.3", 0).0,
        WgPrivateKey::generate(),
        Vec::new(),
        None,
        MeshTransportPreference::Quic,
        Some(MeshQuicConfig::new(
            MeshTlsIdentity::generate("explicit").unwrap(),
            SocketAddr::from(([127, 0, 0, 1], 0)),
            QuicTunnelConfig::default(),
            None,
        )),
    )
    .await
    .unwrap();
    let error = explicit.select_transport(&wg_only).unwrap_err();
    assert!(matches!(error, MeshError::TransportUnsupported(_)));

    manager.shutdown().await;
    explicit.shutdown().await;
}

#[tokio::test]
async fn transport_switch_still_requires_draining_the_active_link() {
    let (node_a, key_a) = node("node-a", "10.200.80.1");
    let manager = manager(node_a, key_a, MeshTlsIdentity::generate("node-a").unwrap()).await;

    let mut both = MeshNode::generate("node-b", "10.200.80.2", 51820).0;
    both.mesh_transports = vec![MeshTransport::WireGuard, MeshTransport::Quic];
    manager
        .add_discovered_peer_with_endpoint(both.clone(), Vec::new(), Some(Ipv4Addr::LOCALHOST))
        .await
        .expect("WireGuard peer");
    assert_eq!(
        manager.active_transport("node-b"),
        Some(MeshTransport::WireGuard)
    );

    both.mesh_transports = vec![MeshTransport::Quic];
    both.mesh_quic_port = 51821;
    both.mesh_quic_fingerprint = Some("00".repeat(32));
    let error = manager
        .add_discovered_peer_with_endpoint(both, Vec::new(), Some(Ipv4Addr::LOCALHOST))
        .await
        .unwrap_err();
    assert!(
        matches!(error, MeshError::TransportConflict(_)),
        "a switch must drain the old transport first: {error:?}"
    );
    assert_eq!(
        manager.active_transport("node-b"),
        Some(MeshTransport::WireGuard)
    );

    manager.shutdown().await;
}

#[tokio::test]
async fn quic_only_peer_without_a_local_listener_is_a_typed_error() {
    let (node_a, key_a) = node("node-a", "10.200.81.1");
    let manager = MeshManager::new(node_a, key_a)
        .await
        .expect("WireGuard manager");
    let mut peer = MeshNode::generate("quic-only", "10.200.81.2", 51820).0;
    peer.mesh_transports = vec![MeshTransport::Quic];
    peer.mesh_quic_port = 51821;
    peer.mesh_quic_fingerprint = Some("ab".repeat(32));

    let error = manager.add_peer(peer).await.unwrap_err();
    assert!(
        matches!(error, MeshError::TransportUnavailable(_)),
        "no local QUIC listener must be typed: {error:?}"
    );
    manager.shutdown().await;
}

#[test]
fn quic_identities_are_random_and_fingerprints_are_hex() {
    let first = MeshTlsIdentity::generate("node-a").unwrap();
    let second = MeshTlsIdentity::generate("node-a").unwrap();
    assert_eq!(first.fingerprint().len(), 64);
    assert!(first
        .fingerprint()
        .chars()
        .all(|character| character.is_ascii_hexdigit()));
    assert_ne!(first.fingerprint(), second.fingerprint());
}

#[tokio::test]
async fn manager_rotates_a_ca_issued_identity_and_persists_it() {
    let root = std::env::temp_dir().join(format!(
        "ozma-mesh-manager-ca-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let ca_dir = root.join("ca");
    let identity_dir = root.join("identity");
    let ca = Arc::new(MeshCa::load_or_create(&ca_dir).expect("CA"));
    let identity =
        MeshTlsIdentity::load_or_create_issued(&identity_dir, "node-a", &ca).expect("CA identity");
    let (node, key) = node("node-a", "10.200.82.1");
    let mut config = MeshQuicConfig::new(
        identity.clone(),
        SocketAddr::from(([127, 0, 0, 1], 0)),
        QuicTunnelConfig::default(),
        None,
    );
    config.ca_certificate = Some(ca.certificate_der().to_vec());
    config.trusted_ca_fingerprint = Some(ca.fingerprint());
    config.signing_ca = Some(Arc::clone(&ca));
    let manager = MeshManager::new_with_capabilities_signer_transport_and_quic(
        node,
        key,
        Vec::new(),
        None,
        MeshTransportPreference::Quic,
        Some(config),
    )
    .await
    .expect("CA manager");
    assert!(matches!(
        manager.quic_trust_mode(),
        Some(MeshQuicTrustMode::MeshCa { .. })
    ));

    let before = manager.quic_fingerprint().expect("initial fingerprint");
    let rotated = manager.rotate_identity().expect("rotate identity");
    assert_ne!(rotated, before);
    assert_eq!(manager.quic_fingerprint(), Some(rotated.clone()));
    assert_eq!(manager.node().mesh_quic_fingerprint, Some(rotated.clone()));
    let reloaded =
        MeshTlsIdentity::load_or_create_issued(&identity_dir, "node-a", &ca).expect("reload");
    assert_eq!(reloaded.fingerprint(), rotated);

    manager.shutdown().await;
    let _ = std::fs::remove_dir_all(root);
}

#[tokio::test]
async fn manager_rotation_requires_a_signing_ca() {
    let (node, key) = node("node-a", "10.200.83.1");
    let manager = manager(node, key, MeshTlsIdentity::generate("node-a").unwrap()).await;
    let error = manager.rotate_identity().unwrap_err();
    assert!(matches!(error, MeshError::RotationInvalid(_)));
    manager.shutdown().await;
}
