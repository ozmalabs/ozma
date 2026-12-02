//! Relayed QUIC mesh tests: two TURN peers exchange IPv4 packets with no
//! direct path, allocation expiry stays typed, refresh keeps the relay alive,
//! relay endpoints are advertised only after allocation, credentials are
//! redacted, and the director prefers direct QUIC over the relay.

use std::net::SocketAddr;
use std::time::{Duration, SystemTime};

use ozma_mesh::manager::advertisement_properties;
use ozma_mesh::quic_tunnel::{
    MeshQuicConfig, MeshTlsIdentity, QuicTunnelConfig, QuicTunnelConnector, QuicTunnelListener,
    TrustedMeshPeer,
};
use ozma_mesh::relay::{MeshQuicDirector, MeshQuicPath, MeshRelayConfig, TurnRelaySocket};
use ozma_mesh::transport::{MeshLink, TunnelDescriptor};
use ozma_mesh::{MeshError, MeshManager, MeshNode, WgPrivateKey};
use ozma_turn::test_server::{TestServerConfig, TestTurnServer};
use ozma_turn::{TurnConfig, TurnCredentials, TurnError, TurnTransport};
use quinn::udp::Transmit;
use quinn::AsyncUdpSocket;

fn credentials() -> TurnCredentials {
    TurnCredentials::new("test-user", "test-password")
}

fn relay_config(server: &TestTurnServer) -> MeshRelayConfig {
    MeshRelayConfig {
        server: server.turn_server(TurnTransport::Udp),
        credentials: credentials(),
        turn: TurnConfig::default()
            .with_request_timeout(Duration::from_millis(500))
            .with_request_retries(1),
    }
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
    packet[12..16].copy_from_slice(&[10, 200, 90, 1]);
    packet[16..20].copy_from_slice(&[10, 200, 90, 2]);
    packet
}

fn ipv6_packet(tag: u8, length: usize) -> Vec<u8> {
    assert!(length >= 40, "IPv6 test packet needs a full header");
    let mut packet = vec![tag; length];
    packet[0] = 0x60;
    packet[4..6].copy_from_slice(&((length - 40) as u16).to_be_bytes());
    packet[6] = 17;
    packet[7] = 64;
    packet[8..24].copy_from_slice(
        &"2001:db8::1"
            .parse::<std::net::Ipv6Addr>()
            .unwrap()
            .octets(),
    );
    packet[24..40].copy_from_slice(
        &"2001:db8::2"
            .parse::<std::net::Ipv6Addr>()
            .unwrap()
            .octets(),
    );
    packet
}

async fn recv(link: &dyn MeshLink) -> Vec<u8> {
    tokio::time::timeout(Duration::from_secs(5), link.recv_packet())
        .await
        .expect("timed out receiving a relayed tunnel packet")
        .expect("relayed tunnel receive failed")
}

async fn relayed_pair(
    server: &TestTurnServer,
    relay: &MeshRelayConfig,
    config: QuicTunnelConfig,
) -> (ozma_mesh::QuicMeshLink, ozma_mesh::QuicMeshLink, SocketAddr) {
    let identity_a = identity("relay-node-a");
    let identity_b = identity("relay-node-b");
    let node_a = node("relay-node-a", "10.200.90.1");
    let node_b = node("relay-node-b", "10.200.90.2");

    let listener =
        QuicTunnelListener::bind_relayed_dynamic(identity_b.clone(), config.clone(), relay)
            .await
            .expect("bind relayed listener");
    let relay_endpoint = listener.relay_endpoint().expect("relay endpoint");
    // Both allocations use the same fake server, so relayed peers present the
    // server's relay IP as their source. TURN permissions are per-IP.
    listener
        .authorize_relay_peer(SocketAddr::from(([127, 0, 0, 1], 1)))
        .await
        .expect("authorize the shared relay address");
    listener
        .trust_peer(TrustedMeshPeer::new(node_a.clone(), identity_a.fingerprint()).unwrap())
        .expect("trust client");

    let accept = tokio::spawn(async move { listener.accept().await });
    let connector = QuicTunnelConnector::new(identity_a, config).expect("connector");
    let descriptor = TunnelDescriptor::quic(
        relay_endpoint.to_string(),
        identity_b.fingerprint(),
        None,
        1200,
    );
    let client = connector
        .connect_via_relay(node_b, &descriptor, relay)
        .await
        .expect("connect through TURN");
    let server_link = accept.await.expect("accept task").expect("accept");

    let stats = server.stats();
    assert!(stats.channel_binds() >= 2, "both sides channel-bind");
    (client, server_link, relay_endpoint)
}

