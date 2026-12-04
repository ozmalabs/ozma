//! IP-over-QUIC mesh tunnel.
//!
//! # Dataplane
//!
//! Each QUIC connection carries complete inner IP packets in RFC 9221
//! DATAGRAM frames. The current frame is intentionally minimal:
//!
//! ```text
//! [version: u8 = 1][IP packet]
//! ```
//!
//! A version byte is the only header because the QUIC datagram boundary
//! already carries the length. This is the documented compact fallback for
//! **MASQUE CONNECT-IP (RFC 9484)**. No vetted CONNECT-IP client crate is
//! currently in the workspace (`wtransport` is WebTransport, not CONNECT-IP),
//! so the fallback is used. A vetted MASQUE/HTTP-3 implementation can replace
//! the framing behind [`crate::transport::MeshLink`] without changing the
//! overlay addresses, routes, DNS or policy.
//!
//! TODO(masque): adopt CONNECT-IP over HTTP/3 where the peer supports it and
//! CONNECT-UDP (RFC 9298) for UDP flows that must not be tunnelled as IP. The
//! `version` byte is reserved to distinguish the compact fallback from a
//! future session frame.
//!
//! # Authentication
//!
//! TLS 1.3 only, with mandatory mutual certificates. Two modes are supported:
//!
//! - **Mesh CA (preferred):** node certificates are signed by a mesh CA. Peers
//!   verify the chain, the certificate validity window and the expected node
//!   id (DNS SAN/CN), so a node can rotate its leaf certificate without peers
//!   re-pinning. See [`MeshCa`] and [`MeshTlsIdentity::issue_from_ca`].
//! - **Self-signed pin (fallback):** with no CA configured, the SHA-256 of the
//!   peer's DER certificate is the pinned identity, as before. This mode is
//!   explicit in [`MeshQuicConfig::trust_mode`] and is never used implicitly
//!   when a CA is configured unless `allow_self_signed` is set.
//!
//! Revoked leaf fingerprints are checked during the handshake in both modes.
//! An expired or revoked certificate is surfaced as a typed
//! [`MeshError::TunnelCertificateExpired`] /
//! [`MeshError::TunnelCertificateRevoked`] where the TLS alert reaches this
//! side; otherwise the handshake is rejected as
//! [`MeshError::TunnelUnauthenticated`]. There is no unauthenticated mode.
//!
//! # MTU / PMTU
//!
//! QUIC requires a 1200-byte minimum path MTU. The requested inner MTU is
//! 1280 or lower. At handshake time the link lowers the effective inner MTU to
//! `connection.max_datagram_size() - 1`, so a path with less headroom never
//! black-holes large packets: the sender gets a typed
//! [`crate::error::MeshError::TunnelPacketTooLarge`] instead. The TUN/dataplane
//! MTU should be set from [`crate::transport::MeshLink::mtu`] after the link is
//! established. MSS clamping remains the dataplane's responsibility; inner
//! packets larger than the effective MTU are rejected before they reach QUIC.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt;
use std::net::{IpAddr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use ozma_crypto::tls::hybrid_v1_provider as provider;
use quinn::crypto::rustls::{QuicClientConfig, QuicServerConfig};
use quinn::{
    AsyncUdpSocket, Connection, Endpoint, EndpointConfig, IdleTimeout, ServerConfig, TokioRuntime,
    TransportConfig,
};
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::client::{verify_server_name, Resumption, WebPkiServerVerifier};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer, ServerName, UnixTime};
use rustls::server::danger::{ClientCertVerified, ClientCertVerifier};
use rustls::server::{ParsedCertificate, WebPkiClientVerifier};
use rustls::{DigitallySignedStruct, DistinguishedName, RootCertStore, SignatureScheme};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::sync::Semaphore;
use tracing::{debug, warn};
use x509_parser::prelude::FromDer;

use crate::error::{MeshError, Result};
use crate::mesh_ca::{MeshCa, DEFAULT_NODE_CERT_VALIDITY};
use crate::node::MeshNode;
use crate::relay::{MeshRelayConfig, TurnRelaySocket, TURN_RELAY_QUIC_MTU};
use crate::transport::{
    format_certificate_fingerprint, parse_certificate_fingerprint, MeshLink, MeshLinkStats,
    MeshTransport, TunnelDescriptor, DEFAULT_MESH_ALPN, MAX_QUIC_TUNNEL_MTU, MIN_QUIC_TUNNEL_MTU,
};

/// Compact tunnel frame version.
pub const QUIC_TUNNEL_VERSION: u8 = 1;
/// Compact tunnel header length (the version byte).
pub const QUIC_TUNNEL_HEADER_LEN: usize = 1;

/// QUIC path MTU used when the connection starts. QUIC's guaranteed minimum
/// is 1200; 1280 matches the IPv6 minimum path MTU and leaves room for the
/// 1-byte tunnel header.
const INITIAL_QUIC_MTU: u16 = 1280;
/// Do not accept TLS early data on server-side QUIC handshakes. QUIC packets
/// sent before handshake completion must not carry replayable mesh traffic.
const QUIC_SERVER_MAX_EARLY_DATA_SIZE: u32 = 0;

/// Certificate file written by [`MeshTlsIdentity::load_or_create`].
pub const MESH_QUIC_CERT_FILE: &str = "quic-identity.cert.der";
/// Private-key file written by [`MeshTlsIdentity::load_or_create`].
pub const MESH_QUIC_KEY_FILE: &str = "quic-identity.key.der";
/// Sidecar describing the CA that issued a persisted node identity.
pub const MESH_QUIC_ISSUER_FILE: &str = "quic-identity.issuer.json";
/// Pending CSR for controller-issued enrollment (private, `0600`).
pub const MESH_QUIC_CSR_FILE: &str = "quic-identity.next.csr.pem";
/// Pending private key paired with [`MESH_QUIC_CSR_FILE`] (private, `0600`).
pub const MESH_QUIC_NEXT_KEY_FILE: &str = "quic-identity.next.key.der";
/// Persisted PEM trust chain for a controller-issued identity.
pub const MESH_QUIC_CA_CERT_FILE: &str = "mesh-ca.cert.pem";

/// Environment variable selecting the mesh QUIC listener port.
pub const MESH_QUIC_PORT_ENV: &str = "OZMA_MESH_QUIC_PORT";
/// Environment variable selecting the address/interface the mesh QUIC
/// listener binds (`IP` or `IP:PORT`).
pub const MESH_BIND_ENV: &str = "OZMA_MESH_BIND";
/// Default mesh QUIC listener port (WireGuard uses 51820).
pub const DEFAULT_MESH_QUIC_PORT: u16 = 51821;

/// A mesh TLS identity (certificate + PKCS#8 private key).
///
/// In CA mode the certificate is issued and can be rotated without peers
/// re-pinning. In self-signed mode the SHA-256 of the DER certificate is the
/// pinned peer identity. The private key is redacted from `Debug` and never
/// serialized.
pub struct MeshTlsIdentity {
    certificate: CertificateDer<'static>,
    key: PrivateKeyDer<'static>,
    fingerprint: [u8; 32],
    node_id: Option<String>,
    directory: Option<PathBuf>,
    ca_fingerprint: Option<[u8; 32]>,
    /// Leaf expiry as Unix epoch seconds, persisted with CA-issued identities.
    expires_at: Option<i64>,
    /// Overlap deadline after which the previous CA is no longer trusted.
    previous_ca_not_after: Option<i64>,
}

#[derive(Debug, Serialize, Deserialize)]
struct IdentityMetadata {
    node_id: String,
    ca_fingerprint: String,
    /// Leaf expiry, written after the certificate/key pair.
    #[serde(default)]
    expires_at: Option<i64>,
    /// Lowercase hex SHA-256 of the persisted leaf; guards against a partial
    /// write leaving a certificate and key from different enrollments.
    #[serde(default)]
    certificate_fingerprint: Option<String>,
    /// Unix epoch after which the previous (overlap) CA is no longer trusted.
    #[serde(default)]
    previous_ca_not_after: Option<i64>,
}

impl Clone for MeshTlsIdentity {
    fn clone(&self) -> Self {
        Self {
            certificate: self.certificate.clone(),
            key: self.key.clone_key(),
            fingerprint: self.fingerprint,
            node_id: self.node_id.clone(),
            directory: self.directory.clone(),
            ca_fingerprint: self.ca_fingerprint,
            expires_at: self.expires_at,
            previous_ca_not_after: self.previous_ca_not_after,
        }
    }
}

impl fmt::Debug for MeshTlsIdentity {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("MeshTlsIdentity")
            .field("certificate_len", &self.certificate.as_ref().len())
            .field("fingerprint", &self.fingerprint_hex())
            .field("node_id", &self.node_id)
            .field(
                "ca_fingerprint",
                &self
                    .ca_fingerprint
                    .map(|value| format_certificate_fingerprint(&value)),
            )
            .field("expires_at", &self.expires_at)
            .field("previous_ca_not_after", &self.previous_ca_not_after)
            .field("key", &"<redacted>")
            .finish()
    }
}

