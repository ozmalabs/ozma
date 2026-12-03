//! Controller-issued mesh CA enrollment for QUIC tunnel identities.
//!
//! The runtime can already *consume* a mesh CA (`MeshQuicConfig::ca_certificate`),
//! but a node must obtain a leaf certificate without holding the CA key. This
//! module implements that flow:
//!
//! 1. load a persisted CA-issued identity, or generate a fresh key + PKCS#10
//!    CSR (`0600`) when none exists;
//! 2. ask `POST /api/v1/mesh/ca/enroll` (or direct registration) to sign it;
//! 3. validate the leaf against the CA and the pending key, then persist the
//!    leaf/key/chain atomically;
//! 4. build a [`MeshQuicConfig`] whose trust root is the CA certificate.
//!
//! A missing controller CA, a network failure, or an invalid response leaves
//! the old identity files untouched. [`MeshQuicConfig::provision`] remains the
//! explicit self-signed pinning fallback.
//!
//! Rotation reuses the same steps when the leaf expires within
//! [`RENEWAL_WINDOW`] or the controller advertises a different CA fingerprint.
//! Existing QUIC links survive; the next handshake uses the new leaf.

use std::path::Path;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use reqwest::Client;
use serde::Deserialize;
use thiserror::Error;
use tracing::{debug, info, warn};

use ozma_mesh::{
    MeshError, MeshQuicConfig, MeshQuicTrustConfig, MeshRelayConfig, MeshTlsIdentity,
    QuicTunnelConfig, RevocationFeed,
};

/// Leaf renewal threshold: seven days before expiry.
pub const RENEWAL_WINDOW: Duration = Duration::from_secs(7 * 24 * 60 * 60);
/// Persisted per-node bearer token used for enrollment/feed/TURN prefetch.
pub const MESH_ENROLLMENT_TOKEN_FILE: &str = "mesh-enrollment.token";
const MAX_ERROR_BODY: usize = 8 * 1024;

/// Typed mesh CA enrollment failures.
#[derive(Debug, Error)]
pub enum MeshEnrollmentError {
    #[error("mesh CA request failed: {0}")]
    Request(String),
    #[error("controller rejected mesh CA enrollment ({status}): {body}")]
    Rejected { status: u16, body: String },
    #[error("mesh node bearer token was rejected ({status}); provision it via registration or the enrollment-token endpoint")]
    TokenRejected { status: u16 },
    #[error("controller mesh CA response is missing {0}")]
    Missing(&'static str),
    #[error(transparent)]
    Identity(#[from] MeshError),
}

#[derive(Debug, Deserialize)]
struct EnrollmentResponse {
    #[serde(default)]
    mesh_ca_certificate: String,
    #[serde(default)]
    mesh_ca_chain: String,
    #[serde(default)]
    mesh_ca_expires_at: String,
    #[serde(default)]
    previous_ca_not_after: String,
}

#[derive(Debug, Deserialize)]
struct CaStatusResponse {
    #[serde(default)]
    mesh_ca_fingerprint: String,
    #[serde(default)]
    mesh_ca_certificate: String,
}

#[derive(Debug, Clone)]
pub struct ControllerCaStatus {
    pub fingerprint: String,
    pub certificate_pem: String,
}

/// Result of startup CA preparation.
#[derive(Debug, Default)]
pub struct PreparedMeshCa {
    /// CA-trust config when a persisted or freshly issued identity exists.
    /// `None` means the caller should use self-signed pinning.
    pub config: Option<MeshQuicConfig>,
    /// A pending CSR the caller may include in direct registration. It is kept
    /// after a failed enrollment so registration can still obtain a leaf.
    pub registration_csr: Option<String>,
    /// Fingerprint of the CA currently trusted by `config`.
    pub ca_fingerprint: Option<String>,
}

/// A freshly committed controller-issued identity ready to reload at runtime.
#[derive(Debug)]
pub struct RotatedMeshIdentity {
    pub identity: MeshTlsIdentity,
    /// CA chain, current first and previous during a rotation overlap.
    pub ca_certificates_der: Vec<Vec<u8>>,
    pub ca_fingerprint: String,
    pub expires_at: i64,
}

impl RotatedMeshIdentity {
    pub fn primary_ca(&self) -> Option<Vec<u8>> {
        self.ca_certificates_der.first().cloned()
    }
}

fn now_epoch() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| i64::try_from(duration.as_secs()).unwrap_or(i64::MAX))
        .unwrap_or(0)
}

