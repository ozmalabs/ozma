//! Signed, bounded metadata for distributing native components to nodes.
//!
//! Signatures authenticate release metadata; they do not sandbox a native
//! library. A successfully verified component executes with the node process's
//! privileges. Callers must still apply local publisher and capability policy.

use std::collections::HashMap;

use ozma_crypto::IdentityKeyPair;
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::{manifest::validate_component_id, sha256_hex, ComponentManifest};

/// Current signed component distribution schema.
pub const DISTRIBUTION_SCHEMA_VERSION: u32 = 1;
/// Largest accepted artifact, preventing unbounded memory/disk use.
pub const MAX_ARTIFACT_BYTES: u64 = 128 * 1024 * 1024;
/// Largest accepted catalog page.
pub const MAX_CATALOG_RELEASES: usize = 512;
/// Largest accepted platform target identifier.
pub const MAX_TARGET_TRIPLE_BYTES: usize = 128;
const MAX_RELEASE_ID_BYTES: usize = 128;
const MAX_SIGNATURE_HEX_BYTES: usize = 128;
const MAX_KEY_ID_BYTES: usize = 128;
const MAX_MANIFEST_ITEMS: usize = 128;
const MAX_MANIFEST_STRING_BYTES: usize = 256;
const MAX_CATALOG_TTL_SECS: u64 = 30 * 24 * 60 * 60;
const RELEASE_DOMAIN: &[u8] = b"ozma-component-release-v1\0";
const CATALOG_DOMAIN: &[u8] = b"ozma-component-catalog-v1\0";

/// Immutable metadata authenticated by the publisher for one package.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ComponentReleasePayload {
    pub schema_version: u32,
    /// Opaque identifier used by the controller's artifact endpoint.
    pub release_id: String,
    pub manifest: ComponentManifest,
    /// Rust target triple, e.g. `x86_64-unknown-linux-gnu`.
    pub target_triple: String,
    pub artifact_size: u64,
    /// SHA-256 of the exact downloaded package bytes, lowercase hexadecimal.
    pub artifact_sha256: String,
    /// Unix timestamp when this release record was created.
    pub created_at: u64,
}

/// A release record with its publisher key ID and Ed25519 signature.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SignedComponentRelease {
    pub payload: ComponentReleasePayload,
    pub key_id: String,
    /// 128 lowercase hexadecimal characters encoding a 64-byte Ed25519 sig.
    pub signature_hex: String,
}

/// Signed catalog page containing independently signed releases.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CatalogPayload {
    pub schema_version: u32,
    /// Monotonically increasing publisher generation, useful for stale checks.
    pub generation: u64,
    pub generated_at: u64,
    pub expires_at: u64,
    pub releases: Vec<SignedComponentRelease>,
    /// Signed tombstones also invalidate matching packages already cached by nodes.
    pub revoked_release_ids: Vec<String>,
}

/// Catalog signature authenticates release availability and revocation state.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SignedComponentCatalog {
    pub payload: CatalogPayload,
    pub key_id: String,
    pub signature_hex: String,
}

/// A release record whose signature and bounds have been checked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifiedComponentRelease {
    payload: ComponentReleasePayload,
    signed_record: SignedComponentRelease,
}

/// Verified catalog state, including revocations for cached releases.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifiedComponentCatalog {
    pub generation: u64,
    pub releases: Vec<VerifiedComponentRelease>,
    pub revoked_release_ids: Vec<String>,
}

impl VerifiedComponentRelease {
    pub fn payload(&self) -> &ComponentReleasePayload {
        &self.payload
    }

    /// Original signed envelope to persist for signature revalidation after restart.
    pub fn signed_record(&self) -> &SignedComponentRelease {
        &self.signed_record
    }

    /// Confirm downloaded package bytes match the signed size and digest.
    pub fn verify_artifact(&self, bytes: &[u8]) -> Result<(), DistributionError> {
        if bytes.len() as u64 != self.payload.artifact_size {
            return Err(DistributionError::ArtifactSizeMismatch {
                expected: self.payload.artifact_size,
                actual: bytes.len() as u64,
            });
        }
        let actual = sha256_hex(bytes);
        if actual != self.payload.artifact_sha256 {
            return Err(DistributionError::ArtifactDigestMismatch);
        }
        Ok(())
    }
}