impl MeshTlsIdentity {
    /// Build an identity from DER certificate bytes and a PKCS#8 private key.
    pub fn from_pkcs8(certificate_der: Vec<u8>, private_key_der: Vec<u8>) -> Result<Self> {
        if certificate_der.is_empty() || private_key_der.is_empty() {
            return Err(MeshError::TransportInvalid(
                "mesh TLS certificate and key must not be empty".to_owned(),
            ));
        }
        let certificate = CertificateDer::from(certificate_der);
        let key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(private_key_der));
        Ok(Self {
            fingerprint: fingerprint_bytes(&certificate),
            certificate,
            key,
            node_id: None,
            directory: None,
            ca_fingerprint: None,
            expires_at: None,
            previous_ca_not_after: None,
        })
    }

    /// Attach the node id this identity was issued for (external provisioning).
    pub fn with_node_id(mut self, node_id: impl Into<String>) -> Self {
        self.node_id = Some(node_id.into());
        self
    }

    /// Generate a self-signed certificate whose CN/SAN is the Ozma node id.
    ///
    /// This is the fallback trust mode. The certificate SHA-256 fingerprint is
    /// the pinned peer identity, so regenerating an identity changes the
    /// fingerprint and therefore breaks every existing pin; persisted
    /// identities must be reused. With a mesh CA configured, use
    /// [`MeshTlsIdentity::issue_from_ca`] instead.
    pub fn generate(node_id: &str) -> Result<Self> {
        let node_id = validate_node_id(node_id)?;
        let key = rcgen::KeyPair::generate().map_err(|error| {
            MeshError::TransportInvalid(format!("generate mesh QUIC key: {error}"))
        })?;
        let mut params =
            rcgen::CertificateParams::new(vec![node_id.to_owned()]).map_err(|error| {
                MeshError::TransportInvalid(format!("mesh QUIC certificate parameters: {error}"))
            })?;
        params.distinguished_name = rcgen::DistinguishedName::new();
        params
            .distinguished_name
            .push(rcgen::DnType::CommonName, node_id.to_owned());
        params.is_ca = rcgen::IsCa::NoCa;
        let certificate = params.self_signed(&key).map_err(|error| {
            MeshError::TransportInvalid(format!("sign mesh QUIC certificate: {error}"))
        })?;
        let mut identity = Self::from_pkcs8(certificate.der().to_vec(), key.serialize_der())?;
        identity.node_id = Some(node_id.to_owned());
        Ok(identity)
    }

    /// Issue a node identity signed by `ca` with the default 90-day validity.
    ///
    /// The certificate CN/SAN is the node id. The returned identity is not
    /// persisted; use [`MeshTlsIdentity::load_or_create_issued`] for a
    /// directory-backed identity that can be rotated.
    pub fn issue_from_ca(ca: &MeshCa, node_id: &str) -> Result<Self> {
        Self::issue_from_ca_with_validity(ca, node_id, DEFAULT_NODE_CERT_VALIDITY)
    }

    /// Issue a node identity signed by `ca` with an explicit validity.
    pub fn issue_from_ca_with_validity(
        ca: &MeshCa,
        node_id: &str,
        validity: Duration,
    ) -> Result<Self> {
        let node_id = validate_node_id(node_id)?;
        let (certificate, key) = ca.issue_with_validity(node_id, validity)?;
        let mut identity = Self::from_pkcs8(certificate, key)?;
        identity.node_id = Some(node_id.to_owned());
        identity.ca_fingerprint = Some(ca.fingerprint_bytes());
        identity.expires_at = unix_now().checked_add(validity.as_secs() as i64);
        Ok(identity)
    }

    /// Load the persistent self-signed identity from `directory`, generating
    /// it on first use.
    ///
    /// The certificate and PKCS#8 key are written with `0600` permissions. A
    /// half-present pair is a typed error rather than a silent regeneration:
    /// replacing either half would change the advertised fingerprint.
    pub fn load_or_create(directory: &Path, node_id: &str) -> Result<Self> {
        let certificate_path = directory.join(MESH_QUIC_CERT_FILE);
        let key_path = directory.join(MESH_QUIC_KEY_FILE);
        std::fs::create_dir_all(directory).map_err(|error| {
            MeshError::TransportUnavailable(format!(
                "create mesh QUIC identity directory {}: {error}",
                directory.display()
            ))
        })?;
        restrict_directory(directory)?;

        match (certificate_path.is_file(), key_path.is_file()) {
            (true, true) => {
                restrict_file(&certificate_path)?;
                restrict_file(&key_path)?;
                let certificate = std::fs::read(&certificate_path)?;
                let key = std::fs::read(&key_path)?;
                let mut identity = Self::from_pkcs8(certificate, key)?;
                identity.node_id = Some(node_id.trim().to_owned());
                identity.directory = Some(directory.to_path_buf());
                Ok(identity)
            }
            (false, false) => {
                let mut identity = Self::generate(node_id)?;
                write_private_file(&certificate_path, identity.certificate_der())?;
                write_private_file(&key_path, identity.key.secret_der())?;
                identity.directory = Some(directory.to_path_buf());
                Ok(identity)
            }
            _ => Err(MeshError::TransportInvalid(format!(
                "mesh QUIC identity in {} is incomplete; expected both {} and {}",
                directory.display(),
                MESH_QUIC_CERT_FILE,
                MESH_QUIC_KEY_FILE
            ))),
        }
    }

    /// Load or create a CA-issued node identity in `directory`.
    ///
    /// The identity is reused only when both the node id and the issuing CA
    /// fingerprint match the sidecar metadata. An existing self-signed pair is
    /// replaced by a CA-issued pair (the fingerprint changes; peers trusting
    /// the CA do not need to re-pin). A half-present certificate/key pair is a
    /// typed error.
    pub fn load_or_create_issued(directory: &Path, node_id: &str, ca: &MeshCa) -> Result<Self> {
        let certificate_path = directory.join(MESH_QUIC_CERT_FILE);
        let key_path = directory.join(MESH_QUIC_KEY_FILE);
        let metadata_path = directory.join(MESH_QUIC_ISSUER_FILE);
        std::fs::create_dir_all(directory).map_err(|error| {
            MeshError::TransportUnavailable(format!(
                "create mesh QUIC identity directory {}: {error}",
                directory.display()
            ))
        })?;
        restrict_directory(directory)?;

        let node_id = validate_node_id(node_id)?;
        let ca_fingerprint = ca.fingerprint();
        let certificate_present = certificate_path.is_file();
        let key_present = key_path.is_file();

        if certificate_present != key_present {
            return Err(MeshError::TransportInvalid(format!(
                "mesh QUIC identity in {} is incomplete; expected both {} and {}",
                directory.display(),
                MESH_QUIC_CERT_FILE,
                MESH_QUIC_KEY_FILE
            )));
        }

        if certificate_present && key_present && metadata_path.is_file() {
            restrict_file(&certificate_path)?;
            restrict_file(&key_path)?;
            restrict_file(&metadata_path)?;
            let metadata = std::fs::read(&metadata_path)?;
            let metadata: IdentityMetadata =
                serde_json::from_slice(&metadata).map_err(|error| {
                    MeshError::TransportInvalid(format!(
                        "parse mesh QUIC identity metadata {}: {error}",
                        metadata_path.display()
                    ))
                })?;
            if metadata.node_id == node_id && metadata.ca_fingerprint == ca_fingerprint {
                let certificate = std::fs::read(&certificate_path)?;
                let key = std::fs::read(&key_path)?;
                let mut identity = Self::from_pkcs8(certificate, key)?;
                if let Some(expected) = &metadata.certificate_fingerprint {
                    if expected != &identity.fingerprint() {
                        return Err(MeshError::TransportInvalid(format!(
                            "mesh QUIC identity in {} does not match its persisted fingerprint",
                            directory.display()
                        )));
                    }
                }
                identity.node_id = Some(node_id.to_owned());
                identity.directory = Some(directory.to_path_buf());
                identity.ca_fingerprint = Some(ca.fingerprint_bytes());
                identity.expires_at = metadata.expires_at;
                return Ok(identity);
            }
            warn!(
                node_id = %node_id,
                "mesh QUIC identity metadata does not match the configured CA; reissuing"
            );
        }

        let identity = Self::issue_from_ca(ca, node_id)?;
        persist_issued_identity(&identity, ca, directory)?;
        let mut identity = identity;
        identity.directory = Some(directory.to_path_buf());
        Ok(identity)
    }

    /// Issue a fresh key/certificate signed by the same CA, persist it
    /// atomically (`0600`) and return the new identity.
    ///
    /// Existing TLS connections are unaffected: only new handshakes use the
    /// rotated certificate. The caller must reload the listener/connector
    /// identity (see [`QuicTunnelListener::reload_identity`] and
    /// [`QuicTunnelConnector::set_identity`]).
    pub fn rotate(&self, ca: &MeshCa) -> Result<Self> {
        let Some(node_id) = self.node_id.as_deref() else {
            return Err(MeshError::RotationInvalid(
                "mesh QUIC identity has no node id; cannot rotate".to_owned(),
            ));
        };
        if let Some(current_ca) = self.ca_fingerprint {
            if current_ca != ca.fingerprint_bytes() {
                return Err(MeshError::RotationInvalid(
                    "mesh QUIC identity was issued by a different mesh CA".to_owned(),
                ));
            }
        }
        let Some(directory) = self.directory.as_deref() else {
            return Err(MeshError::RotationInvalid(
                "mesh QUIC identity is not directory-backed; cannot persist a rotation".to_owned(),
            ));
        };
        let mut rotated = Self::issue_from_ca(ca, node_id)?;
        persist_issued_identity(&rotated, ca, directory)?;
        rotated.directory = Some(directory.to_path_buf());
        Ok(rotated)
    }

    /// DER certificate bytes.
    pub fn certificate_der(&self) -> &[u8] {
        self.certificate.as_ref()
    }

    /// Sign a caller-provided message with this identity's private key.
    ///
    /// The key remains inside the identity and is never serialized or exposed
    /// to callers. Connect uses this only for a short-lived, server-issued
    /// proof-of-possession challenge.
    pub fn sign_message(&self, message: &[u8]) -> Result<(SignatureScheme, Vec<u8>)> {
        let key = rustls::crypto::ring::sign::any_supported_type(&self.key).map_err(|error| {
            MeshError::TransportInvalid(format!("load mesh QUIC signing key: {error}"))
        })?;
        let schemes = [
            SignatureScheme::ECDSA_NISTP256_SHA256,
            SignatureScheme::ECDSA_NISTP384_SHA384,
            SignatureScheme::ECDSA_NISTP521_SHA512,
            SignatureScheme::ED25519,
            SignatureScheme::RSA_PSS_SHA256,
            SignatureScheme::RSA_PSS_SHA384,
            SignatureScheme::RSA_PSS_SHA512,
            SignatureScheme::RSA_PKCS1_SHA256,
            SignatureScheme::RSA_PKCS1_SHA384,
            SignatureScheme::RSA_PKCS1_SHA512,
        ];
        let signer = key.choose_scheme(&schemes).ok_or_else(|| {
            MeshError::TransportInvalid(
                "mesh QUIC identity key has no supported Connect proof signature scheme".to_owned(),
            )
        })?;
        signer
            .sign(message)
            .map(|signature| (signer.scheme(), signature))
            .map_err(|error| {
                MeshError::TransportInvalid(format!("sign mesh QUIC identity challenge: {error}"))
            })
    }

    /// Lowercase hex SHA-256 of the DER certificate.
    pub fn fingerprint(&self) -> String {
        self.fingerprint_hex()
    }

    /// Raw SHA-256 of the DER certificate.
    pub fn fingerprint_bytes(&self) -> [u8; 32] {
        self.fingerprint
    }

    /// Node id this identity was issued for, when known.
    pub fn node_id(&self) -> Option<&str> {
        self.node_id.as_deref()
    }

    /// Lowercase hex fingerprint of the issuing CA, when CA-issued.
    pub fn issued_by_ca(&self) -> Option<String> {
        self.ca_fingerprint
            .map(|fingerprint| format_certificate_fingerprint(&fingerprint))
    }

    /// Leaf expiry as Unix epoch seconds, when known.
    pub fn expires_at(&self) -> Option<i64> {
        self.expires_at
    }

    /// Rotation-overlap deadline for the previous CA, when known.
    pub fn previous_ca_not_after(&self) -> Option<i64> {
        self.previous_ca_not_after
    }

    /// True when the leaf is absent, expired, or expires within `window`.
    ///
    /// A self-signed identity has no persisted expiry and never reports
    /// renewal; it must be replaced by CA enrollment explicitly.
    pub fn needs_renewal(&self, now: i64, window: Duration) -> bool {
        self.ca_fingerprint.is_some()
            && self
                .expires_at
                .is_none_or(|expiry| expiry <= now.saturating_add(window.as_secs() as i64))
    }

    /// Generate a fresh key and PKCS#10 CSR for controller enrollment.
    ///
    /// The CSR and its key are written to `0600` *pending* files
    /// ([`MESH_QUIC_CSR_FILE`], [`MESH_QUIC_NEXT_KEY_FILE`]); the current
    /// identity is untouched until [`MeshTlsIdentity::commit_issued`] succeeds,
    /// so a failed enrollment leaves the old certificate usable.
    pub fn prepare_csr(directory: &Path, node_id: &str) -> Result<String> {
        let node_id = validate_node_id(node_id)?;
        std::fs::create_dir_all(directory).map_err(|error| {
            MeshError::TransportUnavailable(format!(
                "create mesh QUIC identity directory {}: {error}",
                directory.display()
            ))
        })?;
        restrict_directory(directory)?;

        let key = rcgen::KeyPair::generate().map_err(|error| {
            MeshError::TransportInvalid(format!("generate mesh enrollment key: {error}"))
        })?;
        let mut params =
            rcgen::CertificateParams::new(vec![node_id.to_owned()]).map_err(|error| {
                MeshError::TransportInvalid(format!(
                    "mesh node id {node_id:?} cannot be a certificate SAN: {error}"
                ))
            })?;
        params.distinguished_name = rcgen::DistinguishedName::new();
        params
            .distinguished_name
            .push(rcgen::DnType::CommonName, node_id.to_owned());
        params.is_ca = rcgen::IsCa::NoCa;
        let csr = params.serialize_request(&key).map_err(|error| {
            MeshError::TransportInvalid(format!("build mesh enrollment CSR: {error}"))
        })?;
        let csr_pem = csr
            .pem()
            .map_err(|error| MeshError::TransportInvalid(format!("encode CSR PEM: {error}")))?;
        write_private_file(
            &directory.join(MESH_QUIC_NEXT_KEY_FILE),
            &key.serialize_der(),
        )?;
        write_private_file(&directory.join(MESH_QUIC_CSR_FILE), csr_pem.as_bytes())?;
        Ok(csr_pem)
    }

    /// Validate a controller-issued leaf and CA chain, then persist them
    /// atomically with the pending enrollment key.
    ///
    /// The leaf must chain to the CA, be currently valid, and carry exactly the
    /// node id as its DNS SAN. A bad response is a typed error and the old
    /// identity files are never replaced. Returns the new identity and the DER
    /// CA certificate peers must trust.
    pub fn commit_issued(
        directory: &Path,
        node_id: &str,
        certificate_pem: &str,
        chain_pem: &str,
        expires_at: Option<i64>,
        previous_ca_not_after: Option<i64>,
    ) -> Result<(Self, Vec<Vec<u8>>)> {
        let node_id = validate_node_id(node_id)?;
        let certificate = decode_pem_certificate(certificate_pem)?;
        let ca_certificates = decode_pem_certificates(chain_pem)?;
        let key_path = directory.join(MESH_QUIC_NEXT_KEY_FILE);
        let key = std::fs::read(&key_path).map_err(|error| {
            MeshError::TransportUnavailable(format!(
                "read pending mesh enrollment key {}: {error}",
                key_path.display()
            ))
        })?;
        let mut selected = None;
        let mut expiry = None;
        for ca_certificate in &ca_certificates {
            match validate_issued_certificate(
                &certificate,
                ca_certificate,
                &key,
                node_id,
                expires_at,
            ) {
                Ok(value) => {
                    selected = Some(ca_certificate.clone());
                    expiry = Some(value);
                    break;
                }
                Err(error) => {
                    debug!(%error, "mesh CA chain candidate did not sign the leaf");
                }
            }
        }
        let Some(signing_ca) = selected else {
            return Err(MeshError::TransportInvalid(
                "issued mesh certificate does not chain to any advertised mesh CA".to_owned(),
            ));
        };
        let expires_at = expiry.unwrap_or_else(unix_now);

        let mut identity = Self::from_pkcs8(certificate, key)?;
        identity.node_id = Some(node_id.to_owned());
        identity.directory = Some(directory.to_path_buf());
        identity.ca_fingerprint =
            Some(fingerprint_bytes(&CertificateDer::from(signing_ca.clone())));
        identity.expires_at = Some(expires_at);
        identity.previous_ca_not_after = previous_ca_not_after;
        persist_issued_pem(&identity, &ca_certificates, directory)?;
        let _ = std::fs::remove_file(directory.join(MESH_QUIC_CSR_FILE));
        let _ = std::fs::remove_file(directory.join(MESH_QUIC_NEXT_KEY_FILE));
        Ok((identity, ca_certificates))
    }

    /// Load a persisted controller-issued identity and its CA chain.
    ///
    /// Returns `Ok(None)` when no certificate, key or issuer metadata exists;
    /// a partial or inconsistent set is a typed error rather than a silent
    /// regeneration.
    pub fn load_issued(directory: &Path, node_id: &str) -> Result<Option<(Self, Vec<Vec<u8>>)>> {
        let certificate_path = directory.join(MESH_QUIC_CERT_FILE);
        let key_path = directory.join(MESH_QUIC_KEY_FILE);
        let metadata_path = directory.join(MESH_QUIC_ISSUER_FILE);
        let ca_path = directory.join(MESH_QUIC_CA_CERT_FILE);
        if !certificate_path.exists()
            && !key_path.exists()
            && !metadata_path.exists()
            && !ca_path.exists()
        {
            return Ok(None);
        }
        if !certificate_path.is_file()
            || !key_path.is_file()
            || !metadata_path.is_file()
            || !ca_path.is_file()
        {
            return Err(MeshError::TransportInvalid(format!(
                "mesh QUIC CA identity in {} is incomplete",
                directory.display()
            )));
        }
        restrict_file(&certificate_path)?;
        restrict_file(&key_path)?;
        restrict_file(&metadata_path)?;
        restrict_file(&ca_path)?;
        let metadata: IdentityMetadata = serde_json::from_slice(&std::fs::read(&metadata_path)?)
            .map_err(|error| {
                MeshError::TransportInvalid(format!(
                    "parse mesh QUIC identity metadata {}: {error}",
                    metadata_path.display()
                ))
            })?;
        let node_id = validate_node_id(node_id)?;
        if metadata.node_id != node_id {
            return Ok(None);
        }
        let ca_pem = String::from_utf8(std::fs::read(&ca_path)?).map_err(|_| {
            MeshError::TransportInvalid("mesh QUIC CA certificate is not UTF-8 PEM".to_owned())
        })?;
        let ca_certificates = decode_pem_certificates(&ca_pem)?;
        let mut ca_certificates = ca_certificates;
        if metadata
            .previous_ca_not_after
            .is_some_and(|deadline| unix_now() >= deadline)
        {
            // The overlap is over: only the current CA remains trusted. A leaf
            // signed by the previous CA then fails validation below, forcing a
            // fresh enrollment instead of continuing to trust an old leaf.
            ca_certificates.truncate(1);
        }
        let ca_fingerprints = ca_certificates
            .iter()
            .map(|der| {
                format_certificate_fingerprint(&fingerprint_bytes(&CertificateDer::from(
                    der.clone(),
                )))
            })
            .collect::<Vec<_>>();
        if !ca_fingerprints
            .iter()
            .any(|fingerprint| fingerprint.eq_ignore_ascii_case(&metadata.ca_fingerprint))
        {
            return Err(MeshError::TransportInvalid(format!(
                "mesh QUIC identity in {} does not match its CA chain",
                directory.display()
            )));
        }
        let certificate = std::fs::read(&certificate_path)?;
        let cert_der = CertificateDer::from(certificate.clone());
        if let Some(expected) = &metadata.certificate_fingerprint {
            if expected != &format_certificate_fingerprint(&fingerprint_bytes(&cert_der)) {
                return Err(MeshError::TransportInvalid(format!(
                    "mesh QUIC identity in {} does not match its persisted fingerprint",
                    directory.display()
                )));
            }
        }
        let key = std::fs::read(&key_path)?;
        let mut signing_ca = None;
        let mut expires_at = None;
        for ca_certificate in &ca_certificates {
            if let Ok(value) = validate_issued_certificate(
                &certificate,
                ca_certificate,
                &key,
                node_id,
                metadata.expires_at,
            ) {
                signing_ca = Some(ca_certificate.clone());
                expires_at = Some(value);
                break;
            }
        }
        let Some(signing_ca) = signing_ca else {
            return Err(MeshError::TransportInvalid(format!(
                "mesh QUIC identity in {} does not chain to its persisted CA chain",
                directory.display()
            )));
        };
        let mut identity = Self::from_pkcs8(certificate, key)?;
        identity.node_id = Some(node_id.to_owned());
        identity.directory = Some(directory.to_path_buf());
        identity.ca_fingerprint = Some(fingerprint_bytes(&CertificateDer::from(signing_ca)));
        identity.expires_at = expires_at;
        identity.previous_ca_not_after = metadata.previous_ca_not_after;
        Ok(Some((identity, ca_certificates)))
    }

    fn fingerprint_hex(&self) -> String {
        format_certificate_fingerprint(&self.fingerprint)
    }

    fn key(&self) -> PrivateKeyDer<'static> {
        self.key.clone_key()
    }
}

fn validate_node_id(node_id: &str) -> Result<&str> {
    let node_id = node_id.trim();
    if node_id.is_empty() || node_id.len() > 255 {
        return Err(MeshError::TransportInvalid(
            "mesh QUIC certificate node id must be 1-255 bytes".to_owned(),
        ));
    }
    Ok(node_id)
}

fn persist_issued_identity(
    identity: &MeshTlsIdentity,
    ca: &MeshCa,
    directory: &Path,
) -> Result<()> {
    let metadata = IdentityMetadata {
        node_id: identity
            .node_id
            .clone()
            .ok_or_else(|| MeshError::TransportInvalid("identity has no node id".to_owned()))?,
        ca_fingerprint: ca.fingerprint(),
        expires_at: identity.expires_at,
        certificate_fingerprint: Some(identity.fingerprint()),
        previous_ca_not_after: None,
    };
    let metadata = serde_json::to_vec(&metadata)?;
    write_private_file(
        &directory.join(MESH_QUIC_CERT_FILE),
        identity.certificate_der(),
    )?;
    write_private_file(
        &directory.join(MESH_QUIC_KEY_FILE),
        identity.key.secret_der(),
    )?;
    write_private_file(&directory.join(MESH_QUIC_ISSUER_FILE), &metadata)?;
    let ca_pem = encode_pem_certificate(ca.certificate_der(), "CERTIFICATE")?;
    write_private_file(&directory.join(MESH_QUIC_CA_CERT_FILE), ca_pem.as_bytes())?;
    Ok(())
}

/// Persist a controller-issued leaf, key, CA chain and metadata.
///
/// The certificate/key pair is written first and metadata last; a partial
/// write is therefore rejected by [`MeshTlsIdentity::load_issued`] instead of
/// presenting a mismatched key/certificate.
fn persist_issued_pem(
    identity: &MeshTlsIdentity,
    ca_certificates_der: &[Vec<u8>],
    directory: &Path,
) -> Result<()> {
    let signing_ca = ca_certificates_der
        .first()
        .ok_or_else(|| MeshError::TransportInvalid("mesh CA chain must not be empty".to_owned()))?;
    let mut ca_pem = String::new();
    for der in ca_certificates_der {
        ca_pem.push_str(&encode_pem_certificate(der, "CERTIFICATE")?);
    }
    let metadata = IdentityMetadata {
        node_id: identity
            .node_id
            .clone()
            .ok_or_else(|| MeshError::TransportInvalid("identity has no node id".to_owned()))?,
        ca_fingerprint: identity
            .ca_fingerprint
            .map(|fingerprint| format_certificate_fingerprint(&fingerprint))
            .unwrap_or_else(|| {
                format_certificate_fingerprint(&fingerprint_bytes(&CertificateDer::from(
                    signing_ca.clone(),
                )))
            }),
        expires_at: identity.expires_at,
        certificate_fingerprint: Some(identity.fingerprint()),
        previous_ca_not_after: identity.previous_ca_not_after,
    };
    let metadata = serde_json::to_vec(&metadata)?;
    write_private_file(
        &directory.join(MESH_QUIC_CERT_FILE),
        identity.certificate_der(),
    )?;
    write_private_file(
        &directory.join(MESH_QUIC_KEY_FILE),
        identity.key.secret_der(),
    )?;
    write_private_file(&directory.join(MESH_QUIC_CA_CERT_FILE), ca_pem.as_bytes())?;
    write_private_file(&directory.join(MESH_QUIC_ISSUER_FILE), &metadata)?;
    Ok(())
}

fn unix_now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| i64::try_from(duration.as_secs()).unwrap_or(i64::MAX))
        .unwrap_or(0)
}

/// Decode exactly one PEM certificate block into DER.
fn decode_pem_certificate(pem: &str) -> Result<Vec<u8>> {
    let mut certificates = decode_pem_certificates(pem)?;
    if certificates.len() != 1 {
        return Err(MeshError::TransportInvalid(
            "mesh CA certificate PEM contains more than one certificate".to_owned(),
        ));
    }
    Ok(certificates.remove(0))
}

/// Decode every PEM certificate block, preserving order (current CA first).
fn decode_pem_certificates(pem: &str) -> Result<Vec<Vec<u8>>> {
    use base64::{engine::general_purpose::STANDARD as B64, Engine as _};

    let begin = "-----BEGIN CERTIFICATE-----";
    let end = "-----END CERTIFICATE-----";
    let mut certificates = Vec::new();
    let mut remaining = pem;
    while let Some(start) = remaining.find(begin) {
        let body_start = start + begin.len();
        let relative_end = remaining[body_start..].find(end).ok_or_else(|| {
            MeshError::TransportInvalid("mesh CA certificate PEM has no END marker".to_owned())
        })?;
        let body = &remaining[body_start..body_start + relative_end];
        let der = B64
            .decode(body.split_whitespace().collect::<String>())
            .map_err(|error| {
                MeshError::TransportInvalid(format!("decode mesh certificate PEM: {error}"))
            })?;
        if der.is_empty() {
            return Err(MeshError::TransportInvalid(
                "mesh certificate PEM is empty".to_owned(),
            ));
        }
        certificates.push(der);
        remaining = &remaining[body_start + relative_end + end.len()..];
    }
    if certificates.is_empty() {
        return Err(MeshError::TransportInvalid(
            "mesh CA certificate PEM has no BEGIN marker".to_owned(),
        ));
    }
    Ok(certificates)
}

fn encode_pem_certificate(der: &[u8], label: &str) -> Result<String> {
    use base64::{engine::general_purpose::STANDARD as B64, Engine as _};
    use std::fmt::Write as _;

    let encoded = B64.encode(der);
    let mut pem = format!("-----BEGIN {label}-----\n");
    for chunk in encoded.as_bytes().chunks(64) {
        pem.push_str(std::str::from_utf8(chunk).unwrap_or_default());
        pem.push('\n');
    }
    let _ = writeln!(pem, "-----END {label}-----");
    Ok(pem)
}