/// Resolve the node bearer token: explicit `--api-token`, the environment,
/// then the persisted enrollment token written by registration.
pub fn load_token(state_directory: &Path, explicit: Option<&str>) -> Option<String> {
    let env_token = std::env::var("OZMA_API_TOKEN").ok();
    let file_token = std::fs::read_to_string(state_directory.join(MESH_ENROLLMENT_TOKEN_FILE)).ok();
    resolve_token(explicit, env_token.as_deref(), file_token.as_deref())
}

fn resolve_token(
    explicit: Option<&str>,
    env_token: Option<&str>,
    file_token: Option<&str>,
) -> Option<String> {
    for candidate in [explicit, env_token, file_token] {
        if let Some(token) = candidate.map(str::trim).filter(|token| !token.is_empty()) {
            return Some(token.to_owned());
        }
    }
    None
}

/// Persist a one-time enrollment token returned by registration (`0600`).
pub fn store_token(state_directory: &Path, token: &str) -> std::io::Result<()> {
    token_file_write(state_directory, token.trim())
}

fn token_file_write(state_directory: &Path, token: &str) -> std::io::Result<()> {
    if token.is_empty() {
        return Ok(());
    }
    std::fs::create_dir_all(state_directory)?;
    let path = state_directory.join(MESH_ENROLLMENT_TOKEN_FILE);
    let temporary = state_directory.join(format!(".{MESH_ENROLLMENT_TOKEN_FILE}.tmp"));
    {
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        use std::io::Write as _;
        let mut file = options.open(&temporary)?;
        file.write_all(token.as_bytes())?;
        file.sync_all()?;
    }
    std::fs::rename(&temporary, &path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))?;
    }
    Ok(())
}

fn auth_header(token: Option<&str>) -> Option<String> {
    token
        .map(str::trim)
        .filter(|token| !token.is_empty())
        .map(|token| format!("Bearer {token}"))
}

fn apply_auth(builder: reqwest::RequestBuilder, token: Option<&str>) -> reqwest::RequestBuilder {
    match auth_header(token) {
        Some(value) => builder.header(reqwest::header::AUTHORIZATION, value),
        None => builder,
    }
}

fn auth_failure(status: reqwest::StatusCode) -> bool {
    status == reqwest::StatusCode::UNAUTHORIZED || status == reqwest::StatusCode::FORBIDDEN
}

/// Fetch the public CA status, or `None` when the controller has no CA.
pub async fn fetch_ca_status(
    base_url: &str,
    token: Option<&str>,
) -> Result<Option<ControllerCaStatus>, MeshEnrollmentError> {
    let url = format!("{}/api/v1/mesh/ca", base_url.trim_end_matches('/'));
    let client = Client::builder()
        .timeout(Duration::from_secs(5))
        .build()
        .map_err(|error| MeshEnrollmentError::Request(error.to_string()))?;
    let response = apply_auth(client.get(&url), token)
        .send()
        .await
        .map_err(|error| MeshEnrollmentError::Request(error.to_string()))?;
    if response.status() == reqwest::StatusCode::NOT_FOUND {
        return Ok(None);
    }
    if auth_failure(response.status()) {
        return Err(MeshEnrollmentError::TokenRejected {
            status: response.status().as_u16(),
        });
    }
    if !response.status().is_success() {
        let status = response.status().as_u16();
        let body = bounded_body(response).await;
        return Err(MeshEnrollmentError::Rejected { status, body });
    }
    let body: CaStatusResponse = response
        .json()
        .await
        .map_err(|error| MeshEnrollmentError::Request(error.to_string()))?;
    if body.mesh_ca_fingerprint.trim().is_empty() || body.mesh_ca_certificate.trim().is_empty() {
        return Err(MeshEnrollmentError::Missing("mesh CA status"));
    }
    Ok(Some(ControllerCaStatus {
        fingerprint: body.mesh_ca_fingerprint.trim().to_ascii_lowercase(),
        certificate_pem: body.mesh_ca_certificate,
    }))
}

