//! Optional mesh certificate authority for QUIC tunnel identities.
//!
//! The CA is the long-lived trust root for CA mode. It signs short-lived node
//! certificates, so a node can rotate its QUIC key/certificate without peers
//! re-pinning the leaf. The CA private key never leaves the mesh state
//! directory (`0600`); only the DER certificate and its SHA-256 fingerprint are
//! distributed.
//!
//! Without a configured CA the crate keeps the existing self-signed,
//! fingerprint-pinned identity mode (see [`crate::quic_tunnel::MeshTlsIdentity`]).

use std::fmt;
use std::path::Path;
use std::time::Duration;

use rcgen::{
    BasicConstraints, CertificateParams, CertificateSigningRequestParams, DistinguishedName,
    DnType, IsCa, KeyPair,
};
use rustls::pki_types::CertificateDer;
use sha2::{Digest, Sha256};
use time::OffsetDateTime;

use crate::error::{MeshError, Result};
use crate::quic_tunnel::{restrict_directory, restrict_file, write_private_file};
use crate::transport::format_certificate_fingerprint;

/// DER CA certificate written by [`MeshCa::load_or_create`].
pub const MESH_CA_CERT_FILE: &str = "mesh-ca.cert.der";
/// PKCS#8 CA private key written by [`MeshCa::load_or_create`].
pub const MESH_CA_KEY_FILE: &str = "mesh-ca.key.der";

/// Default validity of a CA-issued node certificate (90 days).
pub const DEFAULT_NODE_CERT_VALIDITY: Duration = Duration::from_secs(90 * 24 * 60 * 60);
/// Default validity of a newly generated mesh CA (10 years).
pub const DEFAULT_CA_VALIDITY: Duration = Duration::from_secs(10 * 365 * 24 * 60 * 60);

const CA_COMMON_NAME: &str = "Ozma Mesh CA";
const CLOCK_SKEW: Duration = Duration::from_secs(5 * 60);

/// Mesh certificate authority: an X.509 CA certificate and its private key.
///
/// Multiple CAs can be trusted by a peer (for migration), but each node signs
/// with exactly one local CA. `Debug` never prints key material.
pub struct MeshCa {
    certificate: CertificateDer<'static>,
    issuer: rcgen::Certificate,
    key: KeyPair,
    fingerprint: [u8; 32],
}

impl fmt::Debug for MeshCa {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("MeshCa")
            .field("certificate_len", &self.certificate.as_ref().len())
            .field("fingerprint", &self.fingerprint_hex())
            .field("key", &"<redacted>")
            .finish()
    }
}

impl MeshCa {
    /// Generate a fresh self-signed mesh CA (ECDSA P-256).
    pub fn generate() -> Result<Self> {
        let key = KeyPair::generate().map_err(|error| {
            MeshError::TransportInvalid(format!("generate mesh CA key: {error}"))
        })?;
        let params = ca_params(OffsetDateTime::now_utc())?;
        let issuer = params.self_signed(&key).map_err(|error| {
            MeshError::TransportInvalid(format!("sign mesh CA certificate: {error}"))
        })?;
        let certificate = issuer.der().clone();
        Ok(Self {
            fingerprint: fingerprint_bytes(&certificate),
            certificate,
            issuer,
            key,
        })
    }