/// Validate a controller-issued certificate against the CA, key and node id.
///
/// Returns the certificate's real `not_after` epoch. The advertised expiry is
/// only a hint; the certificate is authoritative.
fn validate_issued_certificate(
    certificate_der: &[u8],
    ca_certificate_der: &[u8],
    private_key_der: &[u8],
    node_id: &str,
    advertised_expiry: Option<i64>,
) -> Result<i64> {
    use x509_parser::prelude::FromDer;

    let (_, ca) = x509_parser::certificate::X509Certificate::from_der(ca_certificate_der).map_err(
        |error| MeshError::TransportInvalid(format!("parse mesh CA certificate: {error}")),
    )?;
    if !ca.is_ca() {
        return Err(MeshError::TransportInvalid(
            "supplied mesh trust anchor is not a CA certificate".to_owned(),
        ));
    }
    let (_, leaf) =
        x509_parser::certificate::X509Certificate::from_der(certificate_der).map_err(|error| {
            MeshError::TransportInvalid(format!("parse issued mesh certificate: {error}"))
        })?;
    if &leaf.tbs_certificate.issuer != ca.subject() {
        return Err(MeshError::TransportInvalid(
            "issued mesh certificate was not issued by the supplied CA".to_owned(),
        ));
    }
    leaf.verify_signature(Some(ca.public_key()))
        .map_err(|error| {
            MeshError::TransportInvalid(format!(
                "issued mesh certificate signature is invalid: {error}"
            ))
        })?;
    let dns_names = leaf
        .subject_alternative_name()
        .map_err(|error| {
            MeshError::TransportInvalid(format!("parse issued mesh certificate SAN: {error}"))
        })?
        .map(|san| {
            san.value
                .general_names
                .iter()
                .filter_map(|name| match name {
                    x509_parser::extensions::GeneralName::DNSName(name) => Some(*name),
                    _ => None,
                })
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    if dns_names != [node_id] {
        return Err(MeshError::TransportInvalid(format!(
            "issued mesh certificate SAN {dns_names:?} does not match node {node_id:?}"
        )));
    }
    let key = rcgen::KeyPair::try_from(private_key_der).map_err(|error| {
        MeshError::TransportInvalid(format!("parse pending mesh enrollment key: {error}"))
    })?;
    if leaf.public_key().raw != key.public_key_der() {
        return Err(MeshError::TransportInvalid(
            "issued mesh certificate does not match the pending private key".to_owned(),
        ));
    }
    let now = unix_now();
    let not_before = leaf.tbs_certificate.validity.not_before.timestamp();
    let not_after = leaf.tbs_certificate.validity.not_after.timestamp();
    if not_before > now.saturating_add(300) {
        return Err(MeshError::TransportInvalid(
            "issued mesh certificate is not valid yet".to_owned(),
        ));
    }
    if not_after <= now {
        return Err(MeshError::TunnelCertificateExpired(
            "issued mesh certificate is already expired".to_owned(),
        ));
    }
    if let Some(advertised) = advertised_expiry {
        if advertised.saturating_add(300) < not_after || advertised.saturating_sub(300) > not_after
        {
            warn!(
                advertised,
                not_after,
                "issued mesh certificate expiry differs from the response; using the certificate"
            );
        }
    }
    Ok(not_after)
}

/// A peer the QUIC listener will accept, identified by its certificate pin.
#[derive(Clone, Debug)]
pub struct TrustedMeshPeer {
    /// Mesh identity associated with the certificate.
    pub node: MeshNode,
    /// Lowercase hex SHA-256 advertised in the peer's mesh record.
    pub certificate_fingerprint: String,
    digest: [u8; 32],
}

impl TrustedMeshPeer {
    /// Build a trust entry, validating the fingerprint format.
    pub fn new(node: MeshNode, certificate_fingerprint: impl Into<String>) -> Result<Self> {
        let certificate_fingerprint = certificate_fingerprint.into();
        let digest = parse_certificate_fingerprint(&certificate_fingerprint)?;
        Ok(Self {
            node,
            certificate_fingerprint,
            digest,
        })
    }
}

/// Serializable CA/trust policy for a QUIC mesh node.
///
/// Controller/Connect distribution of this bundle is a follow-up; the runtime
/// consumes it through [`MeshQuicConfig::with_trust_config`]. The signing CA
/// key is intentionally absent and never serialized.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MeshQuicTrustConfig {
    /// DER mesh CA certificate (the current/primary trust anchor).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ca_certificate: Option<Vec<u8>>,
    /// Additional DER CA certificates trusted during a rotation overlap.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub additional_ca_certificates: Vec<Vec<u8>>,
    /// Path to a DER mesh CA certificate (used when `ca_certificate` is empty).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ca_path: Option<PathBuf>,
    /// Expected SHA-256 of the primary CA certificate.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trusted_ca_fingerprint: Option<String>,
    /// Revoked leaf certificate fingerprints (lowercase hex).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub revoked_fingerprints: Vec<String>,
    /// Revoked leaf certificate serials (lowercase hex, no `0x`). Legacy,
    /// unscoped entries for explicit operator configuration only; signed feeds
    /// populate [`Self::revoked_serial_issuers`].
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub revoked_serials: Vec<String>,
    /// Revoked leaf serials scoped to the SHA-256 fingerprint of their issuing
    /// CA. Key ids are lowercase hex; values are lowercase hex serials.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub revoked_serial_issuers: BTreeMap<String, Vec<String>>,
    /// Deadline after which the previous CA in the rotation chain is no longer
    /// trusted for new handshakes. `None` keeps every configured anchor.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous_ca_not_after: Option<i64>,
    /// Accept pinned self-signed peers (migration only).
    #[serde(default)]
    pub allow_self_signed: bool,
}

/// How QUIC mesh peers authenticate each other.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MeshQuicTrustMode {
    /// No CA configured: the leaf certificate SHA-256 is pinned.
    SelfSignedPin,
    /// Mesh CA configured: chains, validity and node-id SAN/CN are verified.
    MeshCa {
        /// Lowercase hex SHA-256 of the trusted CA certificate.
        ca_fingerprint: String,
        /// Whether pinned self-signed peers are also accepted.
        allow_self_signed: bool,
    },
}

impl fmt::Display for MeshQuicTrustMode {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::SelfSignedPin => formatter.write_str("self-signed-pin"),
            Self::MeshCa {
                ca_fingerprint,
                allow_self_signed,
            } => write!(
                formatter,
                "mesh-ca:{ca_fingerprint}{}",
                if *allow_self_signed {
                    ",allow-self-signed"
                } else {
                    ""
                }
            ),
        }
    }
}

/// Resolved CA trust anchors for one listener/connector.
#[derive(Clone)]
struct CaTrust {
    certificates: Vec<CertificateDer<'static>>,
    fingerprints: Vec<[u8; 32]>,
    /// Overlap deadline for the previous CA. The current CA is always first.
    previous_ca_not_after: Option<i64>,
    allow_self_signed: bool,
}

impl CaTrust {
    fn primary_fingerprint(&self) -> [u8; 32] {
        self.fingerprints.first().copied().unwrap_or([0u8; 32])
    }

    /// Anchors trusted for a handshake at `now_epoch`.
    ///
    /// During a rotation overlap the previous CA is trusted only until the
    /// advertised deadline. Checking at handshake time (rather than only when
    /// the identity file is loaded) stops a long-running listener from
    /// accepting old-CA leaves after the overlap.
    fn active_certificates(&self, now_epoch: i64) -> &[CertificateDer<'static>] {
        if self
            .previous_ca_not_after
            .is_some_and(|deadline| now_epoch >= deadline)
            && self.certificates.len() > 1
        {
            &self.certificates[..1]
        } else {
            &self.certificates
        }
    }

    /// SHA-256 of the CA whose SubjectKeyIdentifier matches `certificate`'s
    /// AuthorityKeyIdentifier. Used to scope serial revocations to an issuer.
    fn issuer_fingerprint(&self, certificate_der: &[u8]) -> Option<[u8; 32]> {
        let (_, certificate) =
            x509_parser::certificate::X509Certificate::from_der(certificate_der).ok()?;
        let mut authority_key_id: Option<&[u8]> = None;
        for extension in certificate.extensions() {
            if let x509_parser::extensions::ParsedExtension::AuthorityKeyIdentifier(aki) =
                extension.parsed_extension()
            {
                authority_key_id = aki.key_identifier.as_ref().map(|id| id.0);
            }
        }
        let authority_key_id = authority_key_id?;
        for (index, ca_der) in self.certificates.iter().enumerate() {
            let Ok((_, ca)) = x509_parser::certificate::X509Certificate::from_der(ca_der.as_ref())
            else {
                continue;
            };
            for extension in ca.extensions() {
                if let x509_parser::extensions::ParsedExtension::SubjectKeyIdentifier(key_id) =
                    extension.parsed_extension()
                {
                    if key_id.0 == authority_key_id {
                        return self.fingerprints.get(index).copied();
                    }
                }
            }
        }
        None
    }
}

fn resolve_ca_trust_with_deadline(
    certificate_der: Vec<Vec<u8>>,
    trusted_ca_fingerprint: Option<&str>,
    allow_self_signed: bool,
    previous_ca_not_after: Option<i64>,
) -> Result<CaTrust> {
    if certificate_der.is_empty() {
        return Err(MeshError::TransportInvalid(
            "mesh CA certificate must not be empty".to_owned(),
        ));
    }
    let mut certificates = Vec::with_capacity(certificate_der.len());
    let mut fingerprints = Vec::with_capacity(certificate_der.len());
    for der in certificate_der {
        if der.is_empty() {
            return Err(MeshError::TransportInvalid(
                "mesh CA certificate must not be empty".to_owned(),
            ));
        }
        let certificate = CertificateDer::from(der);
        let fingerprint = fingerprint_bytes(&certificate);
        if fingerprints.contains(&fingerprint) {
            continue;
        }
        fingerprints.push(fingerprint);
        certificates.push(certificate);
    }
    if let Some(expected) = trusted_ca_fingerprint {
        let expected = parse_certificate_fingerprint(expected)?;
        if fingerprints.first().copied() != Some(expected) {
            return Err(MeshError::TransportInvalid(format!(
                "mesh CA certificate fingerprint {} does not match trusted_ca_fingerprint {}",
                format_certificate_fingerprint(&fingerprints[0]),
                format_certificate_fingerprint(&expected)
            )));
        }
    }
    Ok(CaTrust {
        certificates,
        fingerprints,
        previous_ca_not_after,
        allow_self_signed,
    })
}

impl fmt::Debug for CaTrust {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("CaTrust")
            .field(
                "ca_fingerprint",
                &format_certificate_fingerprint(&self.primary_fingerprint()),
            )
            .field("trusted_cas", &self.certificates.len())
            .field("allow_self_signed", &self.allow_self_signed)
            .finish()
    }
}

/// Listener trust table: pinned leaves and CA-authorized node ids.
#[derive(Debug, Default)]
struct MeshTrustSet {
    pinned: HashMap<[u8; 32], MeshNode>,
    members: HashMap<String, MeshNode>,
}

impl MeshTrustSet {
    fn insert(&mut self, peer: TrustedMeshPeer, ca_mode: bool) -> Result<()> {
        if ca_mode {
            // CA mode is keyed by node id; replacing a leaf pin is expected
            // when a peer rotates. The pin is retained only for the explicit
            // `allow_self_signed` fallback.
            if let Some(previous) = self.members.get(&peer.node.id) {
                if previous.mesh_ip != peer.node.mesh_ip {
                    return Err(MeshError::TransportInvalid(format!(
                        "peer {} is already trusted with mesh IP {}",
                        peer.node.id, previous.mesh_ip
                    )));
                }
            }
            self.pinned.retain(|_, node| node.id != peer.node.id);
            self.pinned.insert(peer.digest, peer.node.clone());
            self.members.insert(peer.node.id.clone(), peer.node);
            return Ok(());
        }

        if let Some(existing) = self.pinned.get(&peer.digest) {
            if existing.id == peer.node.id {
                return Ok(());
            }
            return Err(MeshError::TransportInvalid(format!(
                "QUIC certificate for peer {} is already pinned to peer {}",
                peer.node.id, existing.id
            )));
        }
        if self.pinned.values().any(|node| node.id == peer.node.id) {
            return Err(MeshError::TransportInvalid(format!(
                "peer {} already has a different trusted QUIC certificate",
                peer.node.id
            )));
        }
        self.pinned.insert(peer.digest, peer.node.clone());
        self.members.insert(peer.node.id.clone(), peer.node);
        Ok(())
    }

    fn remove(&mut self, node_id: &str) -> Option<MeshNode> {
        self.pinned.retain(|_, node| node.id != node_id);
        self.members.remove(node_id)
    }

    fn len(&self) -> usize {
        self.members.len()
    }
}

fn certificate_matches_node(certificate: &CertificateDer<'_>, node_id: &str) -> bool {
    let Ok(parsed) = ParsedCertificate::try_from(certificate) else {
        return false;
    };
    let Ok(name) = ServerName::try_from(node_id.to_owned()) else {
        return false;
    };
    verify_server_name(&parsed, &name).is_ok()
}

/// QUIC tunnel configuration.
///
/// The admission limits below bound pending Incoming state and concurrent
/// listener accepts. They do not implement per-source IP rate limiting.
#[derive(Clone, Debug)]
pub struct QuicTunnelConfig {
    /// ALPN offered/accepted. Defaults to `ozma-mesh/1`.
    pub alpn: String,
    /// Requested inner MTU; lowered to the connection datagram budget.
    pub mtu: u16,
    /// TLS handshake timeout.
    pub handshake_timeout: Duration,
    /// Maximum number of incoming connections waiting for application
    /// acceptance. Defaults to 128, below Quinn's 65,536 default.
    pub max_pending_incoming: usize,
    /// Maximum bytes buffered for one incoming connection before acceptance.
    /// Defaults to 64 KiB, below Quinn's 10 MiB default.
    pub max_incoming_buffer_bytes: u64,
    /// Maximum bytes buffered across all incoming connections before
    /// acceptance. Defaults to 4 MiB, below Quinn's 100 MiB default.
    pub max_total_incoming_buffer_bytes: u64,
    /// Maximum simultaneous calls to [`QuicTunnelListener::accept`] that may
    /// wait for or complete a TLS handshake. Defaults to 8.
    pub max_concurrent_handshakes: usize,
    /// QUIC idle timeout.
    pub idle_timeout: Duration,
    /// Keep-alive interval.
    pub keep_alive_interval: Option<Duration>,
    /// TLS server name sent by the client. Certificate identity is the pinned
    /// fingerprint, not this name.
    pub server_name: String,
}

impl Default for QuicTunnelConfig {
    fn default() -> Self {
        Self {
            alpn: DEFAULT_MESH_ALPN.to_owned(),
            mtu: MAX_QUIC_TUNNEL_MTU,
            handshake_timeout: Duration::from_secs(10),
            max_pending_incoming: 128,
            max_incoming_buffer_bytes: 64 * 1024,
            max_total_incoming_buffer_bytes: 4 * 1024 * 1024,
            max_concurrent_handshakes: 8,
            idle_timeout: Duration::from_secs(30),
            keep_alive_interval: Some(Duration::from_secs(10)),
            server_name: "ozma-mesh".to_owned(),
        }
    }
}

impl QuicTunnelConfig {
    fn validate(&self) -> Result<()> {
        if self.alpn.is_empty() || self.alpn.len() > 255 {
            return Err(MeshError::TransportInvalid(
                "QUIC tunnel ALPN must be 1-255 bytes".to_owned(),
            ));
        }
        if !(MIN_QUIC_TUNNEL_MTU..=MAX_QUIC_TUNNEL_MTU).contains(&self.mtu) {
            return Err(MeshError::TunnelMtu(format!(
                "QUIC inner MTU {} must be in {}..={}",
                self.mtu, MIN_QUIC_TUNNEL_MTU, MAX_QUIC_TUNNEL_MTU
            )));
        }
        if self.server_name.is_empty() {
            return Err(MeshError::TransportInvalid(
                "QUIC tunnel server name must not be empty".to_owned(),
            ));
        }
        if self.max_pending_incoming == 0 || self.max_pending_incoming > 65_536 {
            return Err(MeshError::TransportInvalid(
                "QUIC pending incoming limit must be in 1..=65536".to_owned(),
            ));
        }
        if self.max_incoming_buffer_bytes == 0 || self.max_incoming_buffer_bytes > 10 * 1024 * 1024
        {
            return Err(MeshError::TransportInvalid(
                "QUIC per-incoming buffer limit must be in 1..=10485760 bytes".to_owned(),
            ));
        }
        if self.max_total_incoming_buffer_bytes < self.max_incoming_buffer_bytes
            || self.max_total_incoming_buffer_bytes > 100 * 1024 * 1024
        {
            return Err(MeshError::TransportInvalid(
                "QUIC total incoming buffer limit must be at least the per-incoming limit and at most 104857600 bytes".to_owned(),
            ));
        }
        if self.max_concurrent_handshakes == 0
            || self.max_concurrent_handshakes > self.max_pending_incoming
        {
            return Err(MeshError::TransportInvalid(
                "QUIC concurrent handshake limit must be in 1..=max_pending_incoming".to_owned(),
            ));
        }
        Ok(())
    }
}

/// Parsed revoked-leaf set shared by every handshake until the next feed.
#[derive(Clone, Debug, Default)]
struct RevokedSet {
    fingerprints: HashSet<[u8; 32]>,
    /// Legacy unscoped serials (explicit operator configuration only).
    serials: HashSet<String>,
    /// Serials scoped to the SHA-256 fingerprint of their issuing CA.
    issuer_serials: HashMap<[u8; 32], HashSet<String>>,
}

type SharedRevoked = Arc<std::sync::RwLock<RevokedSet>>;

impl RevokedSet {
    #[cfg(test)]
    fn from_lists(fingerprints: &[String], serials: &[String]) -> Result<Self> {
        Self::from_scoped_lists(fingerprints, serials, &BTreeMap::new())
    }

    fn from_scoped_lists(
        fingerprints: &[String],
        serials: &[String],
        issuer_serials: &BTreeMap<String, Vec<String>>,
    ) -> Result<Self> {
        let fingerprints = fingerprints
            .iter()
            .map(|value| parse_certificate_fingerprint(value))
            .collect::<Result<HashSet<_>>>()?;
        let mut parsed_serials = HashSet::with_capacity(serials.len());
        for serial in serials {
            parsed_serials.insert(parse_serial(serial)?);
        }
        let mut parsed_issuer_serials = HashMap::with_capacity(issuer_serials.len());
        for (issuer, serials) in issuer_serials {
            let issuer = parse_certificate_fingerprint(issuer)?;
            let mut parsed = HashSet::with_capacity(serials.len());
            for serial in serials {
                parsed.insert(parse_serial(serial)?);
            }
            parsed_issuer_serials.insert(issuer, parsed);
        }
        Ok(Self {
            fingerprints,
            serials: parsed_serials,
            issuer_serials: parsed_issuer_serials,
        })
    }

    #[cfg(test)]
    fn contains_certificate(&self, certificate_der: &[u8]) -> bool {
        self.contains_certificate_for_issuer(certificate_der, None)
    }

    fn contains_certificate_for_issuer(
        &self,
        certificate_der: &[u8],
        issuer_fingerprint: Option<&[u8; 32]>,
    ) -> bool {
        let fingerprint = fingerprint_bytes(&CertificateDer::from(certificate_der.to_vec()));
        if self.fingerprints.contains(&fingerprint) {
            return true;
        }
        let Ok((_, certificate)) =
            x509_parser::certificate::X509Certificate::from_der(certificate_der)
        else {
            return false;
        };
        let serial = x509_serial_hex(certificate.raw_serial());
        if self.serials.contains(&serial) {
            return true;
        }
        issuer_fingerprint.is_some_and(|issuer| {
            self.issuer_serials
                .get(issuer)
                .is_some_and(|serials| serials.contains(&serial))
        })
    }
}