/// Submit one CSR to the controller.
async fn enroll(
    base_url: &str,
    node_id: &str,
    csr_pem: &str,
    token: Option<&str>,
) -> Result<EnrollmentResponse, MeshEnrollmentError> {
    let url = format!("{}/api/v1/mesh/ca/enroll", base_url.trim_end_matches('/'));
    let client = Client::builder()
        .timeout(Duration::from_secs(10))
        .build()
        .map_err(|error| MeshEnrollmentError::Request(error.to_string()))?;
    let response = apply_auth(client.post(&url), token)
        .json(&serde_json::json!({ "node_id": node_id, "csr": csr_pem }))
        .send()
        .await
        .map_err(|error| MeshEnrollmentError::Request(error.to_string()))?;
    if auth_failure(response.status()) {
        return Err(MeshEnrollmentError::TokenRejected {
            status: response.status().as_u16(),
        });
    }
    if !response.status().is_success() {
        let status = response.status().as_u16();
        let body = bounded_body(response).await;
        return Err(MeshEnrollmentError::Rejected { status, body });
    }
    let body: EnrollmentResponse = response
        .json()
        .await
        .map_err(|error| MeshEnrollmentError::Request(error.to_string()))?;
    if body.mesh_ca_certificate.trim().is_empty() {
        return Err(MeshEnrollmentError::Missing("mesh_ca_certificate"));
    }
    if body.mesh_ca_chain.trim().is_empty() {
        return Err(MeshEnrollmentError::Missing("mesh_ca_chain"));
    }
    Ok(body)
}

async fn bounded_body(response: reqwest::Response) -> String {
    let text = response.text().await.unwrap_or_default();
    if text.len() > MAX_ERROR_BODY {
        text[..MAX_ERROR_BODY].to_owned()
    } else {
        text
    }
}

fn build_issued_config(
    identity: MeshTlsIdentity,
    ca_certificates_der: Vec<Vec<u8>>,
) -> Result<MeshQuicConfig, MeshEnrollmentError> {
    Ok(MeshQuicConfig::from_issued_chain(
        identity,
        ca_certificates_der,
        ozma_mesh::mesh_quic_bind_addr_from_env()?,
        QuicTunnelConfig::default(),
        MeshRelayConfig::from_env()?,
    )?)
}

/// Fetch, verify and apply the signed revocation feed.
///
/// A stale or invalid feed is a typed error and never clears the revocations
/// already in `config`. A controller without a CA (404) is not an error.
pub async fn refresh_revocations(
    base_url: &str,
    token: Option<&str>,
    config: &mut MeshQuicConfig,
    now_epoch: i64,
) -> Result<bool, MeshEnrollmentError> {
    let Some(ca_certificate) = config
        .ca_certificate
        .clone()
        .or_else(|| config.additional_ca_certificates.first().cloned())
    else {
        return Ok(false);
    };
    let Some(feed) = fetch_revocation_feed(base_url, token, &ca_certificate).await? else {
        return Ok(false);
    };
    feed.apply_to_config(config, now_epoch)?;
    Ok(true)
}

/// Fetch and verify the signed feed against one trusted CA certificate.
pub async fn fetch_revocation_feed(
    base_url: &str,
    token: Option<&str>,
    ca_certificate_der: &[u8],
) -> Result<Option<RevocationFeed>, MeshEnrollmentError> {
    let url = format!(
        "{}/api/v1/mesh/ca/revocations",
        base_url.trim_end_matches('/')
    );
    let client = Client::builder()
        .timeout(Duration::from_secs(5))
        .build()
        .map_err(|error| MeshEnrollmentError::Request(error.to_string()))?;
    let response = apply_auth(client.get(&url), token)
        .send()
        .await
        .map_err(|error| MeshEnrollmentError::Request(error.to_string()))?;
    if response.status() == reqwest::StatusCode::NOT_FOUND {
        return Ok(None);
    }
    if auth_failure(response.status()) {
        return Err(MeshEnrollmentError::TokenRejected {
            status: response.status().as_u16(),
        });
    }
    if !response.status().is_success() {
        let status = response.status().as_u16();
        let body = bounded_body(response).await;
        return Err(MeshEnrollmentError::Rejected { status, body });
    }
    let body = response
        .bytes()
        .await
        .map_err(|error| MeshEnrollmentError::Request(error.to_string()))?;
    RevocationFeed::verify(&body, ca_certificate_der)
        .map(Some)
        .map_err(MeshEnrollmentError::Identity)
}

fn parse_optional_epoch(value: &str) -> Option<i64> {
    let text = value.trim();
    if text.is_empty() {
        return None;
    }
    time::OffsetDateTime::parse(text, &time::format_description::well_known::Rfc3339)
        .ok()
        .map(|timestamp| timestamp.unix_timestamp())
}

