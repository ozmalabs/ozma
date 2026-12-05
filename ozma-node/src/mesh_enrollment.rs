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
    QuicTunnelConfig, RevocationFeed, RevocationFeedSet, RevocationState,
};

/// Leaf renewal threshold: seven days before expiry.
pub const RENEWAL_WINDOW: Duration = Duration::from_secs(7 * 24 * 60 * 60);
/// Persisted per-node bearer token used for revocation feed/TURN requests.
///
/// This token authenticates requests but never authorises a certificate
/// signature; see [`load_enrollment_token`] for the separate one-time token.
pub const MESH_ENROLLMENT_TOKEN_FILE: &str = "mesh-enrollment.token";
const MAX_ERROR_BODY: usize = 8 * 1024;

/// Typed mesh CA enrollment failures.
#[derive(Debug, Error)]
pub enum MeshEnrollmentError {
    #[error("mesh CA request failed: {0}")]
    Request(String),
    #[error("controller rejected mesh CA enrollment ({status}): {body}")]
    Rejected { status: u16, body: String },
    #[error("mesh authentication token was rejected ({status}); enrollment needs a fresh one-time token, feed/TURN needs a valid node bearer token")]
    TokenRejected { status: u16 },
    #[error("no one-time mesh enrollment token is configured; certificate issuance is disabled (set --mesh-enrollment-token or --mesh-enrollment-token-file)")]
    EnrollmentTokenMissing,
    #[error("mesh enrollment token file is invalid: {0}")]
    EnrollmentTokenFile(String),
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
    pub previous_ca_not_after: Option<i64>,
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
/// then the persisted token written by registration. Used only for feed/TURN
/// and other authenticated reads, never for certificate issuance.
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

/// Persist the persistent node bearer token returned by registration (`0600`).
///
/// This token authenticates feed/TURN requests only. It does not authorise a
/// certificate signature; the one-time enrollment token is supplied by the
/// operator via [`load_enrollment_token`].
pub fn store_token(state_directory: &Path, token: &str) -> std::io::Result<()> {
    token_file_write(state_directory, token.trim())
}

/// Resolve the operator-provisioned one-time enrollment token.
///
/// The token is bound by the controller to this node id and the CSR public key.
/// It is distinct from the persistent node bearer token and is consumed by the
/// first successful certificate issuance. `--mesh-enrollment-token` wins over
/// the file. The file must be a regular `0600` file (no symlink, group/other
/// access) so a token cannot be silently shared or replaced.
pub fn load_enrollment_token(
    explicit: Option<&str>,
    token_file: Option<&Path>,
) -> Result<Option<String>, MeshEnrollmentError> {
    if let Some(token) = explicit.map(str::trim).filter(|token| !token.is_empty()) {
        return Ok(Some(token.to_owned()));
    }
    let Some(path) = token_file else {
        return Ok(None);
    };
    let metadata = std::fs::symlink_metadata(path).map_err(|error| {
        MeshEnrollmentError::EnrollmentTokenFile(format!("read {}: {error}", path.display()))
    })?;
    if !metadata.file_type().is_file() {
        return Err(MeshEnrollmentError::EnrollmentTokenFile(format!(
            "{} is not a regular file",
            path.display()
        )));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = metadata.permissions().mode() & 0o777;
        if mode & 0o077 != 0 {
            return Err(MeshEnrollmentError::EnrollmentTokenFile(format!(
                "{} must be mode 0600, found {mode:o}",
                path.display()
            )));
        }
    }
    let token = std::fs::read_to_string(path).map_err(|error| {
        MeshEnrollmentError::EnrollmentTokenFile(format!("read {}: {error}", path.display()))
    })?;
    let token = token.trim();
    if token.is_empty() {
        return Err(MeshEnrollmentError::EnrollmentTokenFile(format!(
            "{} is empty",
            path.display()
        )));
    }
    Ok(Some(token.to_owned()))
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

/// Submit one CSR to the controller using a one-time enrollment token.
///
/// The persistent node bearer token must never be used here: it authorises
/// feed/TURN reads but not certificate issuance. A missing one-time token is a
/// typed error before any network request.
async fn enroll(
    base_url: &str,
    node_id: &str,
    csr_pem: &str,
    enrollment_token: Option<&str>,
) -> Result<EnrollmentResponse, MeshEnrollmentError> {
    let enrollment_token = enrollment_token
        .map(str::trim)
        .filter(|token| !token.is_empty())
        .ok_or(MeshEnrollmentError::EnrollmentTokenMissing)?;
    let url = format!("{}/api/v1/mesh/ca/enroll", base_url.trim_end_matches('/'));
    let client = Client::builder()
        .timeout(Duration::from_secs(10))
        .build()
        .map_err(|error| MeshEnrollmentError::Request(error.to_string()))?;
    let response = apply_auth(client.post(&url), Some(enrollment_token))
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
    previous_ca_not_after: Option<i64>,
) -> Result<MeshQuicConfig, MeshEnrollmentError> {
    Ok(MeshQuicConfig::from_issued_chain_with_deadline(
        identity,
        ca_certificates_der,
        previous_ca_not_after,
        ozma_mesh::mesh_quic_bind_addr_from_env()?,
        QuicTunnelConfig::default(),
        MeshRelayConfig::from_env()?,
    )?)
}

/// Fetch, verify and apply the signed revocation feed.
///
/// The feed is verified against every trusted CA in `config`, merged (never
/// replacing entries from another issuer), checked against the persisted
/// anti-rollback state, and only then recorded. A stale, replayed or invalid
/// feed is a typed error and never clears the revocations already in `config`.
/// A controller without a CA (404) is not an error.
pub async fn refresh_revocations(
    base_url: &str,
    token: Option<&str>,
    config: &mut MeshQuicConfig,
    state_directory: &Path,
    now_epoch: i64,
) -> Result<bool, MeshEnrollmentError> {
    let mut ca_certificates = Vec::new();
    if let Some(ca) = config.ca_certificate.clone() {
        ca_certificates.push(ca);
    }
    ca_certificates.extend(config.additional_ca_certificates.iter().cloned());
    if ca_certificates.is_empty() {
        return Ok(false);
    }
    let Some(feed) = fetch_revocation_feed_set(base_url, token, &ca_certificates).await? else {
        return Ok(false);
    };
    let state_path = state_directory.join(ozma_mesh::REVOCATION_STATE_FILE);
    let mut state = RevocationState::load(&state_path)?;
    state.validate(&feed, now_epoch)?;
    let changed = feed.merge_into_config(config, now_epoch)?;
    state.record(&feed);
    state.save(&state_path)?;
    Ok(changed)
}

/// Fetch the feed document and verify it against every trusted CA.
pub async fn fetch_revocation_feed_set(
    base_url: &str,
    token: Option<&str>,
    ca_certificates_der: &[Vec<u8>],
) -> Result<Option<RevocationFeedSet>, MeshEnrollmentError> {
    let Some(body) = fetch_revocation_feed_body(base_url, token).await? else {
        return Ok(None);
    };
    RevocationFeedSet::verify(&body, ca_certificates_der)
        .map(Some)
        .map_err(MeshEnrollmentError::Identity)
}

/// Fetch and verify the signed feed against one trusted CA certificate.
pub async fn fetch_revocation_feed(
    base_url: &str,
    token: Option<&str>,
    ca_certificate_der: &[u8],
) -> Result<Option<RevocationFeed>, MeshEnrollmentError> {
    let Some(body) = fetch_revocation_feed_body(base_url, token).await? else {
        return Ok(None);
    };
    RevocationFeed::verify(&body, ca_certificate_der)
        .map(Some)
        .map_err(MeshEnrollmentError::Identity)
}

async fn fetch_revocation_feed_body(
    base_url: &str,
    token: Option<&str>,
) -> Result<Option<Vec<u8>>, MeshEnrollmentError> {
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
    Ok(Some(body.to_vec()))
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
/// - no one-time enrollment token: never generate a CSR or call the issuance
///   endpoint; use a persisted issued identity or self-signed pinning and log
///   `mesh.enrollment-token-missing`;
/// - no controller CA and no persisted identity: `config = None` (self-signed);
/// - a persisted identity still valid under the same CA: reuse without a
///   network enrollment;
/// - near expiry or a rotated CA: generate a CSR and re-enroll with the
///   one-time token;
/// - enrollment failure with a persisted identity: keep that identity and
///   return the CSR for the direct-registration fallback (registration also
///   carries the one-time token).
///
/// The persistent `node_token` is used only for the CA status and revocation
/// feed; it is never sent to the enrollment endpoint.
pub async fn prepare(
    base_url: &str,
    node_id: &str,
    state_directory: &Path,
    node_token: Option<&str>,
    enrollment_token: Option<&str>,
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
    let enrollment_token = enrollment_token
        .map(str::trim)
        .filter(|token| !token.is_empty());

    // Without an operator-provisioned one-time token there is no authority to
    // request a certificate. Never fall back to an unauthenticated CSR.
    let Some(enrollment_token) = enrollment_token else {
        warn!(
            node_id,
            code = "mesh_enrollment_token_missing",
            "Mesh CA: no one-time enrollment token configured; certificate issuance is \
             disabled and the persisted identity (or explicit self-signed pinning) is used. \
             Provision a fresh token for rotation/re-enrollment."
        );
        return persisted_or_pinned(existing, base_url, node_token, state_directory).await;
    };

    let mut status_failed = false;
    let status = match fetch_ca_status(base_url, node_token).await {
        Ok(status) => status,
        Err(error) => {
            if matches!(error, MeshEnrollmentError::TokenRejected { .. }) {
                warn!(
                    node_id,
                    code = "mesh_node_token_rejected",
                    %error,
                    "Mesh CA status was rejected; falling back to a persisted identity \
                     or self-signed pinning. The node bearer token authenticates feed/TURN \
                     only and cannot authorise issuance"
                );
            } else {
                warn!(%error, "Mesh CA status unavailable; using the persisted identity");
            }
            status_failed = true;
            None
        }
    };

    let Some(status) = status else {
        if status_failed {
            // Registration may still reach the controller; keep a CSR so the
            // registration body can carry both the CSR and the one-time token.
            let csr = MeshTlsIdentity::prepare_csr(state_directory, node_id)?;
            return fallback(existing, base_url, node_token, state_directory, Some(csr)).await;
        }
        return persisted_or_pinned(existing, base_url, node_token, state_directory).await;
    };

    if let Some((identity, ca_certificates)) = &existing {
        let ca_changed = identity
            .issued_by_ca()
            .as_deref()
            .is_some_and(|fingerprint| !fingerprint.eq_ignore_ascii_case(&status.fingerprint));
        let near_expiry = identity.needs_renewal(now_epoch(), RENEWAL_WINDOW);
        if !ca_changed && !near_expiry {
            let mut config = build_issued_config(
                identity.clone(),
                ca_certificates.clone(),
                identity.previous_ca_not_after(),
            )?;
            if let Err(error) = refresh_revocations(
                base_url,
                node_token,
                &mut config,
                state_directory,
                now_epoch(),
            )
            .await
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
    match enroll(base_url, node_id, &csr_pem, Some(enrollment_token)).await {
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
            let mut config = build_issued_config(identity, ca_certificates, previous_ca_not_after)?;
            if let Err(error) = refresh_revocations(
                base_url,
                node_token,
                &mut config,
                state_directory,
                now_epoch(),
            )
            .await
            {
                warn!(%error, "Mesh CA: revocation feed unavailable after enrollment");
            }
            info!(
                node_id,
                ca_fingerprint = ca_fingerprint.as_deref().unwrap_or("unknown"),
                trust_mode = "mesh-ca",
                "Mesh CA: controller-issued QUIC identity persisted (one-time token consumed)"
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
                    "Mesh CA enrollment was rejected; the one-time token may be expired or \
                     already consumed. Using the persisted identity or self-signed pinning \
                     and the registration fallback with the same token"
                );
            } else {
                warn!(node_id, %error, "Mesh CA enrollment failed; keeping the previous identity");
            }
            fallback(
                existing,
                base_url,
                node_token,
                state_directory,
                Some(csr_pem),
            )
            .await
        }
    }
}

/// Build the configuration from an existing identity, or report self-signed
/// pinning. No CSR is created and no issuance request is made.
async fn persisted_or_pinned(
    existing: Option<(MeshTlsIdentity, Vec<Vec<u8>>)>,
    base_url: &str,
    node_token: Option<&str>,
    state_directory: &Path,
) -> Result<PreparedMeshCa, MeshEnrollmentError> {
    match existing {
        Some((identity, ca_certificates)) => {
            let ca_fingerprint = identity.issued_by_ca();
            let mut config = build_issued_config(
                identity.clone(),
                ca_certificates,
                identity.previous_ca_not_after(),
            )?;
            if let Err(error) = refresh_revocations(
                base_url,
                node_token,
                &mut config,
                state_directory,
                now_epoch(),
            )
            .await
            {
                debug!(%error, "Mesh CA: revocation feed unavailable; keeping the persisted set");
            }
            info!(
                identity = identity.fingerprint(),
                ca_fingerprint = ca_fingerprint.as_deref().unwrap_or("unknown"),
                trust_mode = "mesh-ca",
                "Mesh CA: using the persisted issued identity"
            );
            Ok(PreparedMeshCa {
                config: Some(config),
                registration_csr: None,
                ca_fingerprint,
            })
        }
        None => {
            info!(
                trust_mode = "self-signed-pin",
                "Mesh CA: no persisted issued identity; keeping self-signed pinning"
            );
            Ok(PreparedMeshCa {
                config: None,
                registration_csr: None,
                ca_fingerprint: None,
            })
        }
    }
}

/// Keep a persisted identity after a failed enrollment, or leave the node in
/// self-signed pin mode. The CSR is returned for the registration fallback.
async fn fallback(
    existing: Option<(MeshTlsIdentity, Vec<Vec<u8>>)>,
    base_url: &str,
    node_token: Option<&str>,
    state_directory: &Path,
    registration_csr: Option<String>,
) -> Result<PreparedMeshCa, MeshEnrollmentError> {
    match existing {
        Some((identity, ca_certificates)) => {
            let ca_fingerprint = identity.issued_by_ca();
            let mut config = build_issued_config(
                identity.clone(),
                ca_certificates,
                identity.previous_ca_not_after(),
            )?;
            if let Err(error) = refresh_revocations(
                base_url,
                node_token,
                &mut config,
                state_directory,
                now_epoch(),
            )
            .await
            {
                debug!(%error, "Mesh CA: revocation feed unavailable; keeping the persisted set");
            }
            Ok(PreparedMeshCa {
                config: Some(config),
                registration_csr,
                ca_fingerprint,
            })
        }
        None => Ok(PreparedMeshCa {
            config: None,
            registration_csr,
            ca_fingerprint: None,
        }),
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
        previous_ca_not_after: identity.previous_ca_not_after(),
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
    node_token: Option<&str>,
    enrollment_token: Option<&str>,
) -> Result<Option<RotatedMeshIdentity>, MeshEnrollmentError> {
    let Some(enrollment_token) = enrollment_token
        .map(str::trim)
        .filter(|token| !token.is_empty())
    else {
        warn!(
            node_id,
            code = "mesh_enrollment_token_missing",
            "Mesh CA: renewal skipped because no fresh one-time enrollment token is \
             configured; rotation requires a new token provisioned by an operator"
        );
        return Ok(None);
    };
    let Some((identity, _ca_certificates)) =
        MeshTlsIdentity::load_issued(state_directory, node_id)?
    else {
        return Ok(None);
    };
    let near_expiry = identity.needs_renewal(now_epoch(), RENEWAL_WINDOW);
    let ca_changed = match fetch_ca_status(base_url, node_token).await {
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
    let response = enroll(base_url, node_id, &csr_pem, Some(enrollment_token)).await?;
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
    async fn without_a_one_time_token_prepare_never_creates_a_csr() {
        let directory = temp_dir("no-token");
        let prepared = prepare("http://127.0.0.1:1", "node-a", &directory, None, None)
            .await
            .expect("prepare falls back");
        assert!(prepared.config.is_none());
        assert!(prepared.ca_fingerprint.is_none());
        assert!(prepared.registration_csr.is_none());
        assert!(!directory.join(ozma_mesh::MESH_QUIC_CSR_FILE).exists());
        assert!(!directory.join(ozma_mesh::MESH_QUIC_NEXT_KEY_FILE).exists());
        let _ = std::fs::remove_dir_all(directory);
    }

    #[tokio::test]
    async fn renewal_without_a_persisted_identity_is_a_noop() {
        let directory = temp_dir("noop");
        assert!(renew_if_needed(
            "http://127.0.0.1:1",
            "node-a",
            &directory,
            None,
            Some("one-time")
        )
        .await
        .expect("no identity is not an error")
        .is_none());
        let _ = std::fs::remove_dir_all(directory);
    }

    #[tokio::test]
    async fn renewal_without_a_one_time_token_is_skipped() {
        let directory = temp_dir("no-renew-token");
        assert!(
            renew_if_needed("http://127.0.0.1:1", "node-a", &directory, None, None)
                .await
                .expect("no token is a clean skip")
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
    async fn enrollment_uses_the_one_time_token_not_the_node_bearer() {
        use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind");
        let address = listener.local_addr().expect("addr");
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.expect("accept");
            let mut request = vec![0u8; 8192];
            let read = socket.read(&mut request).await.expect("read");
            let request = String::from_utf8_lossy(&request[..read]).to_string();
            let body = r#"{"mesh_ca_certificate":"cert","mesh_ca_chain":"chain"}"#;
            socket
                .write_all(
                    format!(
                        "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    )
                    .as_bytes(),
                )
                .await
                .expect("write");
            request
        });
        let response = enroll(
            &format!("http://{address}"),
            "node-a",
            "-----BEGIN CERTIFICATE REQUEST-----\nMIIB\n-----END CERTIFICATE REQUEST-----",
            Some("one-time-token"),
        )
        .await
        .expect("signed response parsed");
        assert_eq!(response.mesh_ca_certificate, "cert");
        let request = server.await.expect("server");
        let lower = request.to_ascii_lowercase();
        assert!(
            lower.contains("authorization: bearer one-time-token"),
            "{request}"
        );
        assert!(!lower.contains("authorization: bearer node-bearer"));
        assert!(request.contains("node-a"));
    }

    #[tokio::test]
    async fn missing_one_time_token_is_rejected_before_the_network() {
        let error = enroll("http://127.0.0.1:1", "node-a", "csr", None)
            .await
            .expect_err("missing token must fail closed");
        assert!(matches!(error, MeshEnrollmentError::EnrollmentTokenMissing));
    }

    #[test]
    fn one_time_token_file_must_be_private_and_regular() {
        let directory = temp_dir("one-time-file");
        let path = directory.join("enrollment-token");
        std::fs::write(&path, "secret\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
            assert!(load_enrollment_token(None, Some(&path)).is_err());
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        }
        assert_eq!(
            load_enrollment_token(None, Some(&path)).unwrap().as_deref(),
            Some("secret")
        );
        assert_eq!(
            load_enrollment_token(Some("explicit"), Some(&path))
                .unwrap()
                .as_deref(),
            Some("explicit")
        );
        let _ = std::fs::remove_dir_all(directory);
    }

    #[tokio::test]
    async fn persisted_identity_is_used_without_a_one_time_token() {
        let directory = temp_dir("persisted");
        let ca = ozma_mesh::MeshCa::generate().expect("CA");
        let identity =
            MeshTlsIdentity::load_or_create_issued(&directory, "node-a", &ca).expect("identity");
        let prepared = prepare("http://127.0.0.1:1", "node-a", &directory, None, None)
            .await
            .expect("persisted identity loads");
        let config = prepared.config.as_ref().expect("mesh-ca config");
        assert_eq!(config.identity.fingerprint(), identity.fingerprint());
        assert_eq!(
            prepared.ca_fingerprint.as_deref(),
            Some(ca.fingerprint().as_str())
        );
        assert!(prepared.registration_csr.is_none());
        let _ = std::fs::remove_dir_all(directory);
    }
}