fn parse_serial(serial: &str) -> Result<String> {
    let normalised = serial.trim().trim_start_matches("0x").to_ascii_lowercase();
    if normalised.is_empty() || !normalised.chars().all(|ch| ch.is_ascii_hexdigit()) {
        return Err(MeshError::TransportInvalid(format!(
            "invalid revoked certificate serial {serial:?}"
        )));
    }
    let trimmed = normalised.trim_start_matches('0');
    Ok(if trimmed.is_empty() {
        "0".to_owned()
    } else {
        trimmed.to_owned()
    })
}

fn x509_serial_hex(bytes: &[u8]) -> String {
    let hex = bytes
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<String>();
    let trimmed = hex.trim_start_matches('0');
    if trimmed.is_empty() {
        "0".to_owned()
    } else {
        trimmed.to_owned()
    }
}

fn shared_revocations(
    fingerprints: &[String],
    serials: &[String],
    issuer_serials: &BTreeMap<String, Vec<String>>,
) -> Result<SharedRevoked> {
    Ok(Arc::new(std::sync::RwLock::new(
        RevokedSet::from_scoped_lists(fingerprints, serials, issuer_serials)?,
    )))
}

/// Live QUIC connections and the peer leaf certificate each authenticated with.
///
/// Revocation feeds are applied to future handshakes; this registry lets the
/// same update close an already-established link whose peer certificate is now
/// revoked. Dead connections are pruned whenever a new link is tracked.
#[derive(Default)]
struct ActiveLinks {
    connections: HashMap<usize, ActiveConnection>,
}

struct ActiveConnection {
    connection: Connection,
    certificate: Vec<u8>,
    issuer_fingerprint: Option<[u8; 32]>,
}

type SharedActive = Arc<Mutex<ActiveLinks>>;

impl ActiveLinks {
    fn track(
        &mut self,
        connection: &Connection,
        certificate: &[u8],
        issuer_fingerprint: Option<[u8; 32]>,
    ) {
        self.connections
            .retain(|_, entry| entry.connection.close_reason().is_none());
        self.connections.insert(
            connection.stable_id(),
            ActiveConnection {
                connection: connection.clone(),
                certificate: certificate.to_vec(),
                issuer_fingerprint,
            },
        );
    }

    fn close_revoked(&mut self, revoked: &RevokedSet) -> usize {
        let mut closed = 0;
        self.connections.retain(|_, entry| {
            if entry.connection.close_reason().is_some() {
                return false;
            }
            if revoked.contains_certificate_for_issuer(
                &entry.certificate,
                entry.issuer_fingerprint.as_ref(),
            ) {
                entry
                    .connection
                    .close(0u32.into(), b"mesh peer certificate revoked");
                closed += 1;
                return false;
            }
            true
        });
        closed
    }
}

fn track_active_link(
    active: &SharedActive,
    connection: &Connection,
    certificate: &[u8],
    issuer_fingerprint: Option<[u8; 32]>,
) {
    active
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .track(connection, certificate, issuer_fingerprint);
}

fn close_revoked_active_links(active: &SharedActive, revoked: &SharedRevoked) -> usize {
    let revoked = revoked
        .read()
        .unwrap_or_else(|error| error.into_inner())
        .clone();
    active
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .close_revoked(&revoked)
}

/// Everything the node needs to run the QUIC mesh listener and connector.
#[derive(Clone, Debug)]
pub struct MeshQuicConfig {
    /// Persistent node identity. In CA mode this is normally CA-issued.
    pub identity: MeshTlsIdentity,
    /// Listener bind address. Port `0` asks the OS for an ephemeral port.
    pub bind_addr: SocketAddr,
    /// Tunnel parameters shared by the listener and connector.
    pub tunnel: QuicTunnelConfig,
    /// Optional TURN relay. The node advertises a relay candidate only after
    /// the listener allocation succeeds.
    pub relay: Option<MeshRelayConfig>,
    /// DER mesh CA certificate. When absent (and `ca_path` is also empty) the
    /// peer leaf fingerprint remains the trust root.
    pub ca_certificate: Option<Vec<u8>>,
    /// Additional DER CA certificates trusted during a rotation overlap.
    pub additional_ca_certificates: Vec<Vec<u8>>,
    /// Path to a DER mesh CA certificate, used when `ca_certificate` is empty.
    pub ca_path: Option<PathBuf>,
    /// Optional expected SHA-256 of the CA certificate. A mismatch is a typed
    /// configuration error and pins which CA the operator intended.
    pub trusted_ca_fingerprint: Option<String>,
    /// Lowercase hex SHA-256 fingerprints of revoked peer leaf certificates.
    /// Checked during every handshake in both trust modes.
    pub revoked_fingerprints: Vec<String>,
    /// Lowercase hex serials of revoked peer leaf certificates. Legacy,
    /// unscoped operator entries; signed feeds use `revoked_serial_issuers`.
    pub revoked_serials: Vec<String>,
    /// Revoked leaf serials scoped to the issuing CA fingerprint.
    pub revoked_serial_issuers: BTreeMap<String, Vec<String>>,
    /// Deadline after which the previous CA in the rotation chain is no longer
    /// trusted for new handshakes.
    pub previous_ca_not_after: Option<i64>,
    /// Accept pinned self-signed peers even when a CA is configured. Off by
    /// default; this is a migration/compatibility escape hatch only.
    pub allow_self_signed: bool,
    /// Local signing CA, when the node holds the CA key. This is the explicit
    /// runtime injection point for certificate issuance/rotation; controller
    /// and Connect distribution remain follow-ups.
    pub signing_ca: Option<Arc<MeshCa>>,
}

impl MeshQuicConfig {
    /// Build a pinned/self-signed configuration (no CA).
    pub fn new(
        identity: MeshTlsIdentity,
        bind_addr: SocketAddr,
        tunnel: QuicTunnelConfig,
        relay: Option<MeshRelayConfig>,
    ) -> Self {
        Self {
            identity,
            bind_addr,
            tunnel,
            relay,
            ca_certificate: None,
            additional_ca_certificates: Vec::new(),
            ca_path: None,
            trusted_ca_fingerprint: None,
            revoked_fingerprints: Vec::new(),
            revoked_serials: Vec::new(),
            revoked_serial_issuers: BTreeMap::new(),
            previous_ca_not_after: None,
            allow_self_signed: false,
            signing_ca: None,
        }
    }

    fn validate(&self) -> Result<()> {
        self.tunnel.validate()?;
        self.resolved_ca()?;
        Ok(())
    }

    /// Snapshot the serializable CA/trust policy (no signing key).
    pub fn trust_config(&self) -> MeshQuicTrustConfig {
        MeshQuicTrustConfig {
            ca_certificate: self.ca_certificate.clone(),
            additional_ca_certificates: self.additional_ca_certificates.clone(),
            ca_path: self.ca_path.clone(),
            trusted_ca_fingerprint: self.trusted_ca_fingerprint.clone(),
            revoked_fingerprints: self.revoked_fingerprints.clone(),
            revoked_serials: self.revoked_serials.clone(),
            revoked_serial_issuers: self.revoked_serial_issuers.clone(),
            previous_ca_not_after: self.previous_ca_not_after,
            allow_self_signed: self.allow_self_signed,
        }
    }

    /// Apply a controller/Connect-issued CA/trust policy bundle.
    pub fn with_trust_config(mut self, trust: MeshQuicTrustConfig) -> Self {
        self.ca_certificate = trust.ca_certificate;
        self.additional_ca_certificates = trust.additional_ca_certificates;
        self.ca_path = trust.ca_path;
        self.trusted_ca_fingerprint = trust.trusted_ca_fingerprint;
        self.revoked_fingerprints = trust.revoked_fingerprints;
        self.revoked_serials = trust.revoked_serials;
        self.revoked_serial_issuers = trust.revoked_serial_issuers;
        self.previous_ca_not_after = trust.previous_ca_not_after;
        self.allow_self_signed = trust.allow_self_signed;
        self
    }

    /// Trust mode that will be used for handshakes, explicit for status.
    pub fn trust_mode(&self) -> Result<MeshQuicTrustMode> {
        self.revoked_set()?;
        Ok(match self.resolved_ca()? {
            Some(ca) => MeshQuicTrustMode::MeshCa {
                ca_fingerprint: format_certificate_fingerprint(&ca.primary_fingerprint()),
                allow_self_signed: ca.allow_self_signed,
            },
            None => MeshQuicTrustMode::SelfSignedPin,
        })
    }

    /// Parse the revoked leaf fingerprint/serial lists.
    fn revoked_set(&self) -> Result<SharedRevoked> {
        shared_revocations(
            &self.revoked_fingerprints,
            &self.revoked_serials,
            &self.revoked_serial_issuers,
        )
    }

    /// Resolve the configured CA, if any.
    ///
    /// Order: `ca_certificate`, the local signing CA certificate, then
    /// `ca_path`. A DER file on disk is read as-is; PEM is intentionally not
    /// guessed. `trusted_ca_fingerprint` is validated against the resolved
    /// certificate.
    fn resolved_ca(&self) -> Result<Option<CaTrust>> {
        let mut certificates = Vec::new();
        let primary = match (&self.ca_certificate, &self.signing_ca, &self.ca_path) {
            (Some(der), _, _) => Some(der.clone()),
            (None, Some(ca), _) => Some(ca.certificate_der().to_vec()),
            (None, None, Some(path)) => Some(std::fs::read(path).map_err(|error| {
                MeshError::TransportUnavailable(format!(
                    "read mesh CA certificate {}: {error}",
                    path.display()
                ))
            })?),
            (None, None, None) => None,
        };
        if let Some(primary) = primary {
            if primary.is_empty() {
                return Err(MeshError::TransportInvalid(
                    "mesh CA certificate must not be empty".to_owned(),
                ));
            }
            certificates.push(primary);
        }
        certificates.extend(self.additional_ca_certificates.iter().cloned());
        if certificates.is_empty() {
            if self.trusted_ca_fingerprint.is_some() {
                return Err(MeshError::TransportInvalid(
                    "trusted_ca_fingerprint requires ca_certificate, ca_path, or a signing CA"
                        .to_owned(),
                ));
            }
            return Ok(None);
        }
        resolve_ca_trust_with_deadline(
            certificates,
            self.trusted_ca_fingerprint.as_deref(),
            self.allow_self_signed,
            self.previous_ca_not_after,
        )
        .map(Some)
    }

    /// Provision from the node state directory and the process environment.
    ///
    /// The identity is persistent self-signed (pin mode); `OZMA_MESH_QUIC_PORT`
    /// (default 51821) and `OZMA_MESH_BIND` select the listener address.
    /// `OZMA_MESH_RELAY` plus `OZMA_MESH_RELAY_USERNAME`/`PASSWORD` select an
    /// optional TURN relay; a controller can replace the returned `relay` with
    /// scoped credentials. For mesh-CA mode use
    /// [`MeshQuicConfig::provision_with_ca`].
    pub fn provision(node_id: &str, state_directory: &Path) -> Result<Self> {
        Ok(Self::new(
            MeshTlsIdentity::load_or_create(state_directory, node_id)?,
            mesh_quic_bind_addr_from_env()?,
            QuicTunnelConfig::default(),
            MeshRelayConfig::from_env()?,
        ))
    }

    /// Provision a CA-issued node identity and CA trust configuration.
    ///
    /// Passing `None` is exactly [`MeshQuicConfig::provision`]. Passing a CA
    /// makes `identity` CA-issued and persists the issuing CA fingerprint for
    /// later [`MeshManager::rotate_identity`] calls. The CA certificate is also
    /// installed as the peer trust anchor; controller/Connect distribution of
    /// the CA bundle is a follow-up.
    pub fn provision_with_ca(
        node_id: &str,
        state_directory: &Path,
        ca: Option<Arc<MeshCa>>,
    ) -> Result<Self> {
        let Some(ca) = ca else {
            return Self::provision(node_id, state_directory);
        };
        let identity = MeshTlsIdentity::load_or_create_issued(state_directory, node_id, &ca)?;
        let mut config = Self::new(
            identity,
            mesh_quic_bind_addr_from_env()?,
            QuicTunnelConfig::default(),
            MeshRelayConfig::from_env()?,
        );
        config.ca_certificate = Some(ca.certificate_der().to_vec());
        config.trusted_ca_fingerprint = Some(ca.fingerprint());
        config.signing_ca = Some(ca);
        Ok(config)
    }

    /// Build a CA-trust configuration from a controller-issued identity.
    ///
    /// Unlike [`MeshQuicConfig::provision_with_ca`], the node does not hold the
    /// CA signing key: the leaf/key pair and the CA certificate were issued and
    /// persisted by controller enrollment. `ca_certificate_der` is installed as
    /// the peer trust anchor and its SHA-256 is the expected fingerprint.
    ///
    /// Returns `Ok(None)` when no controller-issued identity is persisted.
    pub fn provision_with_issued(node_id: &str, state_directory: &Path) -> Result<Option<Self>> {
        let Some((identity, ca_certificates)) =
            MeshTlsIdentity::load_issued(state_directory, node_id)?
        else {
            return Ok(None);
        };
        let primary = ca_certificates.first().cloned().ok_or_else(|| {
            MeshError::TransportInvalid("persisted mesh CA chain is empty".to_owned())
        })?;
        let previous_ca_not_after = identity.previous_ca_not_after();
        let mut config = Self::new(
            identity,
            mesh_quic_bind_addr_from_env()?,
            QuicTunnelConfig::default(),
            MeshRelayConfig::from_env()?,
        );
        config.trusted_ca_fingerprint = Some(format_certificate_fingerprint(&fingerprint_bytes(
            &CertificateDer::from(primary.clone()),
        )));
        config.ca_certificate = Some(primary);
        config.additional_ca_certificates = ca_certificates.into_iter().skip(1).collect();
        config.previous_ca_not_after = previous_ca_not_after;
        Ok(Some(config))
    }

    /// Build a configuration for an already validated controller-issued
    /// identity and CA certificate.
    pub fn from_issued(
        identity: MeshTlsIdentity,
        ca_certificate_der: Vec<u8>,
        bind_addr: SocketAddr,
        tunnel: QuicTunnelConfig,
        relay: Option<MeshRelayConfig>,
    ) -> Result<Self> {
        Self::from_issued_chain(identity, vec![ca_certificate_der], bind_addr, tunnel, relay)
    }

    /// Build a configuration from a controller-issued identity and a CA chain.
    ///
    /// The first certificate is the current trust anchor (and the expected
    /// fingerprint); later certificates are trusted during a rotation overlap.
    pub fn from_issued_chain(
        identity: MeshTlsIdentity,
        ca_certificates_der: Vec<Vec<u8>>,
        bind_addr: SocketAddr,
        tunnel: QuicTunnelConfig,
        relay: Option<MeshRelayConfig>,
    ) -> Result<Self> {
        let previous_ca_not_after = identity.previous_ca_not_after();
        Self::from_issued_chain_with_deadline(
            identity,
            ca_certificates_der,
            previous_ca_not_after,
            bind_addr,
            tunnel,
            relay,
        )
    }

    /// Build a CA-chain configuration with an explicit rotation-overlap
    /// deadline. The deadline is evaluated at every handshake, so the previous
    /// CA stops being trusted without restarting the listener.
    pub fn from_issued_chain_with_deadline(
        identity: MeshTlsIdentity,
        ca_certificates_der: Vec<Vec<u8>>,
        previous_ca_not_after: Option<i64>,
        bind_addr: SocketAddr,
        tunnel: QuicTunnelConfig,
        relay: Option<MeshRelayConfig>,
    ) -> Result<Self> {
        let primary = ca_certificates_der.first().cloned().ok_or_else(|| {
            MeshError::TransportInvalid("mesh CA chain must not be empty".to_owned())
        })?;
        let ca = CertificateDer::from(primary.clone());
        let mut config = Self::new(identity, bind_addr, tunnel, relay);
        config.trusted_ca_fingerprint =
            Some(format_certificate_fingerprint(&fingerprint_bytes(&ca)));
        config.ca_certificate = Some(primary);
        config.additional_ca_certificates = ca_certificates_der.into_iter().skip(1).collect();
        config.previous_ca_not_after = previous_ca_not_after;
        Ok(config)
    }
}

/// Resolve the mesh QUIC listener address from `OZMA_MESH_QUIC_PORT` and
/// `OZMA_MESH_BIND`.
///
/// `OZMA_MESH_BIND` may be an interface address (`10.200.1.1`) or a complete
/// `IP:PORT`; a complete socket address wins over the port variable so tests
/// and operators can pin an ephemeral/alternate port explicitly.
pub fn mesh_quic_bind_addr_from_env() -> Result<SocketAddr> {
    let port = match std::env::var(MESH_QUIC_PORT_ENV) {
        Ok(value) => value.trim().parse::<u16>().map_err(|_| {
            MeshError::TransportInvalid(format!(
                "{MESH_QUIC_PORT_ENV} must be a UDP port, got {value:?}"
            ))
        })?,
        Err(std::env::VarError::NotPresent) => DEFAULT_MESH_QUIC_PORT,
        Err(std::env::VarError::NotUnicode(_)) => {
            return Err(MeshError::TransportInvalid(format!(
                "{MESH_QUIC_PORT_ENV} is not valid UTF-8"
            )))
        }
    };
    let bind = match std::env::var(MESH_BIND_ENV) {
        Ok(value) => Some(value),
        Err(std::env::VarError::NotPresent) => None,
        Err(std::env::VarError::NotUnicode(_)) => {
            return Err(MeshError::TransportInvalid(format!(
                "{MESH_BIND_ENV} is not valid UTF-8"
            )))
        }
    };
    parse_mesh_quic_bind(bind.as_deref(), port)
}

/// Parse an optional `OZMA_MESH_BIND` value into a listener socket address.
pub fn parse_mesh_quic_bind(bind: Option<&str>, port: u16) -> Result<SocketAddr> {
    let Some(bind) = bind.map(str::trim).filter(|bind| !bind.is_empty()) else {
        return Ok(SocketAddr::new(IpAddr::from([0, 0, 0, 0]), port));
    };
    if let Ok(address) = bind.parse::<SocketAddr>() {
        return Ok(address);
    }
    let address = bind.parse::<IpAddr>().map_err(|_| {
        MeshError::TransportInvalid(format!(
            "{MESH_BIND_ENV} must be an IP address or IP:PORT, got {bind:?}"
        ))
    })?;
    Ok(SocketAddr::new(address, port))
}

/// Server side of the QUIC mesh tunnel.
pub struct QuicTunnelListener {
    endpoint: Endpoint,
    config: QuicTunnelConfig,
    handshake_slots: Arc<Semaphore>,
    identity: Arc<Mutex<MeshTlsIdentity>>,
    trust: Arc<Mutex<MeshTrustSet>>,
    ca: Arc<Mutex<Option<Arc<CaTrust>>>>,
    revoked: SharedRevoked,
    active: SharedActive,
    closed: AtomicBool,
    relay: Option<Arc<TurnRelaySocket>>,
}

