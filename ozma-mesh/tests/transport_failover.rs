//! Failover tests across the mesh transports.
//!
//! Two in-process managers first carry the overlay over WireGuard, then a
//! simulated WireGuard failure drains that link and the guard admits QUIC. A
//! second pair is QUIC-only and loses its direct QUIC socket, so the
//! direct-first/TURN-second connector takes over through a fake TURN server.
//! Explicit `wg`/`quic` preferences are asserted to fail rather than switch.

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};

use ozma_mesh::quic_tunnel::{MeshQuicConfig, MeshTlsIdentity, QuicTunnelConfig};
use ozma_mesh::relay::MeshRelayConfig;
use ozma_mesh::{
    MeshError, MeshManager, MeshNode, MeshTransport, MeshTransportPreference, WgPrivateKey,
};
use ozma_turn::test_server::{TestServerConfig, TestTurnServer};
use ozma_turn::{TurnConfig, TurnCredentials, TurnTransport};
use tokio::net::UdpSocket;
use tokio::sync::Notify;
use tokio::task::JoinHandle;

fn node(id: &str, mesh_ip: &str) -> (MeshNode, WgPrivateKey) {
    MeshNode::generate(id, mesh_ip, 0)
}

fn relay_config(server: &TestTurnServer) -> MeshRelayConfig {
    MeshRelayConfig {
        server: server.turn_server(TurnTransport::Udp),
        credentials: TurnCredentials::new("test-user", "test-password"),
        turn: TurnConfig::default()
            .with_request_timeout(Duration::from_millis(500))
            .with_request_retries(1),
    }
}

async fn manager(
    node: MeshNode,
    key: WgPrivateKey,
    preference: MeshTransportPreference,
    relay: Option<MeshRelayConfig>,
) -> MeshManager {
    let config = MeshQuicConfig::new(
        MeshTlsIdentity::generate(&node.id).expect("mesh QUIC identity"),
        SocketAddr::from(([127, 0, 0, 1], 0)),
        QuicTunnelConfig {
            handshake_timeout: Duration::from_secs(2),
            ..QuicTunnelConfig::default()
        },
        relay,
    );
    MeshManager::new_with_capabilities_signer_transport_and_quic(
        node,
        key,
        Vec::new(),
        None,
        preference,
        Some(config),
    )
    .await
    .expect("create mesh manager")
}

fn peer_record(base: &MeshNode, manager: &MeshManager, transports: &[MeshTransport]) -> MeshNode {
    let mut peer = base.clone();
    peer.wg_port = manager.wg_port();
    peer.mesh_transports = transports.to_vec();
    peer.mesh_quic_port = manager.quic_port().expect("QUIC listener port");
    peer.mesh_quic_fingerprint = manager.quic_fingerprint();
    peer.mesh_quic_relay_endpoint = manager
        .quic_relay_endpoint()
        .map(|endpoint| endpoint.to_string());
    peer
}

fn ipv4_packet(tag: u8, source: [u8; 4], destination: [u8; 4]) -> Vec<u8> {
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
        .expect("timed out waiting for a mesh packet")
        .expect("packet channel closed")
}

