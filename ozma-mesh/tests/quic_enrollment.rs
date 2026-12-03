//! Controller-issued mesh CA certificate parse/persist/rotation tests.
//!
//! The controller HTTP path lives in `ozma-node`; these tests cover the shared
//! identity primitive: a CSR signed by a CA outside the node, PEM parsing,
//! atomic persistence, trust mode, and live rotation.

use std::net::SocketAddr;
use std::time::Duration;

use ozma_mesh::quic_tunnel::{
    MeshQuicConfig, MeshQuicTrustMode, MeshTlsIdentity, QuicTunnelConfig, QuicTunnelConnector,
    QuicTunnelListener, TrustedMeshPeer,
};
use ozma_mesh::transport::{MeshLink, TunnelDescriptor};
use ozma_mesh::{MeshCa, MeshNode, MeshTransport, MESH_QUIC_CA_CERT_FILE, MESH_QUIC_CERT_FILE};

fn node(id: &str, mesh_ip: &str) -> MeshNode {
    let mut node = MeshNode::generate(id, mesh_ip, 0).0;
    node.mesh_transports = vec![MeshTransport::Quic];
    node
}

fn quarantine(tag: &str) -> std::path::PathBuf {
    let directory = std::env::temp_dir().join(format!(
        "ozma-mesh-enroll-{tag}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&directory).unwrap();
    directory
}

fn config(identity: MeshTlsIdentity, ca: &MeshCa) -> MeshQuicConfig {
    let mut config = MeshQuicConfig::new(
        identity,
        SocketAddr::from(([127, 0, 0, 1], 0)),
        QuicTunnelConfig {
            mtu: 1200,
            ..QuicTunnelConfig::default()
        },
        None,
    );
    config.ca_certificate = Some(ca.certificate_der().to_vec());
    config.trusted_ca_fingerprint = Some(ca.fingerprint());
    config
}

fn descriptor(endpoint: SocketAddr, identity: &MeshTlsIdentity) -> TunnelDescriptor {
    TunnelDescriptor::quic(endpoint.to_string(), identity.fingerprint(), None, 1200)
}

fn packet(tag: u8) -> Vec<u8> {
    let mut packet = vec![tag; 300];
    packet[0] = 0x45;
    packet[2..4].copy_from_slice(&300u16.to_be_bytes());
    packet[8] = 64;
    packet[9] = 17;
    packet
}

async fn recv(link: &dyn MeshLink) -> Vec<u8> {
    tokio::time::timeout(Duration::from_secs(5), link.recv_packet())
        .await
        .expect("timed out")
        .expect("recv failed")
}

fn issue(identity_dir: &std::path::Path, node_id: &str, ca: &MeshCa) -> MeshTlsIdentity {
    let csr = MeshTlsIdentity::prepare_csr(identity_dir, node_id).unwrap();
    let leaf_pem = ca.sign_csr_pem(&csr).unwrap();
    let (identity, ca_der) = MeshTlsIdentity::commit_issued(
        identity_dir,
        node_id,
        &leaf_pem,
        &ca.certificate_pem(),
        None,
        None,
    )
    .unwrap();
    assert_eq!(ca_der, vec![ca.certificate_der().to_vec()]);
    identity
}

#[test]
fn controller_issued_pem_is_validated_and_persisted_privately() {
    let ca_dir = quarantine("ca");
    let identity_dir = quarantine("identity");
    let ca = MeshCa::load_or_create(&ca_dir).unwrap();

    assert!(MeshTlsIdentity::load_issued(&identity_dir, "node-a")
        .unwrap()
        .is_none());
    let identity = issue(&identity_dir, "node-a", &ca);

    assert_eq!(identity.node_id(), Some("node-a"));
    assert_eq!(identity.issued_by_ca(), Some(ca.fingerprint()));
    assert!(identity.expires_at().unwrap() > 0);
    assert!(!identity.needs_renewal(
        identity.expires_at().unwrap() - 86_400,
        Duration::from_secs(12 * 3600)
    ));
    assert!(identity.needs_renewal(
        identity.expires_at().unwrap() - 86_400,
        Duration::from_secs(30 * 86_400)
    ));

    let (loaded, ca_der) = MeshTlsIdentity::load_issued(&identity_dir, "node-a")
        .unwrap()
        .expect("persisted issued identity");
    assert_eq!(loaded.fingerprint(), identity.fingerprint());
    assert_eq!(loaded.issued_by_ca(), Some(ca.fingerprint()));
    assert_eq!(ca_der, vec![ca.certificate_der().to_vec()]);
    assert_eq!(
        std::fs::read_to_string(identity_dir.join(MESH_QUIC_CA_CERT_FILE))
            .unwrap()
            .trim(),
        ca.certificate_pem().trim()
    );

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        for name in [
            MESH_QUIC_CERT_FILE,
            ozma_mesh::MESH_QUIC_KEY_FILE,
            MESH_QUIC_CA_CERT_FILE,
        ] {
            let mode = std::fs::metadata(identity_dir.join(name))
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(mode, 0o600, "{name} must be private");
        }
    }

    // A malformed controller response must not replace the usable identity.
    let replacement_csr = MeshTlsIdentity::prepare_csr(&identity_dir, "node-a").unwrap();
    assert!(MeshTlsIdentity::commit_issued(
        &identity_dir,
        "node-a",
        &replacement_csr,
        "not a certificate",
        None,
        None,
    )
    .is_err());
    let (still_loaded, _) = MeshTlsIdentity::load_issued(&identity_dir, "node-a")
        .unwrap()
        .expect("old identity remains");
    assert_eq!(still_loaded.fingerprint(), identity.fingerprint());

    let _ = std::fs::remove_dir_all(ca_dir);
    let _ = std::fs::remove_dir_all(identity_dir);
}

#[test]
fn issued_identity_selects_ca_trust_mode_and_self_signed_stays_pinned() {
    let ca = MeshCa::generate().unwrap();
    let identity = MeshTlsIdentity::generate("node-a").unwrap();
    let pinned = MeshQuicConfig::new(
        identity,
        SocketAddr::from(([127, 0, 0, 1], 0)),
        QuicTunnelConfig::default(),
        None,
    );
    assert!(matches!(
        pinned.trust_mode().unwrap(),
        MeshQuicTrustMode::SelfSignedPin
    ));

    let issued = MeshTlsIdentity::issue_from_ca(&ca, "node-a").unwrap();
    let ca_mode = MeshQuicConfig::from_issued(
        issued,
        ca.certificate_der().to_vec(),
        SocketAddr::from(([127, 0, 0, 1], 0)),
        QuicTunnelConfig::default(),
        None,
    )
    .unwrap();
    assert_eq!(
        ca_mode.trust_mode().unwrap(),
        MeshQuicTrustMode::MeshCa {
            ca_fingerprint: ca.fingerprint(),
            allow_self_signed: false,
        }
    );
}

#[tokio::test]
async fn rotation_keeps_the_old_link_and_new_handshakes_use_the_new_leaf() {
    let ca_dir = quarantine("rot-ca");
    let identity_dir_a = quarantine("rot-a");
    let identity_dir_b = quarantine("rot-b");
    let ca = MeshCa::load_or_create(&ca_dir).unwrap();
    let identity_a = issue(&identity_dir_a, "node-a", &ca);
    let identity_b = issue(&identity_dir_b, "node-b", &ca);
    let node_a = node("node-a", "10.200.1.1");
    let node_b = node("node-b", "10.200.2.1");

    let listener = std::sync::Arc::new(
        QuicTunnelListener::bind_with_config(
            "127.0.0.1:0".parse().unwrap(),
            &config(identity_b.clone(), &ca),
            vec![TrustedMeshPeer::new(node_a.clone(), identity_a.fingerprint()).unwrap()],
        )
        .unwrap(),
    );
    let addr = listener.local_addr().unwrap();
    let accept_old = tokio::spawn({
        let listener = std::sync::Arc::clone(&listener);
        async move { listener.accept().await }
    });
    let connector = QuicTunnelConnector::from_config(&config(identity_a.clone(), &ca)).unwrap();
    let old_link = connector
        .connect(node_b.clone(), &descriptor(addr, &identity_b))
        .await
        .expect("initial CA connection");
    let old_server = accept_old.await.unwrap().expect("old link accepted");

    // Controller re-enrolls node-a with a fresh key/leaf under the same CA.
    let rotated = issue(&identity_dir_a, "node-a", &ca);
    assert_ne!(rotated.fingerprint(), identity_a.fingerprint());
    connector
        .reload_identity_with_ca(
            rotated.clone(),
            ca.certificate_der().to_vec(),
            Some(&ca.fingerprint()),
        )
        .unwrap();

    // Existing link keeps its original TLS session.
    let old_packet = packet(0x11);
    old_link.send_packet(&old_packet).await.unwrap();
    assert_eq!(recv(&old_server).await, old_packet);

    // The next handshake presents the new leaf; CA trust needs no re-pinning.
    let accept_new = tokio::spawn({
        let listener = std::sync::Arc::clone(&listener);
        async move { listener.accept().await }
    });
    let new_link = connector
        .connect(node_b.clone(), &descriptor(addr, &identity_b))
        .await
        .expect("rotated connection");
    let new_server = accept_new.await.unwrap().expect("new link accepted");
    let new_packet = packet(0x22);
    new_link.send_packet(&new_packet).await.unwrap();
    assert_eq!(recv(&new_server).await, new_packet);

    // Reload the listener with the new leaf too; the old link survives.
    let rotated_b = issue(&identity_dir_b, "node-b", &ca);
    listener
        .reload_identity_with_ca(
            rotated_b,
            ca.certificate_der().to_vec(),
            Some(&ca.fingerprint()),
        )
        .unwrap();
    let after_reload = packet(0x33);
    new_link.send_packet(&after_reload).await.unwrap();
    assert_eq!(recv(&new_server).await, after_reload);

    let _ = std::fs::remove_dir_all(ca_dir);
    let _ = std::fs::remove_dir_all(identity_dir_a);
    let _ = std::fs::remove_dir_all(identity_dir_b);
}