impl fmt::Debug for QuicTunnelListener {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("QuicTunnelListener")
            .field("local_addr", &self.local_addr().ok())
            .field("relay_endpoint", &self.relay_endpoint())
            .field("trusted_peers", &self.trusted_peers())
            .field("trust_mode", &self.trust_mode())
            .finish()
    }
}

impl QuicTunnelListener {
    /// Bind a listener with a fixed pinned trusted set. `trusted_peers` must be
    /// non-empty; there is no unauthenticated listener mode.
    pub fn bind(
        bind_addr: SocketAddr,
        identity: MeshTlsIdentity,
        trusted_peers: Vec<TrustedMeshPeer>,
        config: QuicTunnelConfig,
    ) -> Result<Self> {
        Self::bind_with_trust(
            bind_addr,
            identity,
            trusted_peers,
            None,
            Arc::new(std::sync::RwLock::new(RevokedSet::default())),
            config,
        )
    }

    /// Bind a listener from a full mesh QUIC configuration (CA and/or pins).
    pub fn bind_with_config(
        bind_addr: SocketAddr,
        config: &MeshQuicConfig,
        trusted_peers: Vec<TrustedMeshPeer>,
    ) -> Result<Self> {
        let ca = config.resolved_ca()?.map(Arc::new);
        Self::bind_with_trust(
            bind_addr,
            config.identity.clone(),
            trusted_peers,
            ca,
            config.revoked_set()?,
            config.tunnel.clone(),
        )
    }

    fn bind_with_trust(
        bind_addr: SocketAddr,
        identity: MeshTlsIdentity,
        trusted_peers: Vec<TrustedMeshPeer>,
        ca: Option<Arc<CaTrust>>,
        revoked: SharedRevoked,
        config: QuicTunnelConfig,
    ) -> Result<Self> {
        let listener = Self::bind_dynamic_with_trust(bind_addr, identity, ca, revoked, config)?;
        for peer in trusted_peers {
            listener.trust_peer(peer)?;
        }
        if listener.trusted_peers() == 0 {
            return Err(MeshError::TunnelUnauthenticated(
                "QUIC mesh listener requires at least one trusted peer certificate".to_owned(),
            ));
        }
        Ok(listener)
    }

    /// Bind a listener whose trusted peer set starts empty and can be updated
    /// as peers are registered. The TLS client verifier consults the shared
    /// set for every handshake, so a peer added later is accepted without
    /// rebuilding the endpoint.
    pub fn bind_dynamic(
        bind_addr: SocketAddr,
        identity: MeshTlsIdentity,
        config: QuicTunnelConfig,
    ) -> Result<Self> {
        Self::bind_dynamic_with_trust(
            bind_addr,
            identity,
            None,
            Arc::new(std::sync::RwLock::new(RevokedSet::default())),
            config,
        )
    }

    /// Bind a dynamic listener from a full mesh QUIC configuration (CA and/or
    /// pins).
    pub fn bind_dynamic_from_config(
        bind_addr: SocketAddr,
        config: &MeshQuicConfig,
    ) -> Result<Self> {
        config.validate()?;
        Self::bind_dynamic_with_trust(
            bind_addr,
            config.identity.clone(),
            config.resolved_ca()?.map(Arc::new),
            config.revoked_set()?,
            config.tunnel.clone(),
        )
    }

    fn bind_dynamic_with_trust(
        bind_addr: SocketAddr,
        identity: MeshTlsIdentity,
        ca: Option<Arc<CaTrust>>,
        revoked: SharedRevoked,
        config: QuicTunnelConfig,
    ) -> Result<Self> {
        config.validate()?;
        let trust = Arc::new(Mutex::new(MeshTrustSet::default()));
        let server = build_server_config(
            &identity,
            Arc::clone(&trust),
            ca.as_deref(),
            Arc::clone(&revoked),
            &config,
            false,
        )?;
        let endpoint = Endpoint::server(server, bind_addr).map_err(|error| {
            MeshError::TransportUnavailable(format!("bind QUIC mesh listener {bind_addr}: {error}"))
        })?;
        Ok(Self {
            endpoint,
            handshake_slots: Arc::new(Semaphore::new(config.max_concurrent_handshakes)),
            config,
            identity: Arc::new(Mutex::new(identity)),
            trust,
            ca: Arc::new(Mutex::new(ca)),
            revoked,
            active: Arc::new(Mutex::new(ActiveLinks::default())),
            closed: AtomicBool::new(false),
            relay: None,
        })
    }

    /// Bind a listener whose underlay is a TURN allocation.
    ///
    /// The allocation is made immediately. Callers must only advertise
    /// [`QuicTunnelListener::relay_endpoint`] after this returns `Ok`. Before
    /// a peer's QUIC Initial can arrive, authorize its source IP with
    /// [`QuicTunnelListener::authorize_relay_peer`].
    pub async fn bind_relayed_dynamic(
        identity: MeshTlsIdentity,
        config: QuicTunnelConfig,
        relay: &MeshRelayConfig,
    ) -> Result<Self> {
        Self::bind_relayed_dynamic_with_trust(
            identity,
            None,
            Arc::new(std::sync::RwLock::new(RevokedSet::default())),
            config,
            relay,
        )
        .await
    }

    /// Relayed listener from a full mesh QUIC configuration (CA and/or pins).
    pub async fn bind_relayed_dynamic_from_config(
        config: &MeshQuicConfig,
        relay: &MeshRelayConfig,
    ) -> Result<Self> {
        config.validate()?;
        Self::bind_relayed_dynamic_with_trust(
            config.identity.clone(),
            config.resolved_ca()?.map(Arc::new),
            config.revoked_set()?,
            config.tunnel.clone(),
            relay,
        )
        .await
    }

    async fn bind_relayed_dynamic_with_trust(
        identity: MeshTlsIdentity,
        ca: Option<Arc<CaTrust>>,
        revoked: SharedRevoked,
        config: QuicTunnelConfig,
        relay: &MeshRelayConfig,
    ) -> Result<Self> {
        config.validate()?;
        let socket = TurnRelaySocket::allocate(relay, None).await?;
        let trust = Arc::new(Mutex::new(MeshTrustSet::default()));
        let server = build_server_config(
            &identity,
            Arc::clone(&trust),
            ca.as_deref(),
            Arc::clone(&revoked),
            &config,
            true,
        )?;
        let endpoint = Endpoint::new_with_abstract_socket(
            EndpointConfig::default(),
            Some(server),
            socket.clone() as Arc<dyn AsyncUdpSocket>,
            Arc::new(TokioRuntime),
        )
        .map_err(|error| {
            MeshError::TransportUnavailable(format!(
                "bind QUIC mesh listener over TURN relay: {error}"
            ))
        })?;
        debug!(
            relay_endpoint = %socket.relay_addr(),
            "bound QUIC mesh listener over a TURN allocation"
        );
        Ok(Self {
            endpoint,
            handshake_slots: Arc::new(Semaphore::new(config.max_concurrent_handshakes)),
            config,
            identity: Arc::new(Mutex::new(identity)),
            trust,
            ca: Arc::new(Mutex::new(ca)),
            revoked,
            active: Arc::new(Mutex::new(ActiveLinks::default())),
            closed: AtomicBool::new(false),
            relay: Some(socket),
        })
    }

    /// Relayed listener address, present only when the allocation succeeded.
    pub fn relay_endpoint(&self) -> Option<SocketAddr> {
        self.relay.as_ref().map(|socket| socket.relay_addr())
    }

    /// Allow relayed datagrams from `peer` (TURN permissions are per-IP).
    pub async fn authorize_relay_peer(&self, peer: SocketAddr) -> Result<()> {
        let Some(socket) = &self.relay else {
            return Err(MeshError::TransportUnavailable(
                "QUIC mesh listener is not relayed".to_owned(),
            ));
        };
        socket.authorize_peer(peer).await.map_err(MeshError::from)
    }

    /// Trust one peer certificate. In pin mode re-registering the same
    /// node/fingerprint is idempotent and a second certificate for the same
    /// node is a typed error. In CA mode the node id is the trust key, so a
    /// rotated leaf under the same CA replaces the previous pin.
    pub fn trust_peer(&self, peer: TrustedMeshPeer) -> Result<()> {
        let ca_mode = self.ca_snapshot().is_some();
        self.trust
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .insert(peer, ca_mode)
    }

    /// Stop trusting a peer certificate (for example when the peer is
    /// removed). Returns the removed identity, if any.
    pub fn untrust_peer(&self, node_id: &str) -> Option<MeshNode> {
        self.trust
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .remove(node_id)
    }

    /// Number of currently trusted peer identities.
    pub fn trusted_peers(&self) -> usize {
        self.trust
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .len()
    }

    /// Current local identity used for new handshakes.
    pub fn identity(&self) -> MeshTlsIdentity {
        self.identity
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone()
    }

    /// Replace the certificate used for new handshakes.
    ///
    /// Existing connections keep their original TLS session; only new
    /// handshakes use the rotated identity. The trust table is unchanged.
    pub fn reload_identity(&self, identity: MeshTlsIdentity) -> Result<()> {
        let ca = self.ca_snapshot();
        self.reload_identity_with_trust(identity, ca)
    }

    /// Replace the certificate and the CA trust anchor for new handshakes.
    ///
    /// Used when the controller rotates the mesh CA: existing links keep their
    /// TLS session, while the next inbound handshake verifies against the new
    /// CA. The old CA is discarded, so a peer still presenting an old-CA leaf is
    /// rejected; re-enrollment normally precedes this call.
    pub fn reload_identity_with_ca(
        &self,
        identity: MeshTlsIdentity,
        ca_certificate_der: Vec<u8>,
        trusted_ca_fingerprint: Option<&str>,
    ) -> Result<()> {
        self.reload_identity_with_ca_chain(
            identity,
            vec![ca_certificate_der],
            trusted_ca_fingerprint,
        )
    }

    /// Replace the certificate and a full CA chain for new handshakes.
    ///
    /// During a controller CA rotation overlap the chain carries the current
    /// CA first and the previous CA second. Existing links keep their session;
    /// the next inbound handshake accepts leaves from either CA.
    pub fn reload_identity_with_ca_chain(
        &self,
        identity: MeshTlsIdentity,
        ca_certificates_der: Vec<Vec<u8>>,
        trusted_ca_fingerprint: Option<&str>,
    ) -> Result<()> {
        self.reload_identity_with_ca_chain_and_deadline(
            identity,
            ca_certificates_der,
            trusted_ca_fingerprint,
            None,
        )
    }

    /// Replace the certificate, CA chain and overlap deadline for new
    /// handshakes. The deadline is enforced by the TLS verifier at handshake
    /// time.
    pub fn reload_identity_with_ca_chain_and_deadline(
        &self,
        identity: MeshTlsIdentity,
        ca_certificates_der: Vec<Vec<u8>>,
        trusted_ca_fingerprint: Option<&str>,
        previous_ca_not_after: Option<i64>,
    ) -> Result<()> {
        let ca = Arc::new(resolve_ca_trust_with_deadline(
            ca_certificates_der,
            trusted_ca_fingerprint,
            self.ca_snapshot()
                .map(|ca| ca.allow_self_signed)
                .unwrap_or(false),
            previous_ca_not_after,
        )?);
        self.reload_identity_with_trust(identity, Some(ca))
    }

    /// Replace the revoked leaf set for every subsequent handshake and close
    /// any active link whose peer certificate is now revoked.
    ///
    /// A parse error leaves the previous set in place.
    pub fn set_revocations(&self, fingerprints: &[String], serials: &[String]) -> Result<()> {
        self.set_scoped_revocations(fingerprints, serials, &BTreeMap::new())
    }

    /// Replace the revoked sets, including serials scoped to an issuer CA
    /// fingerprint, and close revoked active links.
    pub fn set_scoped_revocations(
        &self,
        fingerprints: &[String],
        serials: &[String],
        issuer_serials: &BTreeMap<String, Vec<String>>,
    ) -> Result<()> {
        let parsed = RevokedSet::from_scoped_lists(fingerprints, serials, issuer_serials)?;
        *self
            .revoked
            .write()
            .unwrap_or_else(|error| error.into_inner()) = parsed;
        let closed = close_revoked_active_links(&self.active, &self.revoked);
        if closed > 0 {
            warn!(
                closed,
                "closed QUIC mesh links whose peer certificate was revoked"
            );
        }
        Ok(())
    }

    fn reload_identity_with_trust(
        &self,
        identity: MeshTlsIdentity,
        ca: Option<Arc<CaTrust>>,
    ) -> Result<()> {
        let server = build_server_config(
            &identity,
            Arc::clone(&self.trust),
            ca.as_deref(),
            Arc::clone(&self.revoked),
            &self.config,
            self.relay.is_some(),
        )?;
        self.endpoint.set_server_config(Some(server));
        *self
            .identity
            .lock()
            .unwrap_or_else(|error| error.into_inner()) = identity;
        *self.ca.lock().unwrap_or_else(|error| error.into_inner()) = ca;
        Ok(())
    }

    fn ca_snapshot(&self) -> Option<Arc<CaTrust>> {
        self.ca
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone()
    }

    /// Trust mode in effect for this listener.
    pub fn trust_mode(&self) -> MeshQuicTrustMode {
        match self.ca_snapshot() {
            Some(ca) => MeshQuicTrustMode::MeshCa {
                ca_fingerprint: format_certificate_fingerprint(&ca.primary_fingerprint()),
                allow_self_signed: ca.allow_self_signed,
            },
            None => MeshQuicTrustMode::SelfSignedPin,
        }
    }

    /// Bound UDP address (useful when binding port 0).
    pub fn local_addr(&self) -> Result<SocketAddr> {
        self.endpoint.local_addr().map_err(MeshError::Io)
    }

    /// Close the endpoint, ending any outstanding [`QuicTunnelListener::accept`]
    /// call with a typed transport-unavailable error.
    pub fn close(&self) {
        self.closed.store(true, Ordering::SeqCst);
        self.handshake_slots.close();
        self.endpoint.close(0u32.into(), b"mesh listener closed");
    }

    /// Whether [`QuicTunnelListener::close`] was called.
    pub fn is_closed(&self) -> bool {
        self.closed.load(Ordering::SeqCst)
    }

    /// Accept one authenticated peer and return an established link.
    pub async fn accept(&self) -> Result<QuicMeshLink> {
        if self.is_closed() {
            return Err(MeshError::TransportUnavailable(
                "QUIC mesh listener is closed".to_owned(),
            ));
        }
        let _handshake_slot = Arc::clone(&self.handshake_slots)
            .try_acquire_owned()
            .map_err(|error| match error {
                tokio::sync::TryAcquireError::NoPermits => MeshError::TransportUnavailable(
                    "QUIC mesh listener handshake limit reached".to_owned(),
                ),
                tokio::sync::TryAcquireError::Closed => {
                    MeshError::TransportUnavailable("QUIC mesh listener is closed".to_owned())
                }
            })?;
        let endpoint = self.endpoint.clone();
        let handshake_timeout = self.config.handshake_timeout;
        let connection = tokio::time::timeout(handshake_timeout, async {
            let incoming = endpoint.accept().await.ok_or_else(|| {
                MeshError::TransportUnavailable("QUIC mesh listener is closed".to_owned())
            })?;
            incoming
                .await
                .map_err(|error| handshake_rejected("QUIC mesh handshake rejected by TLS", error))
        })
        .await
        .map_err(|_| {
            MeshError::TransportUnavailable(format!(
                "timed out accepting a QUIC mesh handshake after {} ms",
                handshake_timeout.as_millis()
            ))
        })??;

        let certificates = connection
            .peer_identity()
            .and_then(|identity| identity.downcast::<Vec<CertificateDer<'static>>>().ok())
            .ok_or_else(|| {
                MeshError::TunnelUnauthenticated(
                    "QUIC mesh peer did not present a certificate".to_owned(),
                )
            })?;
        let certificate = certificates.first().ok_or_else(|| {
            MeshError::TunnelUnauthenticated(
                "QUIC mesh peer presented an empty certificate chain".to_owned(),
            )
        })?;
        let fingerprint = fingerprint_bytes(certificate);
        let ca = self.ca_snapshot();
        let issuer_fingerprint = ca
            .as_ref()
            .and_then(|ca| ca.issuer_fingerprint(certificate.as_ref()));
        if self
            .revoked
            .read()
            .unwrap_or_else(|error| error.into_inner())
            .contains_certificate_for_issuer(certificate.as_ref(), issuer_fingerprint.as_ref())
        {
            return Err(MeshError::TunnelCertificateRevoked(
                "QUIC mesh peer certificate is revoked".to_owned(),
            ));
        }
        track_active_link(
            &self.active,
            &connection,
            certificate.as_ref(),
            issuer_fingerprint,
        );
        let trust = self.trust.lock().unwrap_or_else(|error| error.into_inner());
        let peer = match &ca {
            Some(ca) => trust
                .members
                .values()
                .find(|node| certificate_matches_node(certificate, &node.id))
                .cloned()
                .or_else(|| {
                    ca.allow_self_signed
                        .then(|| trust.pinned.get(&fingerprint).cloned())
                        .flatten()
                }),
            None => trust.pinned.get(&fingerprint).cloned(),
        }
        .ok_or_else(|| {
            MeshError::TunnelUnauthenticated(
                "QUIC mesh peer certificate is not issued for a trusted node id".to_owned(),
            )
        })?;
        drop(trust);

        let mtu = effective_mtu(&connection, self.config.mtu)?;
        debug!(
            peer_id = %peer.id,
            remote = %connection.remote_address(),
            mtu,
            "accepted QUIC mesh tunnel"
        );
        Ok(QuicMeshLink::new(
            connection,
            peer,
            fingerprint,
            mtu,
            Some(self.endpoint.clone()),
        ))
    }
}

/// Client side of the QUIC mesh tunnel.
pub struct QuicTunnelConnector {
    identity: Arc<Mutex<MeshTlsIdentity>>,
    config: QuicTunnelConfig,
    ca: Arc<Mutex<Option<Arc<CaTrust>>>>,
    revoked: SharedRevoked,
    active: SharedActive,
}

impl fmt::Debug for QuicTunnelConnector {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("QuicTunnelConnector")
            .field("identity", &self.identity())
            .field("config", &self.config)
            .field("trust_mode", &self.trust_mode())
            .finish()
    }
}

impl QuicTunnelConnector {
    /// Create a connector with the local mesh identity in pin mode.
    pub fn new(identity: MeshTlsIdentity, config: QuicTunnelConfig) -> Result<Self> {
        config.validate()?;
        Ok(Self {
            identity: Arc::new(Mutex::new(identity)),
            config,
            ca: Arc::new(Mutex::new(None)),
            revoked: Arc::new(std::sync::RwLock::new(RevokedSet::default())),
            active: Arc::new(Mutex::new(ActiveLinks::default())),
        })
    }