#[tokio::test]
async fn two_quic_endpoints_exchange_ipv4_through_turn_with_no_direct_path() {
    let server = TestTurnServer::start_udp_with(TestServerConfig::default()).await;
    let relay = relay_config(&server);
    let config = QuicTunnelConfig {
        mtu: 1200,
        ..QuicTunnelConfig::default()
    };
    let (client, server_link, relay_endpoint) = relayed_pair(&server, &relay, config).await;

    assert_eq!(client.transport(), ozma_mesh::MeshTransport::Quic);
    assert!(server_link.is_established());
    // The client endpoint is the allocation's relayed address, not a local
    // direct socket.
    assert_ne!(
        relay_endpoint.ip(),
        client.peer().mesh_ip.parse::<std::net::IpAddr>().unwrap()
    );
    assert!(server_link.mtu() <= 1200);

    let from_client = ipv4_packet(0x51, 700);
    client.send_packet(&from_client).await.unwrap();
    assert_eq!(recv(&server_link).await, from_client);

    let from_server = ipv4_packet(0x52, 500);
    server_link.send_packet(&from_server).await.unwrap();
    assert_eq!(recv(&client).await, from_server);

    client.close().await.unwrap();
    server_link.close().await.unwrap();
}

#[tokio::test]
async fn relayed_ipv6_packets_stay_inside_the_turn_mtu() {
    let server = TestTurnServer::start_udp_with(TestServerConfig::default()).await;
    let relay = relay_config(&server);
    let config = QuicTunnelConfig {
        mtu: 1280,
        ..QuicTunnelConfig::default()
    };
    let (client, server_link, _relay_endpoint) = relayed_pair(&server, &relay, config).await;
    let mtu = client.mtu();
    assert!(
        mtu <= usize::from(ozma_mesh::TURN_RELAY_QUIC_MTU),
        "a relayed QUIC path must never exceed the TURN datagram budget: {mtu}"
    );
    assert_eq!(server_link.mtu(), mtu);

    let boundary = ipv6_packet(0x61, mtu);
    assert_eq!(boundary[0] >> 4, 6);
    client.send_packet(&boundary).await.unwrap();
    assert_eq!(recv(&server_link).await, boundary);

    let oversized = ipv6_packet(0x62, mtu + 1);
    let error = client.send_packet(&oversized).await.unwrap_err();
    match error {
        MeshError::TunnelPacketTooLarge { size, limit } => {
            assert_eq!(size, mtu + 1);
            assert_eq!(limit, mtu);
        }
        other => panic!("expected TunnelPacketTooLarge, got {other:?}"),
    }

    client.close().await.unwrap();
    server_link.close().await.unwrap();
}

#[tokio::test]
async fn allocation_expiry_mid_session_is_typed_and_refresh_keeps_it_alive() {
    let peer = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let peer_addr = peer.local_addr().unwrap();

    // Expiry: a one-second allocation without background refresh.
    let server = TestTurnServer::start_udp_with(TestServerConfig {
        lifetime: 1,
        ..TestServerConfig::default()
    })
    .await;
    let mut relay = relay_config(&server);
    relay.turn = TurnConfig::default()
        .with_lifetime(Duration::from_secs(1))
        .without_auto_refresh()
        .with_request_timeout(Duration::from_millis(500))
        .with_request_retries(1);
    let socket = TurnRelaySocket::allocate(&relay, Some(peer_addr))
        .await
        .expect("allocate expiring socket");
    tokio::time::sleep(Duration::from_millis(1200)).await;
    assert!(socket.is_expired());
    let transmit = Transmit {
        destination: peer_addr,
        ecn: None,
        contents: b"expired",
        segment_size: None,
        src_ip: None,
    };
    let error = socket.try_send(&transmit).expect_err("expired allocation");
    let typed = error
        .get_ref()
        .and_then(|source| source.downcast_ref::<TurnError>());
    assert!(
        matches!(typed, Some(TurnError::Expired)),
        "expected typed TurnError::Expired, got {error:?}"
    );

    // Refresh: a two-second allocation refreshed in the background survives
    // well past its original deadline and still relays.
    let server = TestTurnServer::start_udp_with(TestServerConfig {
        lifetime: 2,
        ..TestServerConfig::default()
    })
    .await;
    let mut relay = relay_config(&server);
    relay.turn = TurnConfig::default()
        .with_lifetime(Duration::from_secs(2))
        .with_refresh_margin(Duration::from_millis(500));
    let socket = TurnRelaySocket::allocate(&relay, Some(peer_addr))
        .await
        .expect("allocate refreshing socket");
    tokio::time::sleep(Duration::from_millis(2600)).await;
    assert!(
        !socket.is_expired(),
        "background refresh must extend the allocation"
    );
    socket
        .try_send(&Transmit {
            destination: peer_addr,
            ecn: None,
            contents: b"still-alive",
            segment_size: None,
            src_ip: None,
        })
        .expect("send after refresh");
    let mut buffer = [0u8; 32];
    let (length, _) = tokio::time::timeout(Duration::from_secs(2), peer.recv_from(&mut buffer))
        .await
        .expect("peer receive timed out")
        .expect("peer receive");
    assert_eq!(&buffer[..length], b"still-alive");
}