async fn wait_established(manager: &MeshManager, peer_id: &str) {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let statuses = manager.peer_statuses().await;
        if statuses
            .iter()
            .any(|status| status.node.id == peer_id && status.established)
        {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "peer {peer_id} never established"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

#[tokio::test]
async fn wireguard_failure_drains_then_quic_takes_over() {
    let (node_a, key_a) = node("failover-a", "10.200.91.1");
    let (node_b, key_b) = node("failover-b", "10.200.91.2");
    let manager_b = manager(node_b.clone(), key_b, MeshTransportPreference::Auto, None).await;
    let manager_a = manager(node_a.clone(), key_a, MeshTransportPreference::Auto, None).await;

    let both = [MeshTransport::WireGuard, MeshTransport::Quic];
    let peer_b = peer_record(&node_b, &manager_b, &both);
    let peer_a = peer_record(&node_a, &manager_a, &both);
    manager_a.trust_quic_peer(&peer_b).unwrap();
    manager_b.trust_quic_peer(&peer_a).unwrap();

    manager_a
        .add_peer_with_endpoint(
            peer_b,
            SocketAddr::from(([127, 0, 0, 1], manager_b.wg_port())),
        )
        .await
        .expect("A adds B");
    manager_b
        .add_peer_with_endpoint(
            peer_a,
            SocketAddr::from(([127, 0, 0, 1], manager_a.wg_port())),
        )
        .await
        .expect("B adds A");

    assert_eq!(
        manager_a.active_transport("failover-b"),
        Some(MeshTransport::WireGuard),
        "auto selects WireGuard when both peers support it"
    );
    manager_a.start().await.unwrap();
    manager_b.start().await.unwrap();
    tokio::time::sleep(Duration::from_millis(50)).await;
    manager_a.initiate_handshake("failover-b").await.unwrap();
    wait_established(&manager_a, "failover-b").await;
    wait_established(&manager_b, "failover-a").await;

    let mut receiver_b = manager_b.take_packet_receiver().expect("B packet receiver");
    let first = ipv4_packet(0x11, [10, 200, 91, 1], [10, 200, 91, 2]);
    manager_a.send_ipv4(&first).await.unwrap();
    assert_eq!(received(&mut receiver_b).await, first);

    let selected = manager_a
        .failover_transport("failover-b", MeshTransport::WireGuard)
        .await
        .expect("WireGuard failure fails over to QUIC");
    assert_eq!(selected, MeshTransport::Quic);
    assert_eq!(
        manager_a.active_transport("failover-b"),
        Some(MeshTransport::Quic),
        "the guard exposes exactly one active transport"
    );

    let after_a = ipv4_packet(0x22, [10, 200, 91, 1], [10, 200, 91, 2]);
    manager_a.send_ipv4(&after_a).await.unwrap();
    assert_eq!(received(&mut receiver_b).await, after_a);

    // B follows once its own WireGuard link is declared failed. Both ends now
    // carry the overlay over QUIC and packets continue in both directions.
    let selected = manager_b
        .failover_transport("failover-a", MeshTransport::WireGuard)
        .await
        .expect("B fails over to QUIC");
    assert_eq!(selected, MeshTransport::Quic);
    let mut receiver_a = manager_a.take_packet_receiver().expect("A packet receiver");
    let after_b = ipv4_packet(0x33, [10, 200, 91, 2], [10, 200, 91, 1]);
    manager_b.send_ipv4(&after_b).await.unwrap();
    assert_eq!(received(&mut receiver_a).await, after_b);

    assert_eq!(
        manager_a.active_transport("failover-b"),
        Some(MeshTransport::Quic)
    );
    assert_eq!(
        manager_b.active_transport("failover-a"),
        Some(MeshTransport::Quic)
    );

    manager_a.shutdown().await;
    manager_b.shutdown().await;
}

struct UdpProxy {
    addr: SocketAddr,
    stop: Arc<Notify>,
    task: JoinHandle<()>,
}

impl UdpProxy {
    async fn start(target: SocketAddr) -> Self {
        let socket = UdpSocket::bind("127.0.0.1:0").await.expect("proxy bind");
        let addr = socket.local_addr().expect("proxy address");
        let stop = Arc::new(Notify::new());
        let stop_task = Arc::clone(&stop);
        let task = tokio::spawn(async move {
            let mut client = None;
            let mut buffer = vec![0u8; 65_535];
            loop {
                tokio::select! {
                    _ = stop_task.notified() => break,
                    result = socket.recv_from(&mut buffer) => {
                        let Ok((length, source)) = result else { break };
                        let destination = match client {
                            Some(peer) if source == peer => target,
                            Some(peer) if source == target => peer,
                            _ => {
                                client = Some(source);
                                target
                            }
                        };
                        let _ = socket.send_to(&buffer[..length], destination).await;
                    }
                }
            }
        });
        Self { addr, stop, task }
    }

    async fn stop(self) {
        self.stop.notify_one();
        let _ = self.task.await;
    }
}

#[tokio::test]
async fn direct_quic_failure_falls_back_to_turn_relayed_quic() {
    let turn = TestTurnServer::start_udp_with(TestServerConfig::default()).await;
    let relay = relay_config(&turn);
    let (node_a, key_a) = node("relayfail-a", "10.200.92.1");
    let (node_b, key_b) = node("relayfail-b", "10.200.92.2");
    let manager_b = manager(
        node_b.clone(),
        key_b,
        MeshTransportPreference::Auto,
        Some(relay.clone()),
    )
    .await;
    let manager_a = manager(
        node_a.clone(),
        key_a,
        MeshTransportPreference::Auto,
        Some(relay),
    )
    .await;
    assert!(
        manager_b.quic_relay_endpoint().is_some(),
        "B advertises a relay only after its allocation succeeded"
    );

    // A reaches B's direct listener through a disposable UDP proxy. Stopping
    // the proxy is the simulated direct-socket failure.
    let proxy = UdpProxy::start(SocketAddr::from((
        [127, 0, 0, 1],
        manager_b.quic_port().expect("B QUIC port"),
    )))
    .await;

    let quic_only = [MeshTransport::Quic];
    let mut peer_b = peer_record(&node_b, &manager_b, &quic_only);
    peer_b.mesh_quic_port = proxy.addr.port();
    let peer_a = peer_record(&node_a, &manager_a, &quic_only);
    manager_a.trust_quic_peer(&peer_b).unwrap();
    manager_b.trust_quic_peer(&peer_a).unwrap();

    manager_a
        .add_peer_with_endpoint(
            peer_b,
            SocketAddr::from(([127, 0, 0, 1], manager_b.wg_port())),
        )
        .await
        .expect("A adds B over direct QUIC through the proxy");
    manager_b
        .add_peer_with_endpoint(
            peer_a,
            SocketAddr::from(([127, 0, 0, 1], manager_a.wg_port())),
        )
        .await
        .expect("B adds A over direct QUIC");
    manager_a.start().await.unwrap();
    manager_b.start().await.unwrap();

    let mut receiver_b = manager_b.take_packet_receiver().expect("B packet receiver");
    let direct = ipv4_packet(0x44, [10, 200, 92, 1], [10, 200, 92, 2]);
    manager_a.send_ipv4(&direct).await.unwrap();
    assert_eq!(received(&mut receiver_b).await, direct);

    proxy.stop().await;

    let selected = manager_a
        .failover_transport("relayfail-b", MeshTransport::Quic)
        .await
        .expect("a QUIC-only peer re-dials through TURN after the direct socket fails");
    assert_eq!(selected, MeshTransport::Quic);
    tokio::time::sleep(Duration::from_millis(100)).await;

    let relayed = ipv4_packet(0x55, [10, 200, 92, 1], [10, 200, 92, 2]);
    manager_a.send_ipv4(&relayed).await.unwrap();
    assert_eq!(received(&mut receiver_b).await, relayed);

    manager_a.shutdown().await;
    manager_b.shutdown().await;
}

#[tokio::test]
async fn explicit_transport_preferences_never_fail_over_silently() {
    let (node, key) = node("pinned-node", "10.200.93.1");
    let manager = manager(node, key, MeshTransportPreference::WireGuard, None).await;
    let mut peer = MeshNode::generate("pinned-peer", "10.200.93.2", 51_820).0;
    peer.mesh_transports = vec![MeshTransport::WireGuard, MeshTransport::Quic];
    manager
        .add_peer_with_endpoint(peer, SocketAddr::from(([127, 0, 0, 1], 51_820)))
        .await
        .expect("WireGuard peer");
    assert_eq!(
        manager.active_transport("pinned-peer"),
        Some(MeshTransport::WireGuard)
    );

    let error = manager
        .failover_transport("pinned-peer", MeshTransport::WireGuard)
        .await
        .unwrap_err();
    assert!(
        matches!(error, MeshError::TransportConflict(_)),
        "an explicit wg preference must not switch to QUIC: {error:?}"
    );
    assert_eq!(
        manager.active_transport("pinned-peer"),
        Some(MeshTransport::WireGuard)
    );
    manager.shutdown().await;
}
