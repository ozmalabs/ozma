//! In-process QUIC mesh tunnel tests: two authenticated endpoints exchange
//! IPv4 packets, enforce the MTU boundary and reject wrong certificate pins.
//!
//! No TUN device, root, or route configuration is needed.

use std::time::Duration;

use ozma_mesh::quic_tunnel::{
    MeshTlsIdentity, QuicTunnelConfig, QuicTunnelConnector, QuicTunnelListener, TrustedMeshPeer,
};
use ozma_mesh::transport::{MeshLink, MeshTransport, TunnelDescriptor};
use ozma_mesh::MeshError;
use ozma_mesh::MeshNode;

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
    packet[12..16].copy_from_slice(&[10, 200, 1, 1]);
    packet[16..20].copy_from_slice(&[10, 200, 2, 1]);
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
        .expect("timed out receiving a tunnel packet")
        .expect("tunnel receive failed")
}

async fn connect_pair(
    config: QuicTunnelConfig,
) -> (
    MeshTlsIdentity,
    MeshTlsIdentity,
    MeshNode,
    MeshNode,
    ozma_mesh::QuicMeshLink,
    ozma_mesh::QuicMeshLink,
) {
    let identity_a = identity("node-a");
    let identity_b = identity("node-b");
    let node_a = node("node-a", "10.200.1.1");
    let node_b = node("node-b", "10.200.2.1");
    let mtu = config.mtu;

    let listener = QuicTunnelListener::bind(
        "127.0.0.1:0".parse().expect("loopback address"),
        identity_b.clone(),
        vec![TrustedMeshPeer::new(node_a.clone(), identity_a.fingerprint()).expect("trusted peer")],
        config.clone(),
    )
    .expect("bind listener");
    let addr = listener.local_addr().expect("listener address");
    let accept = tokio::spawn(async move { listener.accept().await });

    let connector = QuicTunnelConnector::new(identity_a.clone(), config).expect("create connector");
    let descriptor = TunnelDescriptor::quic(addr.to_string(), identity_b.fingerprint(), None, mtu);
    let client = connector
        .connect(node_b.clone(), &descriptor)
        .await
        .expect("client connect");
    let server = accept.await.expect("accept task").expect("server accept");
    (identity_a, identity_b, node_a, node_b, client, server)
}