fn advertising_node(quic_port: u16) -> MeshNode {
    let mut node = node("advertiser", "10.200.91.1");
    node.mesh_quic_port = quic_port;
    node.mesh_quic_fingerprint = Some(identity("advertiser").fingerprint());
    node
}

#[test]
fn relay_endpoint_is_advertised_only_when_present() {
    let node = advertising_node(51821);
    let properties = advertisement_properties(&node, &[], 51820, &[], None, SystemTime::now())
        .expect("properties");
    assert!(!properties
        .iter()
        .any(|property| property.starts_with("mesh_quic_relay_endpoint=")));

    let mut node = node;
    node.mesh_quic_relay_endpoint = Some("203.0.113.10:50000".to_owned());
    let properties = advertisement_properties(&node, &[], 51820, &[], None, SystemTime::now())
        .expect("properties");
    assert!(properties
        .iter()
        .any(|property| { property == "mesh_quic_relay_endpoint=203.0.113.10:50000" }));

    // A malformed or zero-port relay endpoint is refused, never advertised.
    node.mesh_quic_relay_endpoint = Some("203.0.113.10:0".to_owned());
    assert!(advertisement_properties(&node, &[], 51820, &[], None, SystemTime::now()).is_err());
}

fn manager_quic_config(
    identity: MeshTlsIdentity,
    relay: Option<MeshRelayConfig>,
) -> MeshQuicConfig {
    MeshQuicConfig::new(
        identity,
        SocketAddr::from(([127, 0, 0, 1], 0)),
        QuicTunnelConfig::default(),
        relay,
    )
}

#[tokio::test]
async fn manager_advertises_a_relay_only_after_a_successful_allocation() {
    let server = TestTurnServer::start_udp_with(TestServerConfig::default()).await;
    let relay = relay_config(&server);
    let mut relay_node = node("relay-manager", "10.200.92.1");
    relay_node.wg_pubkey = WgPrivateKey::generate().public_key();
    let manager = MeshManager::new_with_capabilities_signer_transport_and_quic(
        relay_node,
        WgPrivateKey::generate(),
        Vec::new(),
        None,
        ozma_mesh::MeshTransportPreference::Quic,
        Some(manager_quic_config(identity("relay-manager"), Some(relay))),
    )
    .await
    .expect("manager with a relay");
    let endpoint = manager.quic_relay_endpoint().expect("relay endpoint");
    assert_eq!(
        manager.node().mesh_quic_relay_endpoint.as_deref(),
        Some(endpoint.to_string().as_str())
    );
    let properties = advertisement_properties(
        &manager.node(),
        &[],
        manager.wg_port(),
        &[],
        None,
        SystemTime::now(),
    )
    .expect("properties");
    assert!(properties
        .iter()
        .any(|property| property == &format!("mesh_quic_relay_endpoint={endpoint}")));
    manager.shutdown().await;

    // An unreachable TURN server leaves the node direct-only and silent about
    // a relay endpoint.
    let mut failed_node = node("relay-manager-failed", "10.200.92.2");
    failed_node.wg_pubkey = WgPrivateKey::generate().public_key();
    let unavailable = MeshRelayConfig {
        server: ozma_turn::TurnServer {
            host: "127.0.0.1".to_owned(),
            port: 1,
            transport: TurnTransport::Udp,
        },
        credentials: credentials(),
        turn: TurnConfig::default()
            .with_request_timeout(Duration::from_millis(100))
            .with_request_retries(0),
    };
    let manager = MeshManager::new_with_capabilities_signer_transport_and_quic(
        failed_node,
        WgPrivateKey::generate(),
        Vec::new(),
        None,
        ozma_mesh::MeshTransportPreference::Quic,
        Some(manager_quic_config(
            identity("relay-manager-failed"),
            Some(unavailable),
        )),
    )
    .await
    .expect("direct-only manager");
    assert_eq!(manager.quic_relay_endpoint(), None);
    assert_eq!(manager.node().mesh_quic_relay_endpoint, None);
    let properties = advertisement_properties(
        &manager.node(),
        &[],
        manager.wg_port(),
        &[],
        None,
        SystemTime::now(),
    )
    .expect("properties");
    assert!(!properties
        .iter()
        .any(|property| property.starts_with("mesh_quic_relay_endpoint=")));
    manager.shutdown().await;
}