    /// Create a connector from a full mesh QUIC configuration (CA and/or pin).
    pub fn from_config(config: &MeshQuicConfig) -> Result<Self> {
        config.validate()?;
        Ok(Self {
            identity: Arc::new(Mutex::new(config.identity.clone())),
            config: config.tunnel.clone(),
            ca: Arc::new(Mutex::new(config.resolved_ca()?.map(Arc::new))),
            revoked: config.revoked_set()?,
            active: Arc::new(Mutex::new(ActiveLinks::default())),
        })
    }

    /// Current local identity used for new handshakes.
    pub fn identity(&self) -> MeshTlsIdentity {
        self.identity
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone()
    }

    /// Replace the certificate used for new handshakes. Existing links keep
    /// their session; the next connect uses the rotated identity.
    pub fn set_identity(&self, identity: MeshTlsIdentity) {
        *self
            .identity
            .lock()
            .unwrap_or_else(|error| error.into_inner()) = identity;
    }

    /// Replace the certificate and CA trust anchor for the next dial.
    pub fn reload_identity_with_ca(
        &self,
        identity: MeshTlsIdentity,
        ca_certificate_der: Vec<u8>,
        trusted_ca_fingerprint: Option<&str>,
    ) -> Result<()> {
        self.reload_identity_with_ca_chain(
            identity,
            vec![ca_certificate_der],
            trusted_ca_fingerprint,
        )
    }

    /// Replace the certificate and a full CA chain for the next dial.
    pub fn reload_identity_with_ca_chain(
        &self,
        identity: MeshTlsIdentity,
        ca_certificates_der: Vec<Vec<u8>>,
        trusted_ca_fingerprint: Option<&str>,
    ) -> Result<()> {
        self.reload_identity_with_ca_chain_and_deadline(
            identity,
            ca_certificates_der,
            trusted_ca_fingerprint,
            None,
        )
    }

    /// Replace the certificate, CA chain and overlap deadline for the next
    /// dial.
    pub fn reload_identity_with_ca_chain_and_deadline(
        &self,
        identity: MeshTlsIdentity,
        ca_certificates_der: Vec<Vec<u8>>,
        trusted_ca_fingerprint: Option<&str>,
        previous_ca_not_after: Option<i64>,
    ) -> Result<()> {
        let ca = resolve_ca_trust_with_deadline(
            ca_certificates_der,
            trusted_ca_fingerprint,
            self.ca_snapshot()
                .map(|ca| ca.allow_self_signed)
                .unwrap_or(false),
            previous_ca_not_after,
        )?;
        self.set_identity(identity);
        *self.ca.lock().unwrap_or_else(|error| error.into_inner()) = Some(Arc::new(ca));
        Ok(())
    }

    /// Replace the revoked leaf set for every subsequent dial and close any
    /// active link whose peer certificate is now revoked.
    pub fn set_revocations(&self, fingerprints: &[String], serials: &[String]) -> Result<()> {
        self.set_scoped_revocations(fingerprints, serials, &BTreeMap::new())
    }

    /// Replace the revoked sets, including issuer-scoped serials, and close
    /// revoked active links.
    pub fn set_scoped_revocations(
        &self,
        fingerprints: &[String],
        serials: &[String],
        issuer_serials: &BTreeMap<String, Vec<String>>,
    ) -> Result<()> {
        let parsed = RevokedSet::from_scoped_lists(fingerprints, serials, issuer_serials)?;
        *self
            .revoked
            .write()
            .unwrap_or_else(|error| error.into_inner()) = parsed;
        let closed = close_revoked_active_links(&self.active, &self.revoked);
        if closed > 0 {
            warn!(
                closed,
                "closed QUIC mesh links whose peer certificate was revoked"
            );
        }
        Ok(())
    }

    fn ca_snapshot(&self) -> Option<Arc<CaTrust>> {
        self.ca
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone()
    }

    /// Trust mode in effect for outbound handshakes.
    pub fn trust_mode(&self) -> MeshQuicTrustMode {
        match self.ca_snapshot() {
            Some(ca) => MeshQuicTrustMode::MeshCa {
                ca_fingerprint: format_certificate_fingerprint(&ca.primary_fingerprint()),
                allow_self_signed: ca.allow_self_signed,
            },
            None => MeshQuicTrustMode::SelfSignedPin,
        }
    }

    /// Connect to one peer described by a pinned QUIC tunnel descriptor.
    pub async fn connect(
        &self,
        peer: MeshNode,
        descriptor: &TunnelDescriptor,
    ) -> Result<QuicMeshLink> {
        descriptor.validate()?;
        if descriptor.transport != MeshTransport::Quic {
            return Err(MeshError::TransportUnsupported(format!(
                "descriptor transport is {}, not quic",
                descriptor.transport
            )));
        }
        let remote: SocketAddr = descriptor.endpoint.parse().map_err(|error| {
            MeshError::TransportInvalid(format!(
                "QUIC tunnel endpoint {:?} must be IP:PORT: {error}",
                descriptor.endpoint
            ))
        })?;
        let fingerprint = parse_certificate_fingerprint(
            descriptor
                .certificate_fingerprint
                .as_deref()
                .ok_or_else(|| {
                    MeshError::TunnelUnauthenticated(
                        "QUIC tunnel descriptor has no certificate fingerprint".to_owned(),
                    )
                })?,
        )?;
        let alpn = descriptor
            .alpn
            .clone()
            .unwrap_or_else(|| self.config.alpn.clone());
        if alpn.is_empty() || alpn.len() > 255 {
            return Err(MeshError::TransportInvalid(
                "QUIC tunnel ALPN must be 1-255 bytes".to_owned(),
            ));
        }

        let identity = self.identity();
        let ca = self.ca_snapshot();
        let client_config = build_client_config(
            &identity,
            Some(fingerprint),
            &peer.id,
            ca.as_deref(),
            Arc::clone(&self.revoked),
            &alpn,
            &self.config,
            false,
        )?;
        let bind_addr = if remote.is_ipv6() {
            SocketAddr::from(([0u16; 8], 0))
        } else {
            SocketAddr::from(([0u8; 4], 0))
        };
        let mut endpoint = Endpoint::client(bind_addr).map_err(|error| {
            MeshError::TransportUnavailable(format!(
                "create QUIC mesh client endpoint on {bind_addr}: {error}"
            ))
        })?;
        endpoint.set_default_client_config(client_config);

        let connecting = endpoint
            .connect(remote, &self.config.server_name)
            .map_err(|error| {
                MeshError::TransportUnavailable(format!(
                    "start QUIC mesh connect to {remote}: {error}"
                ))
            })?;
        let connection = tokio::time::timeout(self.config.handshake_timeout, connecting)
            .await
            .map_err(|_| {
                MeshError::TransportUnavailable(format!(
                    "timed out QUIC mesh handshake with {remote} after {} ms",
                    self.config.handshake_timeout.as_millis()
                ))
            })?
            .map_err(|error| {
                handshake_rejected(
                    &format!("QUIC mesh handshake with {remote} rejected"),
                    error,
                )
            })?;

        let requested_mtu = descriptor.effective_mtu().min(self.config.mtu);
        let mtu = effective_mtu(&connection, requested_mtu)?;
        debug!(
            peer_id = %peer.id,
            %remote,
            mtu,
            "connected QUIC mesh tunnel"
        );
        let peer_fingerprint = connection_peer_fingerprint(&connection)?;
        let peer_certificate = peer_certificate(&connection)?;
        let issuer_fingerprint = ca
            .as_ref()
            .and_then(|ca| ca.issuer_fingerprint(&peer_certificate));
        track_active_link(
            &self.active,
            &connection,
            &peer_certificate,
            issuer_fingerprint,
        );
        Ok(QuicMeshLink::new(
            connection,
            peer,
            peer_fingerprint,
            mtu,
            Some(endpoint),
        ))
    }

    /// Connect through a TURN allocation to `descriptor.endpoint`.
    ///
    /// The allocation's relayed address is the QUIC local address, the peer is
    /// channel-bound, and the peer certificate pin is enforced exactly as on a
    /// direct path. There is no WireGuard fallback.
    pub async fn connect_via_relay(
        &self,
        peer: MeshNode,
        descriptor: &TunnelDescriptor,
        relay: &MeshRelayConfig,
    ) -> Result<QuicMeshLink> {
        descriptor.validate()?;
        if descriptor.transport != MeshTransport::Quic {
            return Err(MeshError::TransportUnsupported(format!(
                "descriptor transport is {}, not quic",
                descriptor.transport
            )));
        }
        let remote: SocketAddr = descriptor.endpoint.parse().map_err(|error| {
            MeshError::TransportInvalid(format!(
                "QUIC tunnel endpoint {:?} must be IP:PORT: {error}",
                descriptor.endpoint
            ))
        })?;
        let fingerprint = parse_certificate_fingerprint(
            descriptor
                .certificate_fingerprint
                .as_deref()
                .ok_or_else(|| {
                    MeshError::TunnelUnauthenticated(
                        "QUIC tunnel descriptor has no certificate fingerprint".to_owned(),
                    )
                })?,
        )?;
        let alpn = descriptor
            .alpn
            .clone()
            .unwrap_or_else(|| self.config.alpn.clone());
        if alpn.is_empty() || alpn.len() > 255 {
            return Err(MeshError::TransportInvalid(
                "QUIC tunnel ALPN must be 1-255 bytes".to_owned(),
            ));
        }

        let identity = self.identity();
        let ca = self.ca_snapshot();
        let client_config = build_client_config(
            &identity,
            Some(fingerprint),
            &peer.id,
            ca.as_deref(),
            Arc::clone(&self.revoked),
            &alpn,
            &self.config,
            true,
        )?;
        let socket = TurnRelaySocket::allocate(relay, Some(remote)).await?;
        let relay_addr = socket.relay_addr();
        let mut endpoint = Endpoint::new_with_abstract_socket(
            EndpointConfig::default(),
            None,
            socket as Arc<dyn AsyncUdpSocket>,
            Arc::new(TokioRuntime),
        )
        .map_err(|error| {
            MeshError::TransportUnavailable(format!(
                "create QUIC mesh client endpoint over TURN relay: {error}"
            ))
        })?;
        endpoint.set_default_client_config(client_config);

        let connecting = endpoint
            .connect(remote, &self.config.server_name)
            .map_err(|error| {
                MeshError::TransportUnavailable(format!(
                    "start relayed QUIC mesh connect to {remote}: {error}"
                ))
            })?;
        let connection = tokio::time::timeout(self.config.handshake_timeout, connecting)
            .await
            .map_err(|_| {
                MeshError::TransportUnavailable(format!(
                    "timed out relayed QUIC mesh handshake with {remote} after {} ms",
                    self.config.handshake_timeout.as_millis()
                ))
            })?
            .map_err(|error| {
                handshake_rejected(
                    &format!("relayed QUIC mesh handshake with {remote} rejected"),
                    error,
                )
            })?;

        let requested_mtu = descriptor
            .effective_mtu()
            .min(self.config.mtu)
            .min(TURN_RELAY_QUIC_MTU);
        let mtu = effective_mtu(&connection, requested_mtu)?;
        debug!(
            peer_id = %peer.id,
            %remote,
            %relay_addr,
            mtu,
            "connected relayed QUIC mesh tunnel"
        );
        let peer_fingerprint = connection_peer_fingerprint(&connection)?;
        let peer_certificate = peer_certificate(&connection)?;
        let issuer_fingerprint = ca
            .as_ref()
            .and_then(|ca| ca.issuer_fingerprint(&peer_certificate));
        track_active_link(
            &self.active,
            &connection,
            &peer_certificate,
            issuer_fingerprint,
        );
        Ok(QuicMeshLink::new(
            connection,
            peer,
            peer_fingerprint,
            mtu,
            Some(endpoint),
        ))
    }
}

/// An established QUIC mesh link.
pub struct QuicMeshLink {
    connection: Connection,
    peer: MeshNode,
    peer_certificate_fingerprint: [u8; 32],
    mtu: u16,
    tx_bytes: AtomicU64,
    rx_bytes: AtomicU64,
    tx_packets: AtomicU64,
    rx_packets: AtomicU64,
    closed: AtomicBool,
    /// Keeps the client/listener endpoint driver alive for the connection.
    _endpoint: Option<Endpoint>,
}

impl fmt::Debug for QuicMeshLink {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("QuicMeshLink")
            .field("peer_id", &self.peer.id)
            .field("remote", &self.connection.remote_address())
            .field("mtu", &self.mtu)
            .field("closed", &self.closed.load(Ordering::Relaxed))
            .finish()
    }
}

impl QuicMeshLink {
    fn new(
        connection: Connection,
        peer: MeshNode,
        peer_certificate_fingerprint: [u8; 32],
        mtu: u16,
        endpoint: Option<Endpoint>,
    ) -> Self {
        Self {
            connection,
            peer,
            peer_certificate_fingerprint,
            mtu,
            tx_bytes: AtomicU64::new(0),
            rx_bytes: AtomicU64::new(0),
            tx_packets: AtomicU64::new(0),
            rx_packets: AtomicU64::new(0),
            closed: AtomicBool::new(false),
            _endpoint: endpoint,
        }
    }

    /// Effective inner MTU negotiated for this connection.
    pub fn negotiated_mtu(&self) -> usize {
        usize::from(self.mtu)
    }

    /// SHA-256 fingerprint of the authenticated remote TLS leaf certificate.
    ///
    /// This is the exact peer certificate verified during the QUIC handshake;
    /// it contains no certificate bytes or private key material. Callers can
    /// bind this value to an external authorization record without treating
    /// the local certificate or server pin as peer authorization.
    pub fn peer_certificate_fingerprint(&self) -> [u8; 32] {
        self.peer_certificate_fingerprint
    }

    fn usable(&self) -> bool {
        !self.closed.load(Ordering::Relaxed) && self.connection.close_reason().is_none()
    }

    fn encode(packet: &[u8]) -> Vec<u8> {
        let mut frame = Vec::with_capacity(QUIC_TUNNEL_HEADER_LEN + packet.len());
        frame.push(QUIC_TUNNEL_VERSION);
        frame.extend_from_slice(packet);
        frame
    }

    fn decode(frame: &[u8], limit: usize) -> Result<Vec<u8>> {
        if frame.len() < QUIC_TUNNEL_HEADER_LEN + 1 {
            return Err(MeshError::TunnelError(
                "QUIC mesh datagram is too short for the tunnel header".to_owned(),
            ));
        }
        let version = frame[0];
        if version != QUIC_TUNNEL_VERSION {
            return Err(MeshError::TunnelError(format!(
                "unsupported QUIC mesh tunnel datagram version {version}"
            )));
        }
        let packet = &frame[QUIC_TUNNEL_HEADER_LEN..];
        if packet.len() > limit {
            return Err(MeshError::TunnelPacketTooLarge {
                size: packet.len(),
                limit,
            });
        }
        validate_inner_ip_packet(packet)?;
        Ok(packet.to_vec())
    }
}

/// Validate the IP envelope before a packet is sent into or accepted from the
/// QUIC tunnel. DATAGRAM framing preserves one complete IP packet and cannot
/// repair a truncated packet or an inconsistent length field.
fn validate_inner_ip_packet(packet: &[u8]) -> Result<()> {
    let version = packet.first().map(|byte| byte >> 4).unwrap_or(0);
    match version {
        4 => {
            if packet.len() < 20 {
                return Err(MeshError::TunnelError(
                    "QUIC mesh IPv4 packet is shorter than its base header".to_owned(),
                ));
            }
            let header_len = usize::from(packet[0] & 0x0f) * 4;
            if !(20..=60).contains(&header_len) || header_len > packet.len() {
                return Err(MeshError::TunnelError(
                    "QUIC mesh IPv4 header length is invalid".to_owned(),
                ));
            }
            let declared_len = usize::from(u16::from_be_bytes([packet[2], packet[3]]));
            if declared_len < header_len || declared_len != packet.len() {
                return Err(MeshError::TunnelError(
                    "QUIC mesh IPv4 total length does not match the datagram".to_owned(),
                ));
            }
        }
        6 => {
            if packet.len() < 40 {
                return Err(MeshError::TunnelError(
                    "QUIC mesh IPv6 packet is shorter than its base header".to_owned(),
                ));
            }
            let payload_len = usize::from(u16::from_be_bytes([packet[4], packet[5]]));
            // Jumbo payload options exceed the tunnel's 1280-byte maximum and
            // are not part of this datagram profile.
            if (payload_len == 0 && packet.len() != 40) || 40 + payload_len != packet.len() {
                return Err(MeshError::TunnelError(
                    "QUIC mesh IPv6 payload length does not match the datagram".to_owned(),
                ));
            }
        }
        _ => {
            return Err(MeshError::TunnelError(format!(
                "QUIC mesh datagram carries IP version {version}, expected 4 or 6"
            )));
        }
    }
    Ok(())
}

#[async_trait]
impl MeshLink for QuicMeshLink {
    fn transport(&self) -> MeshTransport {
        MeshTransport::Quic
    }

    fn peer(&self) -> &MeshNode {
        &self.peer
    }

    fn mtu(&self) -> usize {
        usize::from(self.mtu)
    }

    fn is_established(&self) -> bool {
        self.usable()
    }

    async fn establish(&self) -> Result<()> {
        if !self.usable() {
            return Err(MeshError::TransportUnavailable(
                "QUIC mesh link is closed".to_owned(),
            ));
        }
        Ok(())
    }

    async fn close(&self) -> Result<()> {
        if self.closed.swap(true, Ordering::Relaxed) {
            return Ok(());
        }
        self.connection.close(0u32.into(), b"mesh tunnel closed");
        Ok(())
    }

    async fn send_packet(&self, packet: &[u8]) -> Result<usize> {
        if !self.usable() {
            return Err(MeshError::TransportUnavailable(
                "QUIC mesh link is closed".to_owned(),
            ));
        }
        if packet.len() > self.mtu() {
            return Err(MeshError::TunnelPacketTooLarge {
                size: packet.len(),
                limit: self.mtu(),
            });
        }
        validate_inner_ip_packet(packet)?;

        let max_datagram = self.connection.max_datagram_size().ok_or_else(|| {
            MeshError::TransportUnavailable(
                "QUIC mesh peer does not accept DATAGRAM frames".to_owned(),
            )
        })?;
        let needed = QUIC_TUNNEL_HEADER_LEN + packet.len();
        if needed > max_datagram {
            return Err(MeshError::TunnelPacketTooLarge {
                size: packet.len(),
                limit: max_datagram.saturating_sub(QUIC_TUNNEL_HEADER_LEN),
            });
        }

        self.connection
            .send_datagram(bytes::Bytes::from(Self::encode(packet)))
            .map_err(|error| match error {
                quinn::SendDatagramError::TooLarge => MeshError::TunnelPacketTooLarge {
                    size: packet.len(),
                    limit: max_datagram.saturating_sub(QUIC_TUNNEL_HEADER_LEN),
                },
                quinn::SendDatagramError::UnsupportedByPeer
                | quinn::SendDatagramError::Disabled => MeshError::TransportUnavailable(
                    "QUIC mesh datagrams are not enabled".to_owned(),
                ),
                quinn::SendDatagramError::ConnectionLost(error) => {
                    MeshError::TunnelError(format!("QUIC mesh send failed: {error}"))
                }
            })?;
        self.tx_bytes
            .fetch_add(packet.len() as u64, Ordering::Relaxed);
        self.tx_packets.fetch_add(1, Ordering::Relaxed);
        Ok(packet.len())
    }