/// Prepare the startup QUIC configuration from a controller CA.
///
/// - no controller CA and no persisted identity: `config = None` (self-signed);
/// - a persisted identity still valid under the same CA: reuse without a
///   network enrollment;
/// - near expiry or a rotated CA: generate a CSR and re-enroll;
/// - enrollment failure with a persisted identity: keep that identity and
///   return the CSR for the direct-registration fallback.
pub async fn prepare(
    base_url: &str,
    node_id: &str,
    state_directory: &Path,
    token: Option<&str>,
) -> Result<PreparedMeshCa, MeshEnrollmentError> {
    let existing = match MeshTlsIdentity::load_issued(state_directory, node_id) {
        Ok(existing) => existing,
        Err(error) => {
            warn!(
                node_id,
                %error,
                "Mesh CA: persisted identity is no longer trusted; re-enrolling"
            );
            None
        }
    };
    let mut status_failed = false;
    let status = match fetch_ca_status(base_url, token).await {
        Ok(status) => status,
        Err(error) => {
            if matches!(error, MeshEnrollmentError::TokenRejected { .. }) {
                warn!(
                    node_id,
                    code = "mesh_enrollment_token_rejected",
                    %error,
                    "Mesh CA status was rejected; falling back to a persisted identity \
                     or self-signed pinning. Provision the node token via registration \
                     or the controller enrollment-token endpoint"
                );
            } else {
                warn!(%error, "Mesh CA status unavailable; using the persisted identity");
            }
            status_failed = true;
            None
        }
    };

    let Some(status) = status else {
        return match existing {
            Some((identity, ca_certificates)) => {
                let ca_fingerprint = identity.issued_by_ca();
                let mut config = build_issued_config(identity, ca_certificates)?;
                if let Err(error) =
                    refresh_revocations(base_url, token, &mut config, now_epoch()).await
                {
                    warn!(%error, "Mesh CA: revocation feed unavailable; keeping the persisted set");
                }
                info!(
                    node_id,
                    trust_mode = "mesh-ca",
                    ca_fingerprint = ca_fingerprint.as_deref().unwrap_or("unknown"),
                    "Mesh CA: controller has no CA; using the persisted issued identity"
                );
                Ok(PreparedMeshCa {
                    config: Some(config),
                    registration_csr: None,
                    ca_fingerprint,
                })
            }
            None => {
                info!(
                    node_id,
                    trust_mode = "self-signed-pin",
                    "Mesh CA: controller has no CA; keeping self-signed pinning"
                );
                // The status endpoint may be unreachable while direct
                // registration still works. Keep a CSR so registration can
                // obtain a leaf; otherwise no pending key is created.
                let registration_csr = if status_failed {
                    Some(MeshTlsIdentity::prepare_csr(state_directory, node_id)?)
                } else {
                    None
                };
                Ok(PreparedMeshCa {
                    config: None,
                    registration_csr,
                    ca_fingerprint: None,
                })
            }
        };
    };

    if let Some((identity, ca_certificates)) = &existing {
        let ca_changed = identity
            .issued_by_ca()
            .as_deref()
            .is_some_and(|fingerprint| !fingerprint.eq_ignore_ascii_case(&status.fingerprint));
        let near_expiry = identity.needs_renewal(now_epoch(), RENEWAL_WINDOW);
        if !ca_changed && !near_expiry {
            let mut config = build_issued_config(identity.clone(), ca_certificates.clone())?;
            if let Err(error) = refresh_revocations(base_url, token, &mut config, now_epoch()).await
            {
                warn!(%error, "Mesh CA: revocation feed unavailable; keeping the persisted set");
            }
            info!(
                node_id,
                ca_fingerprint = %status.fingerprint,
                trust_mode = "mesh-ca",
                "Mesh CA: using the persisted CA-issued identity"
            );
            return Ok(PreparedMeshCa {
                config: Some(config),
                registration_csr: None,
                ca_fingerprint: Some(status.fingerprint),
            });
        }
        debug!(
            node_id,
            ca_changed, near_expiry, "Mesh CA: re-enrolling the QUIC identity"
        );
    }

    let csr_pem = MeshTlsIdentity::prepare_csr(state_directory, node_id)?;
    match enroll(base_url, node_id, &csr_pem, token).await {
        Ok(response) => {
            let previous_ca_not_after = parse_optional_epoch(&response.previous_ca_not_after);
            let (identity, ca_certificates) = MeshTlsIdentity::commit_issued(
                state_directory,
                node_id,
                &response.mesh_ca_certificate,
                &response.mesh_ca_chain,
                None,
                previous_ca_not_after,
            )?;
            let ca_fingerprint = identity.issued_by_ca();
            let mut config = build_issued_config(identity, ca_certificates)?;
            if let Err(error) = refresh_revocations(base_url, token, &mut config, now_epoch()).await
            {
                warn!(%error, "Mesh CA: revocation feed unavailable after enrollment");
            }
            info!(
                node_id,
                ca_fingerprint = ca_fingerprint.as_deref().unwrap_or("unknown"),
                trust_mode = "mesh-ca",
                "Mesh CA: controller-issued QUIC identity persisted"
            );
            Ok(PreparedMeshCa {
                config: Some(config),
                // Direct registration also carries the CSR, so a controller
                // that only implements the registration fields still works.
                registration_csr: Some(csr_pem),
                ca_fingerprint,
            })
        }
        Err(error) => {
            if matches!(error, MeshEnrollmentError::TokenRejected { .. }) {
                warn!(
                    node_id,
                    code = "mesh_enrollment_token_rejected",
                    %error,
                    "Mesh CA enrollment was rejected; using the persisted identity or \
                     self-signed pinning and the registration fallback"
                );
            } else {
                warn!(node_id, %error, "Mesh CA enrollment failed; keeping the previous identity");
            }
            match existing {
                Some((identity, ca_certificates)) => {
                    let ca_fingerprint = identity.issued_by_ca();
                    let mut config = build_issued_config(identity, ca_certificates)?;
                    if let Err(error) =
                        refresh_revocations(base_url, token, &mut config, now_epoch()).await
                    {
                        warn!(%error, "Mesh CA: revocation feed unavailable; keeping the persisted set");
                    }
                    Ok(PreparedMeshCa {
                        config: Some(config),
                        registration_csr: Some(csr_pem),
                        ca_fingerprint,
                    })
                }
                None => Ok(PreparedMeshCa {
                    config: None,
                    registration_csr: Some(csr_pem),
                    ca_fingerprint: None,
                }),
            }
        }
    }
}