#[test]
fn relay_credentials_are_redacted() {
    let relay = MeshRelayConfig::from_parts(
        "turn:relay.example:3478?transport=udp",
        "session-1",
        "super-secret-password",
    )
    .expect("relay config");
    let debug = format!("{relay:?}");
    assert!(!debug.contains("session-1"));
    assert!(!debug.contains("super-secret-password"));
    assert!(!relay.server_authority().contains("secret"));
}

#[tokio::test]
async fn director_prefers_direct_quic_and_falls_back_to_the_relay() {
    let server = TestTurnServer::start_udp_with(TestServerConfig::default()).await;
    let relay = relay_config(&server);
    let identity_a = identity("director-a");
    let identity_b = identity("director-b");
    let node_a = node("director-a", "10.200.93.1");
    let node_b = node("director-b", "10.200.93.2");
    let config = QuicTunnelConfig {
        mtu: 1200,
        handshake_timeout: Duration::from_secs(3),
        ..QuicTunnelConfig::default()
    };

    // Direct path wins when the listener is reachable.
    let direct_listener = QuicTunnelListener::bind(
        SocketAddr::from(([127, 0, 0, 1], 0)),
        identity_b.clone(),
        vec![TrustedMeshPeer::new(node_a.clone(), identity_a.fingerprint()).unwrap()],
        config.clone(),
    )
    .expect("bind direct listener");
    let direct_endpoint = direct_listener.local_addr().unwrap();
    let direct_accept = tokio::spawn(async move { direct_listener.accept().await });
    let connector = QuicTunnelConnector::new(identity_a.clone(), config.clone()).unwrap();
    let director = MeshQuicDirector {
        connector: &connector,
        relay: Some(&relay),
    };
    let direct_descriptor = TunnelDescriptor::quic(
        direct_endpoint.to_string(),
        identity_b.fingerprint(),
        None,
        1200,
    );
    let (direct_link, path) = director
        .connect(&node_b, Some(&direct_descriptor), None)
        .await
        .expect("direct connect");
    assert_eq!(path, MeshQuicPath::Direct);
    let direct_server = direct_accept.await.unwrap().unwrap();
    direct_link.close().await.unwrap();
    direct_server.close().await.unwrap();

    // A blocked direct path falls back to the relay descriptor.
    let listener_config = QuicTunnelConfig {
        handshake_timeout: Duration::from_secs(10),
        ..config.clone()
    };
    let relayed_listener =
        QuicTunnelListener::bind_relayed_dynamic(identity_b.clone(), listener_config, &relay)
            .await
            .expect("bind relayed listener");
    let relay_endpoint = relayed_listener.relay_endpoint().unwrap();
    relayed_listener
        .authorize_relay_peer(SocketAddr::from(([127, 0, 0, 1], 1)))
        .await
        .expect("authorize relay address");
    relayed_listener
        .trust_peer(TrustedMeshPeer::new(node_a.clone(), identity_a.fingerprint()).unwrap())
        .unwrap();
    let relayed_accept = tokio::spawn(async move { relayed_listener.accept().await });

    let blocked_direct =
        TunnelDescriptor::quic("127.0.0.1:1", identity_b.fingerprint(), None, 1200);
    let relay_descriptor = TunnelDescriptor::quic(
        relay_endpoint.to_string(),
        identity_b.fingerprint(),
        None,
        1200,
    );
    let (relayed_link, path) = director
        .connect(&node_b, Some(&blocked_direct), Some(&relay_descriptor))
        .await
        .expect("relayed connect");
    assert_eq!(path, MeshQuicPath::Relay);
    assert_eq!(path.as_str(), "turn-relayed-quic");
    let relayed_server = relayed_accept.await.unwrap().unwrap();
    let packet = ipv4_packet(0x61, 400);
    relayed_link.send_packet(&packet).await.unwrap();
    assert_eq!(recv(&relayed_server).await, packet);

    // Explicit QUIC with no relay and an unreachable direct path never falls
    // back to WireGuard; it is a typed error.
    let no_relay = MeshQuicDirector {
        connector: &connector,
        relay: None,
    };
    let error = no_relay
        .connect(&node_b, Some(&blocked_direct), None)
        .await
        .unwrap_err();
    assert!(
        matches!(
            error,
            MeshError::TransportUnavailable(_) | MeshError::TunnelError(_)
        ),
        "expected a typed QUIC failure, got {error:?}"
    );

    relayed_link.close().await.unwrap();
    relayed_server.close().await.unwrap();
}
