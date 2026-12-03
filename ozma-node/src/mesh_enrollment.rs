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
    QuicTunnelConfig,
};

/// Leaf renewal threshold: seven days before expiry.
pub const RENEWAL_WINDOW: Duration = Duration::from_secs(7 * 24 * 60 * 60);
const MAX_ERROR_BODY: usize = 8 * 1024;

/// Typed mesh CA enrollment failures.
#[derive(Debug, Error)]
pub enum MeshEnrollmentError {
    #[error("mesh CA request failed: {0}")]
    Request(String),
    #[error("controller rejected mesh CA enrollment ({status}): {body}")]
    Rejected { status: u16, body: String },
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
    pub ca_certificate_der: Vec<u8>,
    pub ca_fingerprint: String,
    pub expires_at: i64,
}

fn now_epoch() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| i64::try_from(duration.as_secs()).unwrap_or(i64::MAX))
        .unwrap_or(0)
}

/// Fetch the public CA status, or `None` when the controller has no CA.
pub async fn fetch_ca_status(
    base_url: &str,
) -> Result<Option<ControllerCaStatus>, MeshEnrollmentError> {
    let url = format!("{}/api/v1/mesh/ca", base_url.trim_end_matches('/'));
    let client = Client::builder()
        .timeout(Duration::from_secs(5))
        .build()
        .map_err(|error| MeshEnrollmentError::Request(error.to_string()))?;
    let response = client
        .get(&url)
        .send()
        .await
        .map_err(|error| MeshEnrollmentError::Request(error.to_string()))?;
    if response.status() == reqwest::StatusCode::NOT_FOUND {
        return Ok(None);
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
) -> Result<EnrollmentResponse, MeshEnrollmentError> {
    let url = format!("{}/api/v1/mesh/ca/enroll", base_url.trim_end_matches('/'));
    let client = Client::builder()
        .timeout(Duration::from_secs(10))
        .build()
        .map_err(|error| MeshEnrollmentError::Request(error.to_string()))?;
    let response = client
        .post(&url)
        .json(&serde_json::json!({ "node_id": node_id, "csr": csr_pem }))
        .send()
        .await
        .map_err(|error| MeshEnrollmentError::Request(error.to_string()))?;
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
    ca_certificate_der: Vec<u8>,
) -> Result<MeshQuicConfig, MeshEnrollmentError> {
    Ok(MeshQuicConfig::from_issued(
        identity,
        ca_certificate_der,
        ozma_mesh::mesh_quic_bind_addr_from_env()?,
        QuicTunnelConfig::default(),
        MeshRelayConfig::from_env()?,
    )?)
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
) -> Result<PreparedMeshCa, MeshEnrollmentError> {
    let existing = MeshTlsIdentity::load_issued(state_directory, node_id)?;
    let mut status_failed = false;
    let status = match fetch_ca_status(base_url).await {
        Ok(status) => status,
        Err(error) => {
            warn!(%error, "Mesh CA status unavailable; using the persisted identity");
            status_failed = true;
            None
        }
    };

    let Some(status) = status else {
        return match existing {
            Some((identity, ca_certificate)) => {
                let ca_fingerprint = identity.issued_by_ca();
                info!(
                    node_id,
                    trust_mode = "mesh-ca",
                    ca_fingerprint = ca_fingerprint.as_deref().unwrap_or("unknown"),
                    "Mesh CA: controller has no CA; using the persisted issued identity"
                );
                Ok(PreparedMeshCa {
                    config: Some(build_issued_config(identity, ca_certificate)?),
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

    if let Some((identity, ca_certificate)) = &existing {
        let ca_changed = identity
            .issued_by_ca()
            .as_deref()
            .is_some_and(|fingerprint| !fingerprint.eq_ignore_ascii_case(&status.fingerprint));
        let near_expiry = identity.needs_renewal(now_epoch(), RENEWAL_WINDOW);
        if !ca_changed && !near_expiry {
            info!(
                node_id,
                ca_fingerprint = %status.fingerprint,
                trust_mode = "mesh-ca",
                "Mesh CA: using the persisted CA-issued identity"
            );
            return Ok(PreparedMeshCa {
                config: Some(build_issued_config(
                    identity.clone(),
                    ca_certificate.clone(),
                )?),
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
    match enroll(base_url, node_id, &csr_pem).await {
        Ok(response) => {
            let (identity, ca_certificate) = MeshTlsIdentity::commit_issued(
                state_directory,
                node_id,
                &response.mesh_ca_certificate,
                &response.mesh_ca_chain,
                None,
            )?;
            let ca_fingerprint = identity.issued_by_ca();
            info!(
                node_id,
                ca_fingerprint = ca_fingerprint.as_deref().unwrap_or("unknown"),
                trust_mode = "mesh-ca",
                "Mesh CA: controller-issued QUIC identity persisted"
            );
            Ok(PreparedMeshCa {
                config: Some(build_issued_config(identity, ca_certificate)?),
                // Direct registration also carries the CSR, so a controller
                // that only implements the registration fields still works.
                registration_csr: Some(csr_pem),
                ca_fingerprint,
            })
        }
        Err(error) => {
            warn!(node_id, %error, "Mesh CA enrollment failed; keeping the previous identity");
            match existing {
                Some((identity, ca_certificate)) => {
                    let ca_fingerprint = identity.issued_by_ca();
                    Ok(PreparedMeshCa {
                        config: Some(build_issued_config(identity, ca_certificate)?),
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
) -> Result<RotatedMeshIdentity, MeshEnrollmentError> {
    let (identity, ca_certificate) = MeshTlsIdentity::commit_issued(
        state_directory,
        node_id,
        certificate_pem,
        chain_pem,
        advertised_expiry,
    )?;
    Ok(RotatedMeshIdentity {
        ca_fingerprint: identity.issued_by_ca().unwrap_or_default(),
        expires_at: identity.expires_at().unwrap_or(0),
        identity,
        ca_certificate_der: ca_certificate,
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
) -> Result<Option<RotatedMeshIdentity>, MeshEnrollmentError> {
    let Some((identity, _ca_certificate)) = MeshTlsIdentity::load_issued(state_directory, node_id)?
    else {
        return Ok(None);
    };
    let near_expiry = identity.needs_renewal(now_epoch(), RENEWAL_WINDOW);
    let ca_changed = match fetch_ca_status(base_url).await {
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
    let response = enroll(base_url, node_id, &csr_pem).await?;
    let rotated = commit_registration(
        state_directory,
        node_id,
        &response.mesh_ca_certificate,
        &response.mesh_ca_chain,
        response.mesh_ca_expires_at.trim().parse::<i64>().ok(),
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
pub fn trust_config(ca_certificate_der: Vec<u8>) -> MeshQuicTrustConfig {
    MeshQuicTrustConfig {
        ca_certificate: Some(ca_certificate_der),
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
        let prepared = prepare("http://127.0.0.1:1", "node-a", &directory)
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
        assert!(renew_if_needed("http://127.0.0.1:1", "node-a", &directory)
            .await
            .expect("no identity is not an error")
            .is_none());
        let _ = std::fs::remove_dir_all(directory);
    }
}