/// Commit a certificate returned by direct registration.
///
/// Used when the pre-registration enrollment endpoint was unavailable. Returns
/// `None` when there was no usable CA response.
pub fn commit_registration(
    state_directory: &Path,
    node_id: &str,
    certificate_pem: &str,
    chain_pem: &str,
    advertised_expiry: Option<i64>,
    previous_ca_not_after: Option<i64>,
) -> Result<RotatedMeshIdentity, MeshEnrollmentError> {
    let (identity, ca_certificates) = MeshTlsIdentity::commit_issued(
        state_directory,
        node_id,
        certificate_pem,
        chain_pem,
        advertised_expiry,
        previous_ca_not_after,
    )?;
    Ok(RotatedMeshIdentity {
        ca_fingerprint: identity.issued_by_ca().unwrap_or_default(),
        expires_at: identity.expires_at().unwrap_or(0),
        identity,
        ca_certificates_der: ca_certificates,
    })
}

/// Re-enroll when the leaf is near expiry or the controller CA rotated.
///
/// Returns `None` when the current identity is still valid under the current
/// controller CA. Typed failures leave the old identity files and in-memory
/// listener untouched.
pub async fn renew_if_needed(
    base_url: &str,
    node_id: &str,
    state_directory: &Path,
    token: Option<&str>,
) -> Result<Option<RotatedMeshIdentity>, MeshEnrollmentError> {
    let Some((identity, _ca_certificates)) =
        MeshTlsIdentity::load_issued(state_directory, node_id)?
    else {
        return Ok(None);
    };
    let near_expiry = identity.needs_renewal(now_epoch(), RENEWAL_WINDOW);
    let ca_changed = match fetch_ca_status(base_url, token).await {
        Ok(Some(status)) => identity
            .issued_by_ca()
            .as_deref()
            .is_some_and(|fingerprint| !fingerprint.eq_ignore_ascii_case(&status.fingerprint)),
        Ok(None) => false,
        Err(error) => {
            warn!(%error, "Mesh CA rotation check failed; keeping the current identity");
            false
        }
    };
    if !near_expiry && !ca_changed {
        return Ok(None);
    }
    debug!(node_id, near_expiry, ca_changed, "Mesh CA: re-enrolling");
    let csr_pem = MeshTlsIdentity::prepare_csr(state_directory, node_id)?;
    let response = enroll(base_url, node_id, &csr_pem, token).await?;
    let rotated = commit_registration(
        state_directory,
        node_id,
        &response.mesh_ca_certificate,
        &response.mesh_ca_chain,
        response.mesh_ca_expires_at.trim().parse::<i64>().ok(),
        parse_optional_epoch(&response.previous_ca_not_after),
    )?;
    info!(
        node_id,
        fingerprint = %rotated.identity.fingerprint(),
        ca_fingerprint = %rotated.ca_fingerprint,
        near_expiry,
        ca_changed,
        "Mesh CA: QUIC identity renewed"
    );
    Ok(Some(rotated))
}

