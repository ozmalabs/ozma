//! Mesh CA trust, rotation and revocation tests.
//!
//! These are in-process QUIC listeners/connectors: no TUN, root or routes.

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use ozma_mesh::quic_tunnel::{
    MeshQuicConfig, MeshQuicTrustMode, MeshTlsIdentity, QuicTunnelConfig, QuicTunnelConnector,
    QuicTunnelListener, TrustedMeshPeer,
};
use ozma_mesh::transport::{MeshLink, TunnelDescriptor};
use ozma_mesh::{MeshCa, MeshError, MeshNode, MESH_CA_CERT_FILE, MESH_CA_KEY_FILE};

fn node(id: &str, mesh_ip: &str) -> MeshNode {
    let mut node = MeshNode::generate(id, mesh_ip, 0).0;
    node.mesh_transports = vec![ozma_mesh::MeshTransport::Quic];
    node
}

fn config(identity: MeshTlsIdentity) -> MeshQuicConfig {
    MeshQuicConfig::new(
        identity,
        SocketAddr::from(([127, 0, 0, 1], 0)),
        QuicTunnelConfig {
            mtu: 1200,
            ..QuicTunnelConfig::default()
        },
        None,
    )
}

fn ca_config(identity: MeshTlsIdentity, ca: &MeshCa) -> MeshQuicConfig {
    let mut config = config(identity);
    config.ca_certificate = Some(ca.certificate_der().to_vec());
    config.trusted_ca_fingerprint = Some(ca.fingerprint());
    config
}

fn descriptor(endpoint: SocketAddr, identity: &MeshTlsIdentity) -> TunnelDescriptor {
    TunnelDescriptor::quic(endpoint.to_string(), identity.fingerprint(), None, 1200)
}

fn ipv4_packet(tag: u8, length: usize) -> Vec<u8> {
    let mut packet = vec![tag; length];
    packet[0] = 0x45;
    packet[2..4].copy_from_slice(&(length as u16).to_be_bytes());
    packet[8] = 64;
    packet[9] = 17;
    packet[12..16].copy_from_slice(&[10, 200, 1, 1]);
    packet[16..20].copy_from_slice(&[10, 200, 2, 1]);
    packet
}

async fn recv(link: &dyn MeshLink) -> Vec<u8> {
    tokio::time::timeout(Duration::from_secs(5), link.recv_packet())
        .await
        .expect("timed out receiving a tunnel packet")
        .expect("tunnel receive failed")
}