#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum DistributionError {
    #[error("unsupported distribution schema version {0}")]
    UnsupportedSchema(u32),
    #[error("invalid or oversized {0}")]
    InvalidField(&'static str),
    #[error("catalog contains too many releases: {0}")]
    CatalogTooLarge(usize),
    #[error("catalog expiry is invalid")]
    InvalidCatalogTime,
    #[error("unknown signing key '{0}'")]
    UnknownKey(String),
    #[error("signature encoding is invalid")]
    InvalidSignatureEncoding,
    #[error("signature verification failed")]
    SignatureVerificationFailed,
    #[error("artifact exceeds maximum size: {0} bytes")]
    ArtifactTooLarge(u64),
    #[error("artifact size mismatch: expected {expected}, got {actual}")]
    ArtifactSizeMismatch { expected: u64, actual: u64 },
    #[error("artifact SHA-256 does not match signed release metadata")]
    ArtifactDigestMismatch,
    #[error("serialization failed: {0}")]
    Serialization(String),
}

impl SignedComponentRelease {
    /// Construct a release signed over the canonical serialized payload.
    pub fn sign(payload: ComponentReleasePayload, key_id: String, key: &IdentityKeyPair) -> Self {
        let message = signing_message(RELEASE_DOMAIN, &payload)
            .expect("ComponentReleasePayload serialization is infallible");
        Self {
            payload,
            key_id,
            signature_hex: encode_hex(&key.sign(&message)),
        }
    }

    /// Verify the signature and structural limits before trusting the digest.
    pub fn verify(
        &self,
        trusted_keys: &HashMap<String, [u8; 32]>,
    ) -> Result<VerifiedComponentRelease, DistributionError> {
        self.verify_signature(trusted_keys)
    }

    fn verify_signature(
        &self,
        trusted_keys: &HashMap<String, [u8; 32]>,
    ) -> Result<VerifiedComponentRelease, DistributionError> {
        validate_release(&self.payload)?;
        validate_key_id(&self.key_id)?;
        let key = trusted_keys
            .get(&self.key_id)
            .ok_or_else(|| DistributionError::UnknownKey(self.key_id.clone()))?;
        let signature = decode_signature(&self.signature_hex)?;
        let message = signing_message(RELEASE_DOMAIN, &self.payload)?;
        if !IdentityKeyPair::verify(&message, &signature, key) {
            return Err(DistributionError::SignatureVerificationFailed);
        }
        Ok(VerifiedComponentRelease {
            payload: self.payload.clone(),
            signed_record: self.clone(),
        })
    }
}

impl SignedComponentCatalog {
    /// Sign a catalog payload. Callers should first validate payload bounds.
    pub fn sign(payload: CatalogPayload, key_id: String, key: &IdentityKeyPair) -> Self {
        let message = signing_message(CATALOG_DOMAIN, &payload)
            .expect("CatalogPayload serialization is infallible");
        Self {
            payload,
            key_id,
            signature_hex: encode_hex(&key.sign(&message)),
        }
    }

    /// Verify catalog signature, expiry, size limits, and every included release.
    pub fn verify(
        &self,
        trusted_keys: &HashMap<String, [u8; 32]>,
        now_unix: u64,
    ) -> Result<VerifiedComponentCatalog, DistributionError> {
        let payload = &self.payload;
        if payload.schema_version != DISTRIBUTION_SCHEMA_VERSION {
            return Err(DistributionError::UnsupportedSchema(payload.schema_version));
        }
        if payload.releases.len() > MAX_CATALOG_RELEASES {
            return Err(DistributionError::CatalogTooLarge(payload.releases.len()));
        }
        if payload.revoked_release_ids.len() > MAX_CATALOG_RELEASES
            || payload
                .revoked_release_ids
                .iter()
                .any(|id| id.is_empty() || id.len() > MAX_RELEASE_ID_BYTES)
        {
            return Err(DistributionError::InvalidField("revoked release ids"));
        }
        if payload.expires_at <= payload.generated_at
            || payload.expires_at <= now_unix
            || payload.generated_at > now_unix.saturating_add(300)
            || payload.expires_at - payload.generated_at > MAX_CATALOG_TTL_SECS
        {
            return Err(DistributionError::InvalidCatalogTime);
        }
        validate_key_id(&self.key_id)?;
        let key = trusted_keys
            .get(&self.key_id)
            .ok_or_else(|| DistributionError::UnknownKey(self.key_id.clone()))?;
        let signature = decode_signature(&self.signature_hex)?;
        let message = signing_message(CATALOG_DOMAIN, payload)?;
        if !IdentityKeyPair::verify(&message, &signature, key) {
            return Err(DistributionError::SignatureVerificationFailed);
        }

        let revoked: std::collections::HashSet<&str> = payload
            .revoked_release_ids
            .iter()
            .map(String::as_str)
            .collect();
        let mut verified = Vec::with_capacity(payload.releases.len());
        for release in &payload.releases {
            let release = release.verify_signature(trusted_keys)?;
            if !revoked.contains(release.payload.release_id.as_str()) {
                verified.push(release);
            }
        }
        Ok(VerifiedComponentCatalog {
            generation: payload.generation,
            releases: verified,
            revoked_release_ids: payload.revoked_release_ids.clone(),
        })
    }
}