    async fn recv_packet(&self) -> Result<Vec<u8>> {
        if !self.usable() {
            return Err(MeshError::TransportUnavailable(
                "QUIC mesh link is closed".to_owned(),
            ));
        }
        let frame = self.connection.read_datagram().await.map_err(|error| {
            MeshError::TunnelError(format!("QUIC mesh receive failed: {error}"))
        })?;
        let packet = Self::decode(&frame, self.mtu())?;
        self.rx_bytes
            .fetch_add(packet.len() as u64, Ordering::Relaxed);
        self.rx_packets.fetch_add(1, Ordering::Relaxed);
        Ok(packet)
    }

    fn stats(&self) -> MeshLinkStats {
        let stats = self.connection.stats();
        let path = stats.path;
        let loss = if path.sent_packets > 0 {
            (path.lost_packets as f32 / path.sent_packets as f32).clamp(0.0, 1.0)
        } else {
            0.0
        };
        MeshLinkStats {
            transport: MeshTransport::Quic,
            established: self.usable(),
            mtu: self.mtu,
            tx_bytes: self.tx_bytes.load(Ordering::Relaxed),
            rx_bytes: self.rx_bytes.load(Ordering::Relaxed),
            tx_packets: self.tx_packets.load(Ordering::Relaxed),
            rx_packets: self.rx_packets.load(Ordering::Relaxed),
            rtt_ms: u32::try_from(path.rtt.as_millis()).ok(),
            loss,
        }
    }
}

fn fingerprint_bytes(certificate: &CertificateDer<'_>) -> [u8; 32] {
    let digest = Sha256::digest(certificate.as_ref());
    let mut bytes = [0u8; 32];
    bytes.copy_from_slice(&digest);
    bytes
}

fn connection_peer_fingerprint(connection: &Connection) -> Result<[u8; 32]> {
    Ok(fingerprint_bytes(&CertificateDer::from(peer_certificate(
        connection,
    )?)))
}

fn peer_certificate(connection: &Connection) -> Result<Vec<u8>> {
    let certificates = connection
        .peer_identity()
        .and_then(|identity| identity.downcast::<Vec<CertificateDer<'static>>>().ok())
        .ok_or_else(|| {
            MeshError::TunnelUnauthenticated(
                "QUIC mesh peer did not present a certificate".to_owned(),
            )
        })?;
    let certificate = certificates.first().ok_or_else(|| {
        MeshError::TunnelUnauthenticated(
            "QUIC mesh peer presented an empty certificate chain".to_owned(),
        )
    })?;
    Ok(certificate.as_ref().to_vec())
}

/// TLS alert carried by a QUIC crypto transport error, if any.
fn tls_alert_code(error: &quinn::ConnectionError) -> Option<u8> {
    let code = match error {
        quinn::ConnectionError::TransportError(error) => error.code,
        quinn::ConnectionError::ConnectionClosed(close) => close.error_code,
        _ => return None,
    };
    let raw: u64 = code.into();
    (raw >> 8 == 1).then_some((raw & 0xff) as u8)
}

/// Map a TLS handshake rejection to a typed mesh error.
fn handshake_rejected(context: &str, error: quinn::ConnectionError) -> MeshError {
    match tls_alert_code(&error) {
        Some(44) => MeshError::TunnelCertificateRevoked(format!("{context}: certificate revoked")),
        Some(45) => MeshError::TunnelCertificateExpired(format!("{context}: certificate expired")),
        Some(48) => {
            MeshError::TunnelUntrustedCa(format!("{context}: unknown certificate authority"))
        }
        _ => MeshError::TunnelUnauthenticated(format!("{context}: {error}")),
    }
}

pub(crate) fn write_private_file(path: &Path, bytes: &[u8]) -> Result<()> {
    use std::io::Write;

    let temporary = path.with_file_name(format!(
        ".{}.tmp",
        path.file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("mesh-quic-identity")
    ));
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(&temporary).map_err(|error| {
        MeshError::TransportUnavailable(format!(
            "create mesh QUIC identity file {}: {error}",
            temporary.display()
        ))
    })?;
    file.write_all(bytes)?;
    file.sync_all()?;
    drop(file);
    std::fs::rename(&temporary, path)?;
    restrict_file(path)
}

pub(crate) fn restrict_file(path: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    }
    Ok(())
}

pub(crate) fn restrict_directory(path: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

fn effective_mtu(connection: &Connection, requested: u16) -> Result<u16> {
    let max_datagram = connection.max_datagram_size().ok_or_else(|| {
        MeshError::TransportUnavailable("QUIC mesh peer does not accept DATAGRAM frames".to_owned())
    })?;
    let available = max_datagram.saturating_sub(QUIC_TUNNEL_HEADER_LEN);
    let mtu = requested.min(u16::try_from(available).unwrap_or(requested));
    if mtu < MIN_QUIC_TUNNEL_MTU {
        return Err(MeshError::TunnelMtu(format!(
            "QUIC path supports only {available} inner bytes; minimum is {MIN_QUIC_TUNNEL_MTU}"
        )));
    }
    if mtu < requested {
        debug!(
            requested,
            effective = mtu,
            max_datagram,
            "lowered QUIC mesh inner MTU to the path datagram budget"
        );
    }
    Ok(mtu)
}

fn build_root_store(certificates: &[CertificateDer<'static>]) -> Result<RootCertStore> {
    let mut roots = RootCertStore::empty();
    for certificate in certificates {
        roots.add(certificate.clone()).map_err(|error| {
            MeshError::TransportInvalid(format!("install mesh CA trust anchor: {error}"))
        })?;
    }
    Ok(roots)
}

/// Build the rustls server configuration shared by every QUIC listener.
///
/// TLS 1.3 session tickets are disabled (`send_tls13_tickets = 0`) so a
/// revoked client certificate cannot be hidden behind a resumed session.
/// Early data is also disabled. The rotation-overlap deadline is enforced by
/// [`CaClientVerifier`] at handshake time.
fn build_server_tls_config(
    identity: &MeshTlsIdentity,
    trust: Arc<Mutex<MeshTrustSet>>,
    ca: Option<&CaTrust>,
    revoked: SharedRevoked,
    config: &QuicTunnelConfig,
) -> Result<rustls::ServerConfig> {
    let provider = provider();
    let verifier: Arc<dyn ClientCertVerifier> = match ca {
        Some(ca) => {
            let inner = WebPkiClientVerifier::builder_with_provider(
                Arc::new(build_root_store(ca.active_certificates(unix_now()))?),
                Arc::clone(&provider),
            )
            .build()
            .map_err(|error| {
                MeshError::TransportInvalid(format!("mesh CA client verifier: {error}"))
            })?;
            let current_inner = if ca.previous_ca_not_after.is_some() && ca.certificates.len() > 1 {
                Some(
                    WebPkiClientVerifier::builder_with_provider(
                        Arc::new(build_root_store(&ca.certificates[..1])?),
                        Arc::clone(&provider),
                    )
                    .build()
                    .map_err(|error| {
                        MeshError::TransportInvalid(format!(
                            "mesh CA current-only client verifier: {error}"
                        ))
                    })?,
                )
            } else {
                None
            };
            Arc::new(CaClientVerifier {
                inner,
                current_inner,
                previous_ca_not_after: ca.previous_ca_not_after,
                ca: Arc::new(ca.clone()),
                trust,
                revoked,
                allow_self_signed: ca.allow_self_signed,
            })
        }
        None => Arc::new(PinnedClientVerifier {
            trusted: trust,
            revoked,
            provider: Arc::clone(&provider),
        }),
    };
    let mut crypto = rustls::ServerConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS13])
        .map_err(|error| MeshError::TransportInvalid(format!("TLS 1.3 setup failed: {error}")))?
        .with_client_cert_verifier(verifier)
        .with_single_cert(vec![identity.certificate.clone()], identity.key())
        .map_err(|error| {
            MeshError::TransportInvalid(format!("invalid QUIC mesh server certificate: {error}"))
        })?;
    crypto.send_tls13_tickets = 0;
    disable_server_early_data(&mut crypto);
    crypto.alpn_protocols = vec![config.alpn.as_bytes().to_vec()];
    Ok(crypto)
}

fn build_server_config(
    identity: &MeshTlsIdentity,
    trust: Arc<Mutex<MeshTrustSet>>,
    ca: Option<&CaTrust>,
    revoked: SharedRevoked,
    config: &QuicTunnelConfig,
    relayed: bool,
) -> Result<ServerConfig> {
    let crypto = build_server_tls_config(identity, trust, ca, revoked, config)?;
    let crypto = QuicServerConfig::try_from(crypto).map_err(|error| {
        MeshError::TransportInvalid(format!("invalid QUIC mesh TLS config: {error}"))
    })?;
    let mut server = ServerConfig::with_crypto(Arc::new(crypto));
    server
        .max_incoming(config.max_pending_incoming)
        .incoming_buffer_size(config.max_incoming_buffer_bytes)
        .incoming_buffer_size_total(config.max_total_incoming_buffer_bytes);
    server.transport_config(Arc::new(transport_config(config, relayed)?));
    Ok(server)
}

fn disable_server_early_data(config: &mut rustls::ServerConfig) {
    config.max_early_data_size = QUIC_SERVER_MAX_EARLY_DATA_SIZE;
}

/// Build the rustls client configuration shared by every outbound dial.
///
/// Session resumption is disabled so every connection performs a full
/// handshake and a revoked client certificate is re-checked.
fn build_client_tls_config(
    identity: &MeshTlsIdentity,
    server_fingerprint: Option<[u8; 32]>,
    expected_node_id: &str,
    ca: Option<&CaTrust>,
    revoked: SharedRevoked,
    alpn: &str,
) -> Result<rustls::ClientConfig> {
    let provider = provider();
    let verifier: Arc<dyn ServerCertVerifier> = match ca {
        Some(ca) => {
            let inner = WebPkiServerVerifier::builder_with_provider(
                Arc::new(build_root_store(ca.active_certificates(unix_now()))?),
                Arc::clone(&provider),
            )
            .build()
            .map_err(|error| {
                MeshError::TransportInvalid(format!("mesh CA server verifier: {error}"))
            })?;
            let current_inner = if ca.previous_ca_not_after.is_some() && ca.certificates.len() > 1 {
                Some(
                    WebPkiServerVerifier::builder_with_provider(
                        Arc::new(build_root_store(&ca.certificates[..1])?),
                        Arc::clone(&provider),
                    )
                    .build()
                    .map_err(|error| {
                        MeshError::TransportInvalid(format!(
                            "mesh CA current-only server verifier: {error}"
                        ))
                    })?,
                )
            } else {
                None
            };
            let expected_name = ServerName::try_from(expected_node_id.to_owned()).map_err(|_| {
                MeshError::TransportInvalid(format!(
                    "mesh node id {expected_node_id:?} is not a DNS SAN; CA mode requires a DNS-compatible node id"
                ))
            })?;
            Arc::new(CaServerVerifier {
                inner,
                current_inner,
                previous_ca_not_after: ca.previous_ca_not_after,
                ca: Arc::new(ca.clone()),
                expected_name,
                expected_pin: server_fingerprint,
                allow_self_signed: ca.allow_self_signed,
                revoked,
            })
        }
        None => {
            let expected = server_fingerprint.ok_or_else(|| {
                MeshError::TunnelUnauthenticated(
                    "QUIC tunnel descriptor has no certificate fingerprint".to_owned(),
                )
            })?;
            Arc::new(PinnedServerVerifier {
                expected,
                revoked,
                provider: Arc::clone(&provider),
            })
        }
    };
    let mut crypto = rustls::ClientConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS13])
        .map_err(|error| MeshError::TransportInvalid(format!("TLS 1.3 setup failed: {error}")))?
        .dangerous()
        .with_custom_certificate_verifier(verifier)
        .with_client_auth_cert(vec![identity.certificate.clone()], identity.key())
        .map_err(|error| {
            MeshError::TransportInvalid(format!("invalid QUIC mesh client certificate: {error}"))
        })?;
    crypto.resumption = Resumption::disabled();
    crypto.alpn_protocols = vec![alpn.as_bytes().to_vec()];
    Ok(crypto)
}

#[allow(clippy::too_many_arguments)]
fn build_client_config(
    identity: &MeshTlsIdentity,
    server_fingerprint: Option<[u8; 32]>,
    expected_node_id: &str,
    ca: Option<&CaTrust>,
    revoked: SharedRevoked,
    alpn: &str,
    config: &QuicTunnelConfig,
    relayed: bool,
) -> Result<quinn::ClientConfig> {
    let crypto = build_client_tls_config(
        identity,
        server_fingerprint,
        expected_node_id,
        ca,
        revoked,
        alpn,
    )?;
    let crypto = QuicClientConfig::try_from(crypto).map_err(|error| {
        MeshError::TransportInvalid(format!("invalid QUIC mesh TLS config: {error}"))
    })?;
    let mut client = quinn::ClientConfig::new(Arc::new(crypto));
    client.transport_config(Arc::new(transport_config(config, relayed)?));
    Ok(client)
}

fn revoked_contains(
    revoked: &SharedRevoked,
    certificate: &CertificateDer<'_>,
    issuer_fingerprint: Option<&[u8; 32]>,
) -> bool {
    revoked
        .read()
        .unwrap_or_else(|error| error.into_inner())
        .contains_certificate_for_issuer(certificate.as_ref(), issuer_fingerprint)
}

fn is_unknown_issuer(error: &rustls::Error) -> bool {
    matches!(
        error,
        rustls::Error::InvalidCertificate(rustls::CertificateError::UnknownIssuer)
    )
}

fn transport_config(config: &QuicTunnelConfig, relayed: bool) -> Result<TransportConfig> {
    let mut transport = TransportConfig::default();
    let idle = IdleTimeout::try_from(config.idle_timeout).map_err(|_| {
        MeshError::TransportInvalid("QUIC mesh idle timeout is too large".to_owned())
    })?;
    transport.max_idle_timeout(Some(idle));
    transport.keep_alive_interval(config.keep_alive_interval);
    if relayed {
        // TURN ChannelData adds four bytes and the relay-to-peer path may be
        // smaller than the direct path; stay at the QUIC minimum and do not
        // probe upward through the relay.
        transport.initial_mtu(TURN_RELAY_QUIC_MTU);
        transport.min_mtu(TURN_RELAY_QUIC_MTU);
        transport.mtu_discovery_config(None);
    } else {
        transport.initial_mtu(INITIAL_QUIC_MTU);
        transport.min_mtu(1200);
    }
    transport.datagram_receive_buffer_size(Some(1024 * 1024));
    transport.datagram_send_buffer_size(1024 * 1024);
    Ok(transport)
}

/// Verify the pinned server certificate and the TLS 1.3 handshake signature.
///
/// The fingerprint is the identity; the DNS `server_name` is deliberately not
/// matched here (mesh peers are not DNS-named and the record carries the pin).
/// CA-chain, name and certificate-time checks are replaced by the pin; the
/// handshake signature is still verified with the provider's standard
/// algorithms, so this is pinning policy, not custom cryptography.
#[derive(Debug)]
struct PinnedServerVerifier {
    expected: [u8; 32],
    revoked: SharedRevoked,
    provider: Arc<rustls::crypto::CryptoProvider>,
}

impl ServerCertVerifier for PinnedServerVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> std::result::Result<ServerCertVerified, rustls::Error> {
        let fingerprint = fingerprint_bytes(end_entity);
        if revoked_contains(&self.revoked, end_entity, None) {
            warn!("QUIC mesh server certificate is revoked");
            return Err(rustls::Error::InvalidCertificate(
                rustls::CertificateError::Revoked,
            ));
        }
        if fingerprint != self.expected {
            warn!("QUIC mesh server certificate fingerprint does not match the pin");
            return Err(rustls::Error::InvalidCertificate(
                rustls::CertificateError::ApplicationVerificationFailure,
            ));
        }
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.provider
            .signature_verification_algorithms
            .supported_schemes()
    }
}

/// Verify a CA-issued server certificate and its expected node id.
///
/// The webpki verifier checks the chain to the configured CA, validity and the
/// server-auth EKU. The expected node id is verified as a DNS SAN. Pinned
/// self-signed peers are accepted only with the explicit
/// `allow_self_signed` migration flag and an exact pin.
#[derive(Debug)]
struct CaServerVerifier {
    inner: Arc<WebPkiServerVerifier>,
    /// Current-CA-only verifier used after the rotation overlap deadline.
    current_inner: Option<Arc<WebPkiServerVerifier>>,
    previous_ca_not_after: Option<i64>,
    ca: Arc<CaTrust>,
    expected_name: ServerName<'static>,
    expected_pin: Option<[u8; 32]>,
    allow_self_signed: bool,
    revoked: SharedRevoked,
}

impl CaServerVerifier {
    fn active_inner(&self, now: UnixTime) -> &WebPkiServerVerifier {
        if self
            .previous_ca_not_after
            .is_some_and(|deadline| now.as_secs() >= deadline as u64)
        {
            if let Some(current) = &self.current_inner {
                return current;
            }
        }
        &self.inner
    }
}

impl ServerCertVerifier for CaServerVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        ocsp_response: &[u8],
        now: UnixTime,
    ) -> std::result::Result<ServerCertVerified, rustls::Error> {
        let fingerprint = fingerprint_bytes(end_entity);
        if revoked_contains(
            &self.revoked,
            end_entity,
            self.ca.issuer_fingerprint(end_entity.as_ref()).as_ref(),
        ) {
            warn!("QUIC mesh server certificate is revoked");
            return Err(rustls::Error::InvalidCertificate(
                rustls::CertificateError::Revoked,
            ));
        }
        match self.active_inner(now).verify_server_cert(
            end_entity,
            intermediates,
            &self.expected_name,
            ocsp_response,
            now,
        ) {
            Ok(verified) => Ok(verified),
            Err(error)
                if self.allow_self_signed
                    && is_unknown_issuer(&error)
                    && self.expected_pin == Some(fingerprint) =>
            {
                warn!("QUIC mesh peer presented an explicitly allowed self-signed certificate");
                Ok(ServerCertVerified::assertion())
            }
            Err(error) => {
                warn!(%error, "QUIC mesh CA server certificate verification failed");
                Err(error)
            }
        }
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        self.inner.verify_tls12_signature(message, cert, dss)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        self.inner.verify_tls13_signature(message, cert, dss)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.inner.supported_verify_schemes()
    }
}