fn temp_dir(tag: &str) -> std::path::PathBuf {
    let directory = std::env::temp_dir().join(format!(
        "ozma-mesh-ca-{tag}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&directory).unwrap();
    directory
}

#[tokio::test]
async fn ca_issued_identities_connect_in_both_directions() {
    let ca = MeshCa::generate().expect("generate CA");
    let identity_a = MeshTlsIdentity::issue_from_ca(&ca, "node-a").expect("issue node-a");
    let identity_b = MeshTlsIdentity::issue_from_ca(&ca, "node-b").expect("issue node-b");
    let node_a = node("node-a", "10.200.1.1");
    let node_b = node("node-b", "10.200.2.1");

    let config_a = ca_config(identity_a.clone(), &ca);
    let config_b = ca_config(identity_b.clone(), &ca);
    assert_eq!(
        config_a.trust_mode().unwrap(),
        MeshQuicTrustMode::MeshCa {
            ca_fingerprint: ca.fingerprint(),
            allow_self_signed: false,
        }
    );

    let listener_b = QuicTunnelListener::bind_with_config(
        "127.0.0.1:0".parse().unwrap(),
        &config_b,
        vec![TrustedMeshPeer::new(node_a.clone(), identity_a.fingerprint()).unwrap()],
    )
    .expect("bind B");
    let addr_b = listener_b.local_addr().unwrap();
    let accept_b = tokio::spawn(async move { listener_b.accept().await });

    let listener_a = QuicTunnelListener::bind_with_config(
        "127.0.0.1:0".parse().unwrap(),
        &config_a,
        vec![TrustedMeshPeer::new(node_b.clone(), identity_b.fingerprint()).unwrap()],
    )
    .expect("bind A");
    let addr_a = listener_a.local_addr().unwrap();
    let accept_a = tokio::spawn(async move { listener_a.accept().await });

    // A dials B.
    let connector_a = QuicTunnelConnector::from_config(&config_a).expect("connector A");
    let client = connector_a
        .connect(node_b.clone(), &descriptor(addr_b, &identity_b))
        .await
        .expect("A -> B");
    let server = accept_b.await.unwrap().expect("B accept");
    let from_a = ipv4_packet(0x11, 300);
    client.send_packet(&from_a).await.unwrap();
    assert_eq!(recv(&server).await, from_a);
    let from_b = ipv4_packet(0x22, 320);
    server.send_packet(&from_b).await.unwrap();
    assert_eq!(recv(&client).await, from_b);

    // B dials A.
    let connector_b = QuicTunnelConnector::from_config(&config_b).expect("connector B");
    let client = connector_b
        .connect(node_a.clone(), &descriptor(addr_a, &identity_a))
        .await
        .expect("B -> A");
    let server = accept_a.await.unwrap().expect("A accept");
    let packet = ipv4_packet(0x33, 340);
    client.send_packet(&packet).await.unwrap();
    assert_eq!(recv(&server).await, packet);

    client.close().await.unwrap();
}

#[tokio::test]
async fn rotation_overlap_accepts_the_previous_ca_until_it_is_removed() {
    let previous = MeshCa::generate().expect("previous CA");
    let current = MeshCa::generate().expect("current CA");
    // Node A still holds a leaf from before the rotation; node B was issued by
    // the new CA. Both peers trust the overlap chain.
    let identity_a = MeshTlsIdentity::issue_from_ca(&previous, "node-a").expect("old leaf");
    let identity_b = MeshTlsIdentity::issue_from_ca(&current, "node-b").expect("new leaf");
    let node_a = node("node-a", "10.200.1.1");
    let node_b = node("node-b", "10.200.2.1");

    let chain_config = |identity: MeshTlsIdentity| {
        let mut config = config(identity);
        config.ca_certificate = Some(current.certificate_der().to_vec());
        config.additional_ca_certificates = vec![previous.certificate_der().to_vec()];
        config.trusted_ca_fingerprint = Some(current.fingerprint());
        config
    };
    let config_a = chain_config(identity_a.clone());
    let config_b = chain_config(identity_b.clone());

    let listener = QuicTunnelListener::bind_with_config(
        "127.0.0.1:0".parse().unwrap(),
        &config_b,
        vec![TrustedMeshPeer::new(node_a.clone(), identity_a.fingerprint()).unwrap()],
    )
    .expect("bind");
    let address = listener.local_addr().unwrap();
    let accept = tokio::spawn(async move { listener.accept().await });
    let connector = QuicTunnelConnector::from_config(&config_a).expect("connector");
    let client = connector
        .connect(node_b.clone(), &descriptor(address, &identity_b))
        .await
        .expect("old-CA leaf is accepted during the overlap");
    accept.await.unwrap().expect("server accept");
    client.close().await.unwrap();

    // Overlap over: only the current CA remains on both sides. The same old
    // leaf is rejected.
    let mut expired = config_a.clone();
    expired.additional_ca_certificates.clear();
    let mut server_expired = config_b.clone();
    server_expired.additional_ca_certificates.clear();
    let listener = QuicTunnelListener::bind_with_config(
        "127.0.0.1:0".parse().unwrap(),
        &server_expired,
        vec![TrustedMeshPeer::new(node_a.clone(), identity_a.fingerprint()).unwrap()],
    )
    .expect("bind");
    let address = listener.local_addr().unwrap();
    let accept = tokio::spawn(async move { listener.accept().await });
    let connector = QuicTunnelConnector::from_config(&expired).expect("connector");
    let client = connector
        .connect(node_b, &descriptor(address, &identity_b))
        .await;
    let server = accept.await.unwrap();
    assert!(
        client.is_err() || server.is_err(),
        "retired CA must be rejected by one side"
    );
    if let Ok(client) = client {
        client.close().await.ok();
    }
}

#[tokio::test]
async fn previous_ca_is_rejected_after_the_overlap_without_restarting() {
    let previous = MeshCa::generate().expect("previous CA");
    let current = MeshCa::generate().expect("current CA");
    let identity_a = MeshTlsIdentity::issue_from_ca(&previous, "node-a").expect("old leaf");
    let identity_b = MeshTlsIdentity::issue_from_ca(&current, "node-b").expect("new leaf");
    let node_a = node("node-a", "10.200.1.1");
    let node_b = node("node-b", "10.200.2.1");
    let deadline = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64
        // Leave room for a hybrid TLS handshake on a loaded CI worker. The
        // initial connection must be tested inside the overlap window; a
        // one-second window can expire before the handshake is scheduled.
        + 5;

    let chain_config = |identity: MeshTlsIdentity| {
        let mut config = config(identity);
        config.ca_certificate = Some(current.certificate_der().to_vec());
        config.additional_ca_certificates = vec![previous.certificate_der().to_vec()];
        config.trusted_ca_fingerprint = Some(current.fingerprint());
        config.previous_ca_not_after = Some(deadline);
        config
    };
    let config_a = chain_config(identity_a.clone());
    let config_b = chain_config(identity_b.clone());
    let listener = Arc::new(
        QuicTunnelListener::bind_with_config(
            "127.0.0.1:0".parse().unwrap(),
            &config_b,
            vec![
                TrustedMeshPeer::new(node_a.clone(), identity_a.fingerprint())
                    .expect("trusted peer"),
            ],
        )
        .expect("bind"),
    );
    let address = listener.local_addr().unwrap();
    let accept = tokio::spawn({
        let listener = Arc::clone(&listener);
        async move { listener.accept().await }
    });
    let connector = QuicTunnelConnector::from_config(&config_a).expect("connector");
    connector
        .connect(node_b.clone(), &descriptor(address, &identity_b))
        .await
        .expect("old-CA leaf is accepted during the overlap");
    accept.await.unwrap().expect("server accept");

    tokio::time::sleep(Duration::from_millis(5200)).await;

    // Same listener/config, no restart or reload: the previous CA is no longer
    // trusted at handshake time.
    let accept = tokio::spawn({
        let listener = Arc::clone(&listener);
        async move { listener.accept().await }
    });
    let client = connector
        .connect(node_b, &descriptor(address, &identity_b))
        .await;
    let server = accept.await.unwrap();
    assert!(
        client.is_err() || server.is_err(),
        "retired previous CA must be rejected at runtime"
    );
    if let Ok(client) = client {
        client.close().await.ok();
    }
}

#[tokio::test]
async fn wrong_ca_and_wrong_san_are_rejected() {
    let ca = MeshCa::generate().unwrap();
    let ca_other = MeshCa::generate().unwrap();
    let identity_a = MeshTlsIdentity::issue_from_ca(&ca, "node-a").unwrap();
    let identity_b = MeshTlsIdentity::issue_from_ca(&ca, "node-b").unwrap();
    let identity_wrong_ca = MeshTlsIdentity::issue_from_ca(&ca_other, "node-a").unwrap();
    let identity_wrong_san = MeshTlsIdentity::issue_from_ca(&ca, "node-other").unwrap();
    let node_a = node("node-a", "10.200.1.1");
    let node_b = node("node-b", "10.200.2.1");

    // Client trusts the wrong CA -> the server certificate is not trusted.
    let config_b = ca_config(identity_b.clone(), &ca);
    let listener = QuicTunnelListener::bind_with_config(
        "127.0.0.1:0".parse().unwrap(),
        &config_b,
        vec![TrustedMeshPeer::new(node_a.clone(), identity_a.fingerprint()).unwrap()],
    )
    .unwrap();
    let addr = listener.local_addr().unwrap();
    let accept = tokio::spawn(async move { listener.accept().await });
    let mut config_wrong_ca = ca_config(identity_wrong_ca.clone(), &ca_other);
    config_wrong_ca.revoked_fingerprints.clear();
    let connector = QuicTunnelConnector::from_config(&config_wrong_ca).unwrap();
    let error = connector
        .connect(node_b.clone(), &descriptor(addr, &identity_b))
        .await
        .expect_err("wrong CA must be rejected");
    assert!(
        matches!(
            error,
            MeshError::TunnelUntrustedCa(_) | MeshError::TunnelUnauthenticated(_)
        ),
        "unexpected wrong-CA error: {error:?}"
    );
    accept.abort();

    // Server trusts CA1; client presents a CA2 certificate.
    let listener = QuicTunnelListener::bind_with_config(
        "127.0.0.1:0".parse().unwrap(),
        &config_b,
        vec![TrustedMeshPeer::new(node_a.clone(), identity_a.fingerprint()).unwrap()],
    )
    .unwrap();
    let addr = listener.local_addr().unwrap();
    let accept = tokio::spawn(async move { listener.accept().await });
    let connector = QuicTunnelConnector::from_config(&ca_config(identity_wrong_ca, &ca)).unwrap();
    let _ = connector
        .connect(node_b.clone(), &descriptor(addr, &identity_b))
        .await;
    let error = accept
        .await
        .unwrap()
        .expect_err("wrong CA client must be rejected");
    assert!(
        matches!(
            error,
            MeshError::TunnelUntrustedCa(_) | MeshError::TunnelUnauthenticated(_)
        ),
        "unexpected server wrong-CA error: {error:?}"
    );

    // CA-signed but wrong SAN: node-other is not a trusted member.
    let listener = QuicTunnelListener::bind_with_config(
        "127.0.0.1:0".parse().unwrap(),
        &config_b,
        vec![TrustedMeshPeer::new(node_a.clone(), identity_a.fingerprint()).unwrap()],
    )
    .unwrap();
    let addr = listener.local_addr().unwrap();
    let accept = tokio::spawn(async move { listener.accept().await });
    let connector = QuicTunnelConnector::from_config(&ca_config(identity_wrong_san, &ca)).unwrap();
    let _ = connector
        .connect(node_b.clone(), &descriptor(addr, &identity_b))
        .await;
    let error = accept
        .await
        .unwrap()
        .expect_err("wrong SAN client must be rejected");
    assert!(
        matches!(error, MeshError::TunnelUnauthenticated(_)),
        "unexpected wrong-SAN error: {error:?}"
    );

    // Server certificate SAN does not match the expected peer id.
    let listener = QuicTunnelListener::bind_with_config(
        "127.0.0.1:0".parse().unwrap(),
        &config_b,
        vec![TrustedMeshPeer::new(node_a.clone(), identity_a.fingerprint()).unwrap()],
    )
    .unwrap();
    let addr = listener.local_addr().unwrap();
    let accept = tokio::spawn(async move { listener.accept().await });
    let connector = QuicTunnelConnector::from_config(&ca_config(identity_a, &ca)).unwrap();
    let error = connector
        .connect(
            node("node-other", "10.200.9.1"),
            &descriptor(addr, &identity_b),
        )
        .await
        .expect_err("wrong server SAN must be rejected");
    assert!(
        matches!(error, MeshError::TunnelUnauthenticated(_)),
        "unexpected server-SAN error: {error:?}"
    );
    accept.abort();
}

#[tokio::test]
async fn self_signed_pin_mode_still_works_and_is_explicit() {
    let identity_a = MeshTlsIdentity::generate("node-a").unwrap();
    let identity_b = MeshTlsIdentity::generate("node-b").unwrap();
    let node_a = node("node-a", "10.200.1.1");
    let node_b = node("node-b", "10.200.2.1");

    let config_a = config(identity_a.clone());
    let config_b = config(identity_b.clone());
    assert_eq!(
        config_a.trust_mode().unwrap(),
        MeshQuicTrustMode::SelfSignedPin
    );

    let listener = QuicTunnelListener::bind_with_config(
        "127.0.0.1:0".parse().unwrap(),
        &config_b,
        vec![TrustedMeshPeer::new(node_a.clone(), identity_a.fingerprint()).unwrap()],
    )
    .unwrap();
    let addr = listener.local_addr().unwrap();
    let accept = tokio::spawn(async move { listener.accept().await });
    let connector = QuicTunnelConnector::from_config(&config_a).unwrap();
    let client = connector
        .connect(node_b.clone(), &descriptor(addr, &identity_b))
        .await
        .expect("self-signed pin mode connects");
    let server = accept.await.unwrap().expect("self-signed server accept");
    let packet = ipv4_packet(0x44, 200);
    client.send_packet(&packet).await.unwrap();
    assert_eq!(recv(&server).await, packet);
    client.close().await.unwrap();
    server.close().await.unwrap();

    // CA mode rejects a self-signed peer unless explicitly allowed.
    let ca = MeshCa::generate().unwrap();
    let ca_server_identity = MeshTlsIdentity::issue_from_ca(&ca, "node-b").unwrap();
    let mut rejected = ca_config(ca_server_identity.clone(), &ca);
    rejected.identity = identity_b.clone();
    let listener = QuicTunnelListener::bind_with_config(
        "127.0.0.1:0".parse().unwrap(),
        &rejected,
        vec![TrustedMeshPeer::new(node_a.clone(), identity_a.fingerprint()).unwrap()],
    )
    .unwrap();
    let addr = listener.local_addr().unwrap();
    let accept = tokio::spawn(async move { listener.accept().await });
    let connector = QuicTunnelConnector::from_config(&config_a).unwrap();
    let _ = connector
        .connect(node_b.clone(), &descriptor(addr, &identity_b))
        .await;
    let error = accept
        .await
        .unwrap()
        .expect_err("self-signed must be rejected by CA mode");
    assert!(
        matches!(
            error,
            MeshError::TunnelUntrustedCa(_) | MeshError::TunnelUnauthenticated(_)
        ),
        "unexpected self-signed rejection: {error:?}"
    );

    let mut allowed = rejected;
    allowed.allow_self_signed = true;
    let listener = QuicTunnelListener::bind_with_config(
        "127.0.0.1:0".parse().unwrap(),
        &allowed,
        vec![TrustedMeshPeer::new(node_a.clone(), identity_a.fingerprint()).unwrap()],
    )
    .unwrap();
    let addr = listener.local_addr().unwrap();
    let accept = tokio::spawn(async move { listener.accept().await });
    let connector = QuicTunnelConnector::from_config(&config_a).unwrap();
    let client = connector
        .connect(node_b.clone(), &descriptor(addr, &identity_b))
        .await
        .expect("explicitly allowed self-signed peer connects");
    let server = accept
        .await
        .unwrap()
        .expect("allow_self_signed server accept");
    client.close().await.unwrap();
    server.close().await.unwrap();
}

#[tokio::test]
async fn rotation_keeps_existing_links_and_needs_no_peer_repinning() {
    let ca_dir = temp_dir("ca");
    let ca = MeshCa::load_or_create(&ca_dir).unwrap();
    let identity_dir = temp_dir("identity");
    let identity_dir_b = temp_dir("identity-b");
    let identity_a = MeshTlsIdentity::load_or_create_issued(&identity_dir, "node-a", &ca).unwrap();
    let identity_b =
        MeshTlsIdentity::load_or_create_issued(&identity_dir_b, "node-b", &ca).unwrap();
    let node_a = node("node-a", "10.200.1.1");
    let node_b = node("node-b", "10.200.2.1");
    let config_a = ca_config(identity_a.clone(), &ca);
    let config_b = ca_config(identity_b.clone(), &ca);

    let listener = Arc::new(
        QuicTunnelListener::bind_with_config(
            "127.0.0.1:0".parse().unwrap(),
            &config_b,
            vec![TrustedMeshPeer::new(node_a.clone(), identity_a.fingerprint()).unwrap()],
        )
        .unwrap(),
    );
    let addr = listener.local_addr().unwrap();
    let accept_first = tokio::spawn({
        let listener = Arc::clone(&listener);
        async move { listener.accept().await }
    });
    let connector = QuicTunnelConnector::from_config(&config_a).unwrap();
    let old_link = connector
        .connect(node_b.clone(), &descriptor(addr, &identity_b))
        .await
        .expect("initial CA connection");

    let rotated = identity_a.rotate(&ca).expect("rotate identity");
    assert_ne!(rotated.fingerprint(), identity_a.fingerprint());
    assert_eq!(rotated.node_id(), Some("node-a"));
    assert_eq!(rotated.issued_by_ca(), Some(ca.fingerprint()));
    let reloaded = MeshTlsIdentity::load_or_create_issued(&identity_dir, "node-a", &ca).unwrap();
    assert_eq!(reloaded.fingerprint(), rotated.fingerprint());
    connector.set_identity(rotated.clone());

    // The existing link keeps its original TLS session.
    let old_packet = ipv4_packet(0x55, 260);
    old_link.send_packet(&old_packet).await.unwrap();
    let server_old = accept_first.await.unwrap().expect("old link accepted");
    assert_eq!(recv(&server_old).await, old_packet);

    // The next connection uses the rotated certificate; the peer trust table
    // still only contains the node id and the CA, not the old/new leaf pin.
    let accept_new = tokio::spawn({
        let listener = Arc::clone(&listener);
        async move { listener.accept().await }
    });
    let new_link = connector
        .connect(node_b.clone(), &descriptor(addr, &identity_b))
        .await
        .expect("rotated CA connection");
    let server_new = accept_new
        .await
        .unwrap()
        .expect("rotated link accepted without re-pinning");
    let new_packet = ipv4_packet(0x66, 280);
    new_link.send_packet(&new_packet).await.unwrap();
    assert_eq!(recv(&server_new).await, new_packet);

    // Rotate the listener identity. Existing links keep their session; the
    // next inbound handshake uses the reloaded certificate.
    let rotated_b = identity_b.rotate(&ca).expect("rotate listener identity");
    listener
        .reload_identity(rotated_b.clone())
        .expect("reload listener identity");
    let after_reload = ipv4_packet(0x67, 300);
    new_link.send_packet(&after_reload).await.unwrap();
    assert_eq!(recv(&server_new).await, after_reload);

    let accept_reloaded = tokio::spawn({
        let listener = Arc::clone(&listener);
        async move { listener.accept().await }
    });
    let third = connector
        .connect(node_b.clone(), &descriptor(addr, &identity_b))
        .await
        .expect("connection after listener reload");
    let server_third = accept_reloaded
        .await
        .unwrap()
        .expect("reloaded listener accepted without re-pinning");
    let third_packet = ipv4_packet(0x68, 320);
    third.send_packet(&third_packet).await.unwrap();
    assert_eq!(recv(&server_third).await, third_packet);

    // The old certificate is revoked on a fresh listener.
    let mut revoked_config = ca_config(identity_b.clone(), &ca);
    revoked_config.revoked_fingerprints = vec![identity_a.fingerprint()];
    let listener = QuicTunnelListener::bind_with_config(
        "127.0.0.1:0".parse().unwrap(),
        &revoked_config,
        vec![TrustedMeshPeer::new(node_a.clone(), identity_a.fingerprint()).unwrap()],
    )
    .unwrap();
    let addr = listener.local_addr().unwrap();
    let accept = tokio::spawn(async move { listener.accept().await });
    let mut old_config = config_a.clone();
    old_config.identity = identity_a.clone();
    let old_connector = QuicTunnelConnector::from_config(&old_config).unwrap();
    let _ = old_connector
        .connect(node_b.clone(), &descriptor(addr, &identity_b))
        .await;
    let error = accept
        .await
        .unwrap()
        .expect_err("revoked certificate must be rejected");
    assert!(
        matches!(error, MeshError::TunnelCertificateRevoked(_)),
        "unexpected revocation error: {error:?}"
    );

    // An expired CA-issued certificate is rejected as expired.
    let expired =
        MeshTlsIdentity::issue_from_ca_with_validity(&ca, "node-a", Duration::from_secs(1))
            .unwrap();
    tokio::time::sleep(Duration::from_millis(2500)).await;
    let listener = QuicTunnelListener::bind_with_config(
        "127.0.0.1:0".parse().unwrap(),
        &config_b,
        vec![TrustedMeshPeer::new(node_a.clone(), identity_a.fingerprint()).unwrap()],
    )
    .unwrap();
    let addr = listener.local_addr().unwrap();
    let accept = tokio::spawn(async move { listener.accept().await });
    let mut expired_config = config_a.clone();
    expired_config.identity = expired;
    let expired_connector = QuicTunnelConnector::from_config(&expired_config).unwrap();
    let _ = expired_connector
        .connect(node_b, &descriptor(addr, &identity_b))
        .await;
    let error = accept
        .await
        .unwrap()
        .expect_err("expired certificate must be rejected");
    assert!(
        matches!(error, MeshError::TunnelCertificateExpired(_)),
        "unexpected expiry error: {error:?}"
    );

    let _ = std::fs::remove_dir_all(identity_dir);
    let _ = std::fs::remove_dir_all(identity_dir_b);
    let _ = std::fs::remove_dir_all(ca_dir);
}

#[tokio::test]
async fn ca_files_are_private_and_revocation_lists_are_validated() {
    let ca_dir = temp_dir("files");
    let first = MeshCa::load_or_create(&ca_dir).unwrap();
    let second = MeshCa::load_or_create(&ca_dir).unwrap();
    assert_eq!(first.fingerprint(), second.fingerprint());
    assert_eq!(first.certificate_der(), second.certificate_der());

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        for file in [MESH_CA_CERT_FILE, MESH_CA_KEY_FILE] {
            let mode = std::fs::metadata(ca_dir.join(file))
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(mode, 0o600, "{file} must be private");
        }
    }

    let identity = MeshTlsIdentity::issue_from_ca(&first, "node-a").unwrap();
    let mut config = ca_config(identity, &first);
    config.revoked_fingerprints = vec!["not-a-fingerprint".to_owned()];
    assert!(matches!(
        config.trust_mode(),
        Err(MeshError::TransportInvalid(_))
    ));

    config.revoked_fingerprints = vec![first.fingerprint()];
    assert!(matches!(
        config.trust_mode(),
        Ok(MeshQuicTrustMode::MeshCa { .. })
    ));

    config.trusted_ca_fingerprint = Some("00".repeat(32));
    assert!(matches!(
        config.trust_mode(),
        Err(MeshError::TransportInvalid(_))
    ));

    let _ = std::fs::remove_dir_all(ca_dir);
}