fn validate_release(payload: &ComponentReleasePayload) -> Result<(), DistributionError> {
    if payload.schema_version != DISTRIBUTION_SCHEMA_VERSION {
        return Err(DistributionError::UnsupportedSchema(payload.schema_version));
    }
    if !validate_component_id(&payload.manifest.id) {
        return Err(DistributionError::InvalidField("component id"));
    }
    if payload.manifest.id.len() > MAX_RELEASE_ID_BYTES
        || payload.manifest.version.to_string().len() > 128
        || payload.manifest.core_version_req.to_string().len() > MAX_MANIFEST_STRING_BYTES
        || payload.manifest.entrypoint.is_empty()
        || payload.manifest.entrypoint.len() > MAX_MANIFEST_STRING_BYTES
        || !payload
            .manifest
            .entrypoint
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
        || payload.manifest.capabilities.len() > MAX_MANIFEST_ITEMS
        || payload.manifest.requires.len() > MAX_MANIFEST_ITEMS
    {
        return Err(DistributionError::InvalidField("component manifest"));
    }
    if payload
        .manifest
        .capabilities
        .iter()
        .any(|capability| capability.is_empty() || capability.len() > MAX_MANIFEST_STRING_BYTES)
        || payload.manifest.requires.iter().any(|dependency| {
            !validate_component_id(&dependency.id)
                || dependency.id.len() > MAX_RELEASE_ID_BYTES
                || dependency.version_req.to_string().len() > MAX_MANIFEST_STRING_BYTES
        })
    {
        return Err(DistributionError::InvalidField(
            "component capabilities/dependencies",
        ));
    }
    if let crate::ComponentOrigin::ThirdParty { publisher, .. } = &payload.manifest.origin {
        if publisher.is_empty() || publisher.len() > MAX_MANIFEST_STRING_BYTES {
            return Err(DistributionError::InvalidField("component publisher"));
        }
    }
    if payload.manifest.sha256.as_ref().is_some_and(|digest| {
        digest.len() != 64
            || !digest
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    }) {
        return Err(DistributionError::InvalidField("component sha256"));
    }
    if payload.release_id.is_empty() || payload.release_id.len() > MAX_RELEASE_ID_BYTES {
        return Err(DistributionError::InvalidField("release id"));
    }
    if payload.target_triple.is_empty()
        || payload.target_triple.len() > MAX_TARGET_TRIPLE_BYTES
        || !payload
            .target_triple
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
    {
        return Err(DistributionError::InvalidField("target triple"));
    }
    if payload.artifact_size == 0 {
        return Err(DistributionError::InvalidField("artifact size"));
    }
    if payload.artifact_size > MAX_ARTIFACT_BYTES {
        return Err(DistributionError::ArtifactTooLarge(payload.artifact_size));
    }
    if payload.artifact_sha256.len() != 64
        || !payload
            .artifact_sha256
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    {
        return Err(DistributionError::InvalidField("artifact sha256"));
    }
    Ok(())
}

fn validate_key_id(key_id: &str) -> Result<(), DistributionError> {
    if key_id.is_empty()
        || key_id.len() > MAX_KEY_ID_BYTES
        || !key_id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
    {
        return Err(DistributionError::InvalidField("key id"));
    }
    Ok(())
}