/// Verify the client certificate pin. Client authentication is mandatory.
#[derive(Debug)]
struct PinnedClientVerifier {
    trusted: Arc<Mutex<MeshTrustSet>>,
    revoked: SharedRevoked,
    provider: Arc<rustls::crypto::CryptoProvider>,
}

impl ClientCertVerifier for PinnedClientVerifier {
    fn offer_client_auth(&self) -> bool {
        true
    }

    fn client_auth_mandatory(&self) -> bool {
        true
    }

    fn root_hint_subjects(&self) -> &[DistinguishedName] {
        // Pinning has no CA subject hints; an empty list tells clients to send
        // their configured certificate.
        &[]
    }

    fn verify_client_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _now: UnixTime,
    ) -> std::result::Result<ClientCertVerified, rustls::Error> {
        let fingerprint = fingerprint_bytes(end_entity);
        if revoked_contains(&self.revoked, end_entity, None) {
            warn!("QUIC mesh client certificate is revoked");
            return Err(rustls::Error::InvalidCertificate(
                rustls::CertificateError::Revoked,
            ));
        }
        if !self
            .trusted
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .pinned
            .contains_key(&fingerprint)
        {
            warn!("QUIC mesh client certificate is not in the trusted set");
            return Err(rustls::Error::InvalidCertificate(
                rustls::CertificateError::ApplicationVerificationFailure,
            ));
        }
        Ok(ClientCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.provider
            .signature_verification_algorithms
            .supported_schemes()
    }
}

/// Verify a CA-issued client certificate and its node id.
///
/// The chain, validity and client-auth EKU come from the webpki verifier; the
/// node id must match a trusted member's DNS SAN. A CA-issued certificate for
/// an unknown node id is rejected even though the CA signature is valid.
#[derive(Debug)]
struct CaClientVerifier {
    inner: Arc<dyn ClientCertVerifier>,
    /// Current-CA-only verifier used after the rotation overlap deadline.
    current_inner: Option<Arc<dyn ClientCertVerifier>>,
    previous_ca_not_after: Option<i64>,
    ca: Arc<CaTrust>,
    trust: Arc<Mutex<MeshTrustSet>>,
    revoked: SharedRevoked,
    allow_self_signed: bool,
}

impl CaClientVerifier {
    fn active_inner(&self, now: UnixTime) -> &dyn ClientCertVerifier {
        if self
            .previous_ca_not_after
            .is_some_and(|deadline| now.as_secs() >= deadline as u64)
        {
            if let Some(current) = &self.current_inner {
                return current.as_ref();
            }
        }
        self.inner.as_ref()
    }
}

impl ClientCertVerifier for CaClientVerifier {
    fn offer_client_auth(&self) -> bool {
        self.inner.offer_client_auth()
    }

    fn client_auth_mandatory(&self) -> bool {
        self.inner.client_auth_mandatory()
    }

    fn root_hint_subjects(&self) -> &[DistinguishedName] {
        self.inner.root_hint_subjects()
    }

    fn verify_client_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        now: UnixTime,
    ) -> std::result::Result<ClientCertVerified, rustls::Error> {
        let fingerprint = fingerprint_bytes(end_entity);
        if revoked_contains(
            &self.revoked,
            end_entity,
            self.ca.issuer_fingerprint(end_entity.as_ref()).as_ref(),
        ) {
            warn!("QUIC mesh client certificate is revoked");
            return Err(rustls::Error::InvalidCertificate(
                rustls::CertificateError::Revoked,
            ));
        }
        match self
            .active_inner(now)
            .verify_client_cert(end_entity, intermediates, now)
        {
            Ok(verified) => {
                let trust = self.trust.lock().unwrap_or_else(|error| error.into_inner());
                let matched = trust
                    .members
                    .keys()
                    .any(|node_id| certificate_matches_node(end_entity, node_id));
                drop(trust);
                if matched {
                    Ok(verified)
                } else {
                    warn!("QUIC mesh client certificate is not issued for a trusted node id");
                    Err(rustls::Error::InvalidCertificate(
                        rustls::CertificateError::ApplicationVerificationFailure,
                    ))
                }
            }
            Err(error)
                if self.allow_self_signed
                    && is_unknown_issuer(&error)
                    && self
                        .trust
                        .lock()
                        .unwrap_or_else(|error| error.into_inner())
                        .pinned
                        .contains_key(&fingerprint) =>
            {
                warn!("QUIC mesh peer presented an explicitly allowed self-signed certificate");
                Ok(ClientCertVerified::assertion())
            }
            Err(error) => {
                warn!(%error, "QUIC mesh CA client certificate verification failed");
                Err(error)
            }
        }
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        self.inner.verify_tls12_signature(message, cert, dss)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        self.inner.verify_tls13_signature(message, cert, dss)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.inner.supported_verify_schemes()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hybrid_tls_profile_contains_no_classical_key_exchange_fallback() {
        let groups = provider()
            .kx_groups
            .iter()
            .map(|group| group.name())
            .collect::<Vec<_>>();

        assert_eq!(groups, [rustls::NamedGroup::X25519MLKEM768]);
    }

    #[tokio::test]
    async fn mesh_listener_rejects_a_classical_only_tls_peer() {
        let client_identity = MeshTlsIdentity::generate("classical-client").unwrap();
        let server_identity = MeshTlsIdentity::generate("hybrid-server").unwrap();
        let client_node = MeshNode::generate("classical-client", "10.200.1.2", 0).0;
        let config = QuicTunnelConfig {
            handshake_timeout: Duration::from_secs(2),
            ..QuicTunnelConfig::default()
        };
        let listener = Arc::new(
            QuicTunnelListener::bind(
                "127.0.0.1:0".parse().unwrap(),
                server_identity.clone(),
                vec![TrustedMeshPeer::new(client_node, client_identity.fingerprint()).unwrap()],
                config.clone(),
            )
            .unwrap(),
        );
        let accept_task = {
            let listener = Arc::clone(&listener);
            tokio::spawn(async move { listener.accept().await })
        };

        let mut classical_provider = rustls::crypto::ring::default_provider();
        classical_provider.kx_groups = vec![rustls::crypto::ring::kx_group::X25519];
        let classical_provider = Arc::new(classical_provider);
        let verifier: Arc<dyn ServerCertVerifier> = Arc::new(PinnedServerVerifier {
            expected: server_identity.fingerprint_bytes(),
            revoked: Arc::new(std::sync::RwLock::new(RevokedSet::default())),
            provider: Arc::clone(&classical_provider),
        });
        let mut tls = rustls::ClientConfig::builder_with_provider(classical_provider)
            .with_protocol_versions(&[&rustls::version::TLS13])
            .unwrap()
            .dangerous()
            .with_custom_certificate_verifier(verifier)
            .with_client_auth_cert(
                vec![client_identity.certificate.clone()],
                client_identity.key(),
            )
            .unwrap();
        tls.alpn_protocols = vec![config.alpn.as_bytes().to_vec()];
        let quic_tls = QuicClientConfig::try_from(tls).unwrap();
        let mut endpoint = Endpoint::client("127.0.0.1:0".parse().unwrap()).unwrap();
        endpoint.set_default_client_config(quinn::ClientConfig::new(Arc::new(quic_tls)));
        let connecting = endpoint
            .connect(listener.local_addr().unwrap(), &config.server_name)
            .unwrap();

        let client_result = tokio::time::timeout(Duration::from_secs(3), connecting)
            .await
            .expect("classical-only client handshake must finish or fail promptly");
        let client_error = client_result
            .expect_err("mesh QUIC must reject a client that only offers classical X25519");
        assert!(
            format!("{client_error:?}").contains("NoKxGroupsInCommon"),
            "classical-only peer must fail specifically because no hybrid key exchange is common: {client_error:?}"
        );
        let server_result = tokio::time::timeout(Duration::from_secs(3), accept_task)
            .await
            .expect("mesh listener must observe the failed handshake")
            .expect("mesh listener task must not panic");
        assert!(
            server_result.is_err(),
            "mesh listener must not admit a classical-only peer"
        );

        endpoint.close(0u32.into(), b"test complete");
        listener.close();
    }

    #[test]
    fn tunnel_datagram_rejects_incomplete_or_inconsistent_ip_lengths() {
        let mut ipv4 = vec![0u8; 20];
        ipv4[0] = 0x45;
        ipv4[2..4].copy_from_slice(&20u16.to_be_bytes());
        assert!(validate_inner_ip_packet(&ipv4).is_ok());
        let valid_frame = QuicMeshLink::encode(&ipv4);
        assert_eq!(QuicMeshLink::decode(&valid_frame, 1280).unwrap(), ipv4);

        let mut truncated_ipv4 = ipv4.clone();
        truncated_ipv4[2..4].copy_from_slice(&21u16.to_be_bytes());
        assert!(validate_inner_ip_packet(&truncated_ipv4).is_err());
        let malformed_frame = QuicMeshLink::encode(&truncated_ipv4);
        assert!(QuicMeshLink::decode(&malformed_frame, 1280).is_err());

        let mut invalid_ihl = ipv4.clone();
        invalid_ihl[0] = 0x44;
        assert!(validate_inner_ip_packet(&invalid_ihl).is_err());

        let mut ipv6 = vec![0u8; 48];
        ipv6[0] = 0x60;
        ipv6[4..6].copy_from_slice(&8u16.to_be_bytes());
        assert!(validate_inner_ip_packet(&ipv6).is_ok());

        let mut truncated_ipv6 = ipv6.clone();
        truncated_ipv6[4..6].copy_from_slice(&9u16.to_be_bytes());
        assert!(validate_inner_ip_packet(&truncated_ipv6).is_err());

        let mut unsupported_jumbo = ipv6;
        unsupported_jumbo[4..6].copy_from_slice(&0u16.to_be_bytes());
        assert!(validate_inner_ip_packet(&unsupported_jumbo).is_err());
    }

    #[test]
    fn quic_admission_config_rejects_zero_and_excessive_limits() {
        let mut config = QuicTunnelConfig::default();
        assert!(config.validate().is_ok());

        config.max_pending_incoming = 0;
        assert!(config.validate().is_err());
        config = QuicTunnelConfig::default();
        config.max_pending_incoming = 65_537;
        assert!(config.validate().is_err());

        config = QuicTunnelConfig::default();
        config.max_incoming_buffer_bytes = 0;
        assert!(config.validate().is_err());
        config = QuicTunnelConfig::default();
        config.max_incoming_buffer_bytes = 10 * 1024 * 1024 + 1;
        assert!(config.validate().is_err());

        config = QuicTunnelConfig::default();
        config.max_total_incoming_buffer_bytes = config.max_incoming_buffer_bytes - 1;
        assert!(config.validate().is_err());
        config = QuicTunnelConfig::default();
        config.max_total_incoming_buffer_bytes = 100 * 1024 * 1024 + 1;
        assert!(config.validate().is_err());

        config = QuicTunnelConfig::default();
        config.max_concurrent_handshakes = 0;
        assert!(config.validate().is_err());
        config = QuicTunnelConfig::default();
        config.max_concurrent_handshakes = config.max_pending_incoming + 1;
        assert!(config.validate().is_err());
    }

    #[test]
    fn server_config_applies_quic_admission_limits() {
        let config = QuicTunnelConfig {
            max_pending_incoming: 7,
            max_incoming_buffer_bytes: 32 * 1024,
            max_total_incoming_buffer_bytes: 256 * 1024,
            max_concurrent_handshakes: 3,
            ..QuicTunnelConfig::default()
        };
        let identity = MeshTlsIdentity::generate("admission-test").unwrap();
        let server = build_server_config(
            &identity,
            Arc::new(Mutex::new(MeshTrustSet::default())),
            None,
            Arc::new(std::sync::RwLock::new(RevokedSet::default())),
            &config,
            false,
        )
        .unwrap();
        let debug = format!("{server:?}");
        assert!(debug.contains("max_incoming: 7"), "{debug}");
        assert!(debug.contains("incoming_buffer_size: 32768"), "{debug}");
        assert!(
            debug.contains("incoming_buffer_size_total: 262144"),
            "{debug}"
        );
    }

    #[tokio::test]
    async fn listener_handshake_slot_is_released_after_timeout() {
        let config = QuicTunnelConfig {
            handshake_timeout: Duration::from_millis(30),
            max_concurrent_handshakes: 1,
            ..QuicTunnelConfig::default()
        };
        let listener = QuicTunnelListener::bind_dynamic(
            "127.0.0.1:0".parse().unwrap(),
            MeshTlsIdentity::generate("timeout-test").unwrap(),
            config,
        )
        .unwrap();

        assert!(listener.accept().await.is_err());
        assert_eq!(listener.handshake_slots.available_permits(), 1);
        listener.close();
    }

    #[tokio::test]
    async fn listener_rejects_excess_accepts_and_close_unblocks_admitted_call() {
        let config = QuicTunnelConfig {
            handshake_timeout: Duration::from_secs(30),
            max_concurrent_handshakes: 1,
            ..QuicTunnelConfig::default()
        };
        let listener = Arc::new(
            QuicTunnelListener::bind_dynamic(
                "127.0.0.1:0".parse().unwrap(),
                MeshTlsIdentity::generate("close-test").unwrap(),
                config,
            )
            .unwrap(),
        );
        let first = {
            let listener = Arc::clone(&listener);
            tokio::spawn(async move { listener.accept().await })
        };
        tokio::time::timeout(Duration::from_secs(1), async {
            while listener.handshake_slots.available_permits() != 0 {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("first accept should acquire the only handshake slot");
        assert_eq!(listener.handshake_slots.available_permits(), 0);

        let second = tokio::time::timeout(Duration::from_millis(100), listener.accept())
            .await
            .expect("excess accept should fail without waiting")
            .expect_err("listener must reject accepts above its configured limit");
        assert!(matches!(second, MeshError::TransportUnavailable(_)));

        listener.close();
        assert!(tokio::time::timeout(Duration::from_secs(1), first)
            .await
            .expect("first accept should unblock")
            .unwrap()
            .is_err());
    }

    #[test]
    fn rotation_overlap_trusts_both_cas_and_reports_the_current_one() {
        let previous = MeshCa::generate().expect("previous CA");
        let current = MeshCa::generate().expect("current CA");
        let identity = MeshTlsIdentity::issue_from_ca(&current, "node-a").expect("leaf");
        let config = MeshQuicConfig::from_issued_chain(
            identity,
            vec![
                current.certificate_der().to_vec(),
                previous.certificate_der().to_vec(),
            ],
            "127.0.0.1:0".parse().expect("bind"),
            QuicTunnelConfig::default(),
            None,
        )
        .expect("config");
        let trust = config.resolved_ca().expect("ca").expect("some");
        assert_eq!(trust.certificates.len(), 2);
        assert_eq!(
            format_certificate_fingerprint(&trust.primary_fingerprint()),
            current.fingerprint()
        );
        assert!(matches!(
            config.trust_mode().expect("mode"),
            MeshQuicTrustMode::MeshCa { .. }
        ));
    }

    #[test]
    fn revoked_serial_rejects_a_leaf_without_a_fingerprint_entry() {
        let ca = MeshCa::generate().expect("CA");
        let (leaf, _key) = ca.issue("node-a").expect("leaf");
        let (_, parsed) =
            x509_parser::certificate::X509Certificate::from_der(&leaf).expect("parse leaf");
        let serial = x509_serial_hex(parsed.raw_serial());
        let revoked = RevokedSet::from_lists(&[], std::slice::from_ref(&serial)).expect("set");
        assert!(revoked.contains_certificate(&leaf));
        let other = RevokedSet::from_lists(&[], &["1".to_owned()]).expect("set");
        if serial != "1" {
            assert!(!other.contains_certificate(&leaf));
        }
    }

    #[test]
    fn multi_ca_chain_rejects_an_unrelated_ca() {
        let ca = MeshCa::generate().expect("CA");
        let unrelated = MeshCa::generate().expect("other");
        let config = MeshQuicConfig::from_issued_chain(
            MeshTlsIdentity::issue_from_ca(&ca, "node-a").expect("leaf"),
            vec![ca.certificate_der().to_vec()],
            "127.0.0.1:0".parse().expect("bind"),
            QuicTunnelConfig::default(),
            None,
        )
        .expect("config");
        let mut other = config.clone();
        other.trusted_ca_fingerprint = Some(unrelated.fingerprint());
        assert!(other.resolved_ca().is_err());
    }

    #[test]
    fn quic_server_tls_config_disables_early_data() {
        let identity = MeshTlsIdentity::generate("early-data-test").unwrap();
        let mut config = rustls::ServerConfig::builder_with_provider(provider())
            .with_protocol_versions(&[&rustls::version::TLS13])
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(vec![identity.certificate.clone()], identity.key())
            .unwrap();

        // Simulate a future Rustls default that enables early data, then apply
        // the same guard used by the QUIC server config construction.
        config.max_early_data_size = u32::MAX;
        disable_server_early_data(&mut config);

        assert_eq!(config.max_early_data_size, 0);
    }

    #[test]
    fn quic_server_tls_config_disables_tls13_session_tickets() {
        let identity = MeshTlsIdentity::generate("ticket-test").unwrap();
        let config = build_server_tls_config(
            &identity,
            Arc::new(Mutex::new(MeshTrustSet::default())),
            None,
            Arc::new(std::sync::RwLock::new(RevokedSet::default())),
            &QuicTunnelConfig::default(),
        )
        .unwrap();
        assert_eq!(config.send_tls13_tickets, 0);
        assert_eq!(config.max_early_data_size, 0);
    }

    #[test]
    fn quic_client_tls_config_disables_resumption() {
        let identity = MeshTlsIdentity::generate("resumption-test").unwrap();
        let config = build_client_tls_config(
            &identity,
            Some(identity.fingerprint_bytes()),
            "node-a",
            None,
            Arc::new(std::sync::RwLock::new(RevokedSet::default())),
            DEFAULT_MESH_ALPN,
        )
        .unwrap();
        // Rustls stores the no-op session cache in `Resumption::disabled()`;
        // the Debug form names it, so a future change back to a real cache is
        // caught by this regression test.
        let debug = format!("{:?}", config.resumption);
        assert!(
            debug.contains("NoClientSessionStorage"),
            "resumption must stay disabled: {debug}"
        );
    }

    #[test]
    fn previous_ca_is_not_active_after_the_overlap_deadline() {
        let current = MeshCa::generate().expect("current");
        let previous = MeshCa::generate().expect("previous");
        let trust = resolve_ca_trust_with_deadline(
            vec![
                current.certificate_der().to_vec(),
                previous.certificate_der().to_vec(),
            ],
            Some(&current.fingerprint()),
            false,
            Some(1_000),
        )
        .expect("trust");
        assert_eq!(trust.active_certificates(999).len(), 2);
        assert_eq!(trust.active_certificates(1_000).len(), 1);
        assert_eq!(
            trust.active_certificates(1_001)[0].as_ref(),
            current.certificate_der()
        );
    }
}