#[tokio::test]
async fn revoking_a_peer_closes_the_active_link_and_blocks_reconnect() {
    use std::sync::Arc;

    let config = QuicTunnelConfig {
        mtu: 1200,
        handshake_timeout: Duration::from_secs(2),
        ..QuicTunnelConfig::default()
    };
    let identity_a = identity("node-a");
    let identity_b = identity("node-b");
    let node_a = node("node-a", "10.200.1.1");
    let node_b = node("node-b", "10.200.2.1");

    let listener = Arc::new(
        QuicTunnelListener::bind(
            "127.0.0.1:0".parse().expect("loopback"),
            identity_b.clone(),
            vec![
                TrustedMeshPeer::new(node_a.clone(), identity_a.fingerprint())
                    .expect("trusted peer"),
            ],
            config.clone(),
        )
        .expect("bind listener"),
    );
    let address = listener.local_addr().expect("listener address");
    let accept = tokio::spawn({
        let listener = Arc::clone(&listener);
        async move { listener.accept().await }
    });
    let connector =
        Arc::new(QuicTunnelConnector::new(identity_a.clone(), config.clone()).expect("connector"));
    let descriptor =
        TunnelDescriptor::quic(address.to_string(), identity_b.fingerprint(), None, 1200);
    let client = connector
        .connect(node_b.clone(), &descriptor)
        .await
        .expect("initial connection");
    let server = accept.await.expect("accept task").expect("server accept");
    assert!(client.is_established() && server.is_established());

    // Revoke node-a on the listener only. The server must close the existing
    // authenticated connection instead of leaving a revoked session running.
    listener
        .set_revocations(&[identity_a.fingerprint()], &[])
        .expect("apply revocation");
    tokio::time::timeout(Duration::from_secs(2), async {
        while client.is_established() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("server must close the revoked active link");

    // A cached TLS ticket must not let the revoked client resume or complete a
    // fresh handshake. The listener also sends zero tickets, so no resume is
    // possible; the reconnect is rejected by the full certificate check.
    let error = connector
        .connect(node_b, &descriptor)
        .await
        .expect_err("revoked client cannot reconnect");
    let _ = error;
    client.close().await.ok();
    listener.close();
}

#[tokio::test]
async fn two_endpoints_exchange_ipv4_packets_both_ways() {
    let config = QuicTunnelConfig {
        mtu: 1200,
        ..QuicTunnelConfig::default()
    };
    let (identity_a, identity_b, _node_a, _node_b, client, server) = connect_pair(config).await;

    assert_eq!(client.transport(), MeshTransport::Quic);
    assert_eq!(server.transport(), MeshTransport::Quic);
    assert_eq!(client.peer().id, "node-b");
    assert_eq!(server.peer().id, "node-a");
    assert_eq!(
        client.peer_certificate_fingerprint(),
        identity_b.fingerprint_bytes()
    );
    assert_eq!(
        server.peer_certificate_fingerprint(),
        identity_a.fingerprint_bytes()
    );
    assert_eq!(client.mtu(), 1200);
    assert_eq!(server.mtu(), 1200);
    assert!(client.is_established());
    assert!(server.is_established());

    let from_client = ipv4_packet(0x11, 600);
    assert_eq!(client.send_packet(&from_client).await.unwrap(), 600);
    assert_eq!(recv(&server).await, from_client);

    let from_server = ipv4_packet(0x22, 900);
    assert_eq!(server.send_packet(&from_server).await.unwrap(), 900);
    assert_eq!(recv(&client).await, from_server);

    let client_stats = client.stats();
    assert_eq!(client_stats.tx_packets, 1);
    assert_eq!(client_stats.rx_packets, 1);
    assert_eq!(client_stats.tx_bytes, 600);
    assert_eq!(client_stats.rx_bytes, 900);
    assert!(client_stats.rtt_ms.is_some());
    let server_stats = server.stats();
    assert_eq!(server_stats.tx_packets, 1);
    assert_eq!(server_stats.rx_packets, 1);

    client.close().await.unwrap();
    server.close().await.unwrap();
    assert!(!client.is_established());
}

#[tokio::test]
async fn mtu_boundary_is_enforced() {
    let config = QuicTunnelConfig {
        mtu: 1200,
        ..QuicTunnelConfig::default()
    };
    let (_identity_a, _identity_b, _node_a, _node_b, client, server) = connect_pair(config).await;
    let mtu = client.mtu();
    assert!((576..=1280).contains(&mtu));

    let boundary = ipv4_packet(0x33, mtu);
    assert_eq!(client.send_packet(&boundary).await.unwrap(), mtu);
    assert_eq!(recv(&server).await, boundary);

    let oversized = ipv4_packet(0x44, mtu + 1);
    let error = client.send_packet(&oversized).await.unwrap_err();
    match error {
        MeshError::TunnelPacketTooLarge { size, limit } => {
            assert_eq!(size, mtu + 1);
            assert_eq!(limit, mtu);
        }
        other => panic!("expected TunnelPacketTooLarge, got {other:?}"),
    }
    client.close().await.unwrap();
    server.close().await.unwrap();
}

#[tokio::test]
async fn ipv6_packets_use_the_same_mtu_boundary() {
    let config = QuicTunnelConfig {
        mtu: 1280,
        ..QuicTunnelConfig::default()
    };
    let (_identity_a, _identity_b, _node_a, _node_b, client, server) = connect_pair(config).await;
    let mtu = client.mtu();
    assert!(
        (576..=1280).contains(&mtu),
        "effective MTU must respect the 1280 ceiling: {mtu}"
    );

    let boundary = ipv6_packet(0x55, mtu);
    assert_eq!(boundary[0] >> 4, 6);
    assert_eq!(client.send_packet(&boundary).await.unwrap(), mtu);
    assert_eq!(recv(&server).await, boundary);

    let oversized = ipv6_packet(0x66, mtu + 1);
    let error = client.send_packet(&oversized).await.unwrap_err();
    match error {
        MeshError::TunnelPacketTooLarge { size, limit } => {
            assert_eq!(size, mtu + 1);
            assert_eq!(limit, mtu);
        }
        other => panic!("expected TunnelPacketTooLarge, got {other:?}"),
    }
    client.close().await.unwrap();
    server.close().await.unwrap();
}

#[tokio::test]
async fn wrong_server_fingerprint_is_rejected() {
    let identity_a = identity("node-a");
    let identity_b = identity("node-b");
    let identity_other = identity("node-other");
    let node_a = node("node-a", "10.200.1.1");
    let node_b = node("node-b", "10.200.2.1");

    let listener = QuicTunnelListener::bind(
        "127.0.0.1:0".parse().expect("loopback address"),
        identity_b,
        vec![TrustedMeshPeer::new(node_a.clone(), identity_a.fingerprint()).unwrap()],
        QuicTunnelConfig::default(),
    )
    .expect("bind listener");
    let addr = listener.local_addr().expect("listener address");
    let accept = tokio::spawn(async move { listener.accept().await });

    let connector = QuicTunnelConnector::new(identity_a, QuicTunnelConfig::default()).unwrap();
    // Deliberately pin a different peer certificate.
    let descriptor =
        TunnelDescriptor::quic(addr.to_string(), identity_other.fingerprint(), None, 1200);
    let error = connector
        .connect(node_b, &descriptor)
        .await
        .expect_err("wrong certificate pin must be rejected");
    assert!(
        matches!(error, MeshError::TunnelUnauthenticated(_)),
        "expected TunnelUnauthenticated, got {error:?}"
    );
    accept.abort();
}

#[tokio::test]
async fn untrusted_client_certificate_is_rejected() {
    let identity_a = identity("node-a");
    let identity_b = identity("node-b");
    let identity_other = identity("node-other");
    let node_b = node("node-b", "10.200.2.1");

    let listener = QuicTunnelListener::bind(
        "127.0.0.1:0".parse().expect("loopback address"),
        identity_b.clone(),
        vec![TrustedMeshPeer::new(
            node("node-other", "10.200.3.1"),
            identity_other.fingerprint(),
        )
        .unwrap()],
        QuicTunnelConfig::default(),
    )
    .expect("bind listener");
    let addr = listener.local_addr().expect("listener address");
    let accept = tokio::spawn(async move { listener.accept().await });

    let connector = QuicTunnelConnector::new(identity_a, QuicTunnelConfig::default()).unwrap();
    let descriptor = TunnelDescriptor::quic(addr.to_string(), identity_b.fingerprint(), None, 1200);
    let result = connector.connect(node_b, &descriptor).await;
    if let Ok(link) = result {
        // The client can finish TLS before the server's alert reaches it; the
        // link must then close or fail, never carry data.
        match tokio::time::timeout(Duration::from_secs(2), link.recv_packet()).await {
            Err(_) => {}
            Ok(Ok(_)) => panic!("an untrusted client received tunnel data"),
            Ok(Err(error)) => assert!(
                matches!(
                    error,
                    MeshError::TunnelError(_) | MeshError::TransportUnavailable(_)
                ),
                "unexpected client error after rejection: {error:?}"
            ),
        }
    }
    let accepted = tokio::time::timeout(Duration::from_secs(2), accept)
        .await
        .expect("accept task timed out")
        .expect("accept task panicked");
    assert!(accepted.is_err(), "server must reject an untrusted client");
}

#[tokio::test]
async fn listener_requires_at_least_one_trusted_peer() {
    let identity_a = identity("node-a");
    let error = QuicTunnelListener::bind(
        "127.0.0.1:0".parse().expect("loopback address"),
        identity_a,
        Vec::new(),
        QuicTunnelConfig::default(),
    )
    .unwrap_err();
    assert!(matches!(error, MeshError::TunnelUnauthenticated(_)));
}

#[test]
fn persistent_identity_is_reused_and_private_files_are_0600() {
    let directory = std::env::temp_dir().join(format!(
        "ozma-mesh-quic-identity-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let first = MeshTlsIdentity::load_or_create(&directory, "node-a").expect("create identity");
    let second = MeshTlsIdentity::load_or_create(&directory, "node-a").expect("load identity");
    assert_eq!(first.fingerprint(), second.fingerprint());
    assert_eq!(
        second.certificate_der(),
        first.certificate_der(),
        "persisted certificate must be reused, not regenerated"
    );

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        for file in ["quic-identity.cert.der", "quic-identity.key.der"] {
            let mode = std::fs::metadata(directory.join(file))
                .expect("identity file")
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(mode, 0o600, "{file} must be private");
        }
    }

    let _ = std::fs::remove_dir_all(&directory);
}

#[test]
fn incomplete_identity_is_a_typed_error_not_a_silent_regeneration() {
    let directory = std::env::temp_dir().join(format!(
        "ozma-mesh-quic-incomplete-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&directory).unwrap();
    std::fs::write(directory.join("quic-identity.cert.der"), b"cert").unwrap();
    let error = MeshTlsIdentity::load_or_create(&directory, "node-a").unwrap_err();
    assert!(matches!(error, MeshError::TransportInvalid(_)));
    let _ = std::fs::remove_dir_all(&directory);
}

#[test]
fn quic_bind_parses_interface_and_full_socket_forms() {
    use ozma_mesh::quic_tunnel::parse_mesh_quic_bind;

    assert_eq!(
        parse_mesh_quic_bind(None, 51821).unwrap().to_string(),
        "0.0.0.0:51821"
    );
    assert_eq!(
        parse_mesh_quic_bind(Some("10.200.1.1"), 51821)
            .unwrap()
            .to_string(),
        "10.200.1.1:51821"
    );
    assert_eq!(
        parse_mesh_quic_bind(Some("10.200.1.1:6000"), 51821)
            .unwrap()
            .to_string(),
        "10.200.1.1:6000"
    );
    assert!(parse_mesh_quic_bind(Some("not-an-ip"), 51821).is_err());
}