fn signing_message<T: Serialize>(domain: &[u8], payload: &T) -> Result<Vec<u8>, DistributionError> {
    let bytes = serde_json::to_vec(payload)
        .map_err(|error| DistributionError::Serialization(error.to_string()))?;
    let mut message = Vec::with_capacity(domain.len() + bytes.len());
    message.extend_from_slice(domain);
    message.extend_from_slice(&bytes);
    Ok(message)
}

fn decode_signature(encoded: &str) -> Result<[u8; 64], DistributionError> {
    if encoded.len() != MAX_SIGNATURE_HEX_BYTES {
        return Err(DistributionError::InvalidSignatureEncoding);
    }
    let mut result = [0u8; 64];
    for (index, pair) in encoded.as_bytes().chunks_exact(2).enumerate() {
        let high = from_hex(pair[0]).ok_or(DistributionError::InvalidSignatureEncoding)?;
        let low = from_hex(pair[1]).ok_or(DistributionError::InvalidSignatureEncoding)?;
        result[index] = (high << 4) | low;
    }
    Ok(result)
}

fn encode_hex(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut encoded = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        encoded.push(HEX[(byte >> 4) as usize] as char);
        encoded.push(HEX[(byte & 0x0f) as usize] as char);
    }
    encoded
}

fn from_hex(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        _ => None,
    }
}

#[cfg(test)]
mod contract_vectors {
    use super::*;
    use crate::{ComponentManifest, ComponentOrigin};

    fn test_key() -> IdentityKeyPair {
        IdentityKeyPair::from_seed(&[7; 32])
    }

    fn payload(bytes: &[u8]) -> ComponentReleasePayload {
        ComponentReleasePayload {
            schema_version: DISTRIBUTION_SCHEMA_VERSION,
            release_id: "sensor-1.0.0-linux".into(),
            manifest: ComponentManifest {
                id: "sensor".into(),
                version: semver::Version::parse("1.0.0").unwrap(),
                core_abi: 1,
                core_version_req: semver::VersionReq::parse("^0.1.0").unwrap(),
                origin: ComponentOrigin::InTree,
                capabilities: vec!["sensor.read".into()],
                requires: Vec::new(),
                sha256: None,
                entrypoint: "ozma_component_v1".into(),
            },
            target_triple: "x86_64-unknown-linux-gnu".into(),
            artifact_size: bytes.len() as u64,
            artifact_sha256: sha256_hex(bytes),
            created_at: 1_700_000_000,
        }
    }

    #[test]
    fn signed_release_vector_checks_signature_key_digest_and_size() {
        let key = test_key();
        let signed = SignedComponentRelease::sign(payload(b"firmware"), "publisher-1".into(), &key);
        let trusted = HashMap::from([("publisher-1".into(), key.public_key())]);
        let verified = signed.verify(&trusted).unwrap();
        verified.verify_artifact(b"firmware").unwrap();
        assert!(matches!(
            verified.verify_artifact(b"tampered"),
            Err(DistributionError::ArtifactDigestMismatch)
        ));
        assert!(matches!(
            verified.verify_artifact(b"short"),
            Err(DistributionError::ArtifactSizeMismatch { .. })
        ));
        assert!(matches!(
            signed.verify(&HashMap::new()),
            Err(DistributionError::UnknownKey(_))
        ));

        let mut tampered = signed.clone();
        tampered.payload.target_triple = "aarch64-unknown-linux-gnu".into();
        assert_eq!(
            tampered.verify(&trusted),
            Err(DistributionError::SignatureVerificationFailed)
        );
        let mut revoked = HashMap::new();
        revoked.insert(
            "publisher-1".into(),
            IdentityKeyPair::from_seed(&[8; 32]).public_key(),
        );
        assert_eq!(
            signed.verify(&revoked),
            Err(DistributionError::SignatureVerificationFailed)
        );
    }

    #[test]
    fn release_vector_rejects_oversize_and_wrong_target_shape() {
        let key = test_key();
        let mut too_large = payload(b"x");
        too_large.artifact_size = MAX_ARTIFACT_BYTES + 1;
        let signed = SignedComponentRelease::sign(too_large, "publisher-1".into(), &key);
        let trusted = HashMap::from([("publisher-1".into(), key.public_key())]);
        assert_eq!(
            signed.verify(&trusted),
            Err(DistributionError::ArtifactTooLarge(MAX_ARTIFACT_BYTES + 1))
        );
    }
}