    /// Load the CA from `directory`, generating it on first use.
    ///
    /// Both the certificate and PKCS#8 key are written with `0600`
    /// permissions. A half-present pair is a typed error rather than silently
    /// replacing the trust root.
    pub fn load_or_create(directory: &Path) -> Result<Self> {
        let certificate_path = directory.join(MESH_CA_CERT_FILE);
        let key_path = directory.join(MESH_CA_KEY_FILE);
        std::fs::create_dir_all(directory).map_err(|error| {
            MeshError::TransportUnavailable(format!(
                "create mesh CA directory {}: {error}",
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
                Self::from_der(certificate, key)
            }
            (false, false) => {
                let ca = Self::generate()?;
                write_private_file(&certificate_path, ca.certificate_der())?;
                write_private_file(&key_path, ca.key.serialize_der().as_slice())?;
                Ok(ca)
            }
            _ => Err(MeshError::TransportInvalid(format!(
                "mesh CA in {} is incomplete; expected both {} and {}",
                directory.display(),
                MESH_CA_CERT_FILE,
                MESH_CA_KEY_FILE
            ))),
        }
    }

    /// Build a CA from DER certificate bytes and a PKCS#8 private key.
    ///
    /// The certificate is parsed to recover the issuer subject and key usage,
    /// so an externally provisioned (controller/Connect) CA works as long as
    /// its private key is available to the node.
    pub fn from_der(certificate_der: Vec<u8>, private_key_der: Vec<u8>) -> Result<Self> {
        if certificate_der.is_empty() || private_key_der.is_empty() {
            return Err(MeshError::TransportInvalid(
                "mesh CA certificate and key must not be empty".to_owned(),
            ));
        }
        let certificate = CertificateDer::from(certificate_der);
        let key = KeyPair::try_from(private_key_der.as_slice()).map_err(|error| {
            MeshError::TransportInvalid(format!("parse mesh CA private key: {error}"))
        })?;
        let params = CertificateParams::from_ca_cert_der(&certificate).map_err(|error| {
            MeshError::TransportInvalid(format!("parse mesh CA certificate: {error}"))
        })?;
        if !matches!(params.is_ca, IsCa::Ca(_)) {
            return Err(MeshError::TransportInvalid(
                "mesh CA certificate is not a CA certificate".to_owned(),
            ));
        }
        let issuer = params.self_signed(&key).map_err(|error| {
            MeshError::TransportInvalid(format!("rebuild mesh CA issuer: {error}"))
        })?;
        Ok(Self {
            fingerprint: fingerprint_bytes(&certificate),
            certificate,
            issuer,
            key,
        })
    }

    /// DER CA certificate bytes (the trust anchor peers install).
    pub fn certificate_der(&self) -> &[u8] {
        self.certificate.as_ref()
    }

    /// PEM CA certificate (the trust anchor controller/Connect distributes).
    pub fn certificate_pem(&self) -> String {
        self.issuer.pem()
    }

    /// Sign a PKCS#10 CSR and return the leaf certificate as PEM.
    ///
    /// This is the local-CA equivalent of the controller's HTTP enrollment; the
    /// CSR signature and requested SANs are parsed by `rcgen`. A malformed CSR
    /// is a typed [`MeshError::TransportInvalid`].
    pub fn sign_csr_pem(&self, csr_pem: &str) -> Result<String> {
        let request = CertificateSigningRequestParams::from_pem(csr_pem).map_err(|error| {
            MeshError::TransportInvalid(format!("parse mesh enrollment CSR: {error}"))
        })?;
        let certificate = request
            .signed_by(&self.issuer, &self.key)
            .map_err(|error| {
                MeshError::TransportInvalid(format!("sign mesh enrollment CSR: {error}"))
            })?;
        Ok(certificate.pem())
    }

    /// Lowercase hex SHA-256 of the DER CA certificate.
    pub fn fingerprint(&self) -> String {
        self.fingerprint_hex()
    }

    /// Raw SHA-256 of the DER CA certificate.
    pub fn fingerprint_bytes(&self) -> [u8; 32] {
        self.fingerprint
    }

    /// Issue a node certificate/key pair with the default 90-day validity.
    pub fn issue(&self, node_id: &str) -> Result<(Vec<u8>, Vec<u8>)> {
        self.issue_with_validity(node_id, DEFAULT_NODE_CERT_VALIDITY)
    }

    /// Issue a node certificate/key pair with an explicit validity window.
    ///
    /// The returned pair is `(certificate_der, pkcs8_key_der)`. The caller is
    /// responsible for persisting it privately; [`crate::quic_tunnel::MeshTlsIdentity`]
    /// does that in CA mode.
    pub fn issue_with_validity(
        &self,
        node_id: &str,
        validity: Duration,
    ) -> Result<(Vec<u8>, Vec<u8>)> {
        let node_id = validate_node_id(node_id)?;
        let key = KeyPair::generate().map_err(|error| {
            MeshError::TransportInvalid(format!("generate mesh node key: {error}"))
        })?;
        let now = OffsetDateTime::now_utc();
        let mut params = CertificateParams::new(vec![node_id.to_owned()]).map_err(|error| {
            MeshError::TransportInvalid(format!(
                "mesh node id {node_id:?} cannot be a certificate SAN: {error}"
            ))
        })?;
        params.distinguished_name = DistinguishedName::new();
        params
            .distinguished_name
            .push(DnType::CommonName, node_id.to_owned());
        params.is_ca = IsCa::NoCa;
        params.key_usages = vec![rcgen::KeyUsagePurpose::DigitalSignature];
        params.extended_key_usages = vec![
            rcgen::ExtendedKeyUsagePurpose::ServerAuth,
            rcgen::ExtendedKeyUsagePurpose::ClientAuth,
        ];
        params.not_before = now - time::Duration::seconds(CLOCK_SKEW.as_secs() as i64);
        params.not_after = now + time::Duration::seconds(validity.as_secs() as i64);
        params.use_authority_key_identifier_extension = true;
        let certificate = params
            .signed_by(&key, &self.issuer, &self.key)
            .map_err(|error| {
                MeshError::TransportInvalid(format!("sign mesh node certificate: {error}"))
            })?;
        Ok((certificate.der().to_vec(), key.serialize_der()))
    }

    fn fingerprint_hex(&self) -> String {
        format_certificate_fingerprint(&self.fingerprint)
    }
}

fn ca_params(now: OffsetDateTime) -> Result<CertificateParams> {
    let mut params = CertificateParams::new(Vec::<String>::new()).map_err(|error| {
        MeshError::TransportInvalid(format!("mesh CA certificate parameters: {error}"))
    })?;
    params.distinguished_name = DistinguishedName::new();
    params
        .distinguished_name
        .push(DnType::CommonName, CA_COMMON_NAME);
    params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    params.key_usages = vec![
        rcgen::KeyUsagePurpose::KeyCertSign,
        rcgen::KeyUsagePurpose::CrlSign,
        rcgen::KeyUsagePurpose::DigitalSignature,
    ];
    params.not_before = now - time::Duration::seconds(CLOCK_SKEW.as_secs() as i64);
    params.not_after = now + time::Duration::seconds(DEFAULT_CA_VALIDITY.as_secs() as i64);
    Ok(params)
}

fn validate_node_id(node_id: &str) -> Result<&str> {
    let node_id = node_id.trim();
    if node_id.is_empty() || node_id.len() > 255 {
        return Err(MeshError::TransportInvalid(
            "mesh QUIC certificate node id must be 1-255 bytes".to_owned(),
        ));
    }
    if node_id.chars().any(char::is_control) {
        return Err(MeshError::TransportInvalid(
            "mesh QUIC certificate node id must not contain control characters".to_owned(),
        ));
    }
    Ok(node_id)
}

fn fingerprint_bytes(certificate: &CertificateDer<'_>) -> [u8; 32] {
    let digest = Sha256::digest(certificate.as_ref());
    let mut bytes = [0u8; 32];
    bytes.copy_from_slice(&digest);
    bytes
}