/// Convert a persisted CA trust policy into a config extension (tests/tools).
pub fn trust_config(ca_certificates_der: Vec<Vec<u8>>) -> MeshQuicTrustConfig {
    let mut iter = ca_certificates_der.into_iter();
    MeshQuicTrustConfig {
        ca_certificate: iter.next(),
        additional_ca_certificates: iter.collect(),
        ..MeshQuicTrustConfig::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> std::path::PathBuf {
        let directory = std::env::temp_dir().join(format!(
            "ozma-mesh-enrollment-{tag}-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&directory).unwrap();
        directory
    }

    #[tokio::test]
    async fn unreachable_controller_keeps_self_signed_mode_and_retains_a_csr() {
        let directory = temp_dir("unreachable");
        let prepared = prepare("http://127.0.0.1:1", "node-a", &directory, None)
            .await
            .expect("prepare falls back");
        assert!(prepared.config.is_none());
        assert!(prepared.ca_fingerprint.is_none());
        assert!(prepared
            .registration_csr
            .as_deref()
            .is_some_and(|csr| csr.contains("BEGIN CERTIFICATE REQUEST")));
        assert!(directory.join(ozma_mesh::MESH_QUIC_CSR_FILE).is_file());
        assert!(directory.join(ozma_mesh::MESH_QUIC_NEXT_KEY_FILE).is_file());
        let _ = std::fs::remove_dir_all(directory);
    }

    #[tokio::test]
    async fn renewal_without_a_persisted_identity_is_a_noop() {
        let directory = temp_dir("noop");
        assert!(
            renew_if_needed("http://127.0.0.1:1", "node-a", &directory, None)
                .await
                .expect("no identity is not an error")
                .is_none()
        );
        let _ = std::fs::remove_dir_all(directory);
    }

    #[test]
    fn token_resolution_prefers_explicit_then_environment_then_file() {
        assert_eq!(
            resolve_token(Some("explicit"), Some("env"), Some("file")),
            Some("explicit".to_owned())
        );
        assert_eq!(
            resolve_token(None, Some("env"), Some("file")),
            Some("env".to_owned())
        );
        assert_eq!(
            resolve_token(None, None, Some("file")),
            Some("file".to_owned())
        );
        assert_eq!(
            resolve_token(None, Some("  "), Some("file")),
            Some("file".to_owned())
        );
        assert_eq!(resolve_token(None, None, None), None);
    }

    #[test]
    fn token_file_is_private() {
        let directory = temp_dir("token-mode");
        store_token(&directory, "secret").expect("store token");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = std::fs::metadata(directory.join(MESH_ENROLLMENT_TOKEN_FILE))
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(mode, 0o600);
        }
        let _ = std::fs::remove_dir_all(directory);
    }

    #[tokio::test]
    async fn enrollment_sends_the_bearer_token_and_fails_typed_on_401() {
        use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind");
        let address = listener.local_addr().expect("addr");
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.expect("accept");
            let mut request = vec![0u8; 4096];
            let read = socket.read(&mut request).await.expect("read");
            let request = String::from_utf8_lossy(&request[..read]).to_string();
            socket
                .write_all(
                    b"HTTP/1.1 401 Unauthorized\r\ncontent-length: 0\r\nconnection: close\r\n\r\n",
                )
                .await
                .expect("write");
            request
        });
        let error = fetch_ca_status(&format!("http://{address}"), Some("node-token"))
            .await
            .expect_err("401 is typed");
        assert!(matches!(
            error,
            MeshEnrollmentError::TokenRejected { status: 401 }
        ));
        let request = server.await.expect("server");
        assert!(request
            .to_ascii_lowercase()
            .contains("authorization: bearer node-token"));
    }

    #[tokio::test]
    async fn missing_token_still_falls_back_without_leaking_a_token() {
        let error = fetch_ca_status("http://127.0.0.1:1", None)
            .await
            .expect_err("unreachable");
        assert!(matches!(error, MeshEnrollmentError::Request(_)));
        assert!(!format!("{error}").contains("Bearer"));
    }
}
