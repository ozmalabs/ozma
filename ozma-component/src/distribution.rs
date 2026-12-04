//! Signed, bounded metadata for distributing native components to nodes.
//!
//! Signatures authenticate release metadata; they do not sandbox a native
//! library. A successfully verified component executes with the node process's
//! privileges. Callers must still apply local publisher and capability policy.

use ozma_crypto::IdentityKeyPair;
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::{
    manifest::validate_component_id,
    sha256_hex,
    signing::{
        canonical_json, decode_signature_hex, encode_hex, sign_ml_dsa_65, v2_signing_message,
        SignatureAlgorithm, SigningError, SigningTrustStore, TrustLookupError,
        ED25519_SIGNATURE_BYTES,
    },
    ComponentManifest,
};

/// Current signed component distribution schema.
pub const DISTRIBUTION_SCHEMA_VERSION: u32 = 2;
/// Largest accepted artifact, preventing unbounded memory/disk use.
pub const MAX_ARTIFACT_BYTES: u64 = 128 * 1024 * 1024;
/// Largest accepted catalog page.
pub const MAX_CATALOG_RELEASES: usize = 512;
/// Largest accepted platform target identifier.
pub const MAX_TARGET_TRIPLE_BYTES: usize = 128;
const MAX_RELEASE_ID_BYTES: usize = 128;
const MAX_KEY_ID_BYTES: usize = 128;
const MAX_MANIFEST_ITEMS: usize = 128;
const MAX_MANIFEST_STRING_BYTES: usize = 256;
const MAX_CATALOG_TTL_SECS: u64 = 30 * 24 * 60 * 60;
const RELEASE_DOMAIN: &[u8] = b"ozma-component-release-v1\0";
const CATALOG_DOMAIN: &[u8] = b"ozma-component-catalog-v1\0";
const RELEASE_DOMAIN_V2: &[u8] = b"ozma-component-release-v2";
const CATALOG_DOMAIN_V2: &[u8] = b"ozma-component-catalog-v2";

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
    /// Signature profile bound by the v2 signature. Always `None` for legacy
    /// schema 1; re-labelling a legacy release is rejected during verification.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signature_algorithm: Option<SignatureAlgorithm>,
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
    /// Catalog signature profile. `None` only for legacy schema 1 catalogs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signature_algorithm: Option<SignatureAlgorithm>,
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
    #[error("signing key '{key_id}' uses {actual}, expected {expected}")]
    AlgorithmMismatch {
        key_id: String,
        expected: SignatureAlgorithm,
        actual: SignatureAlgorithm,
    },
    #[error("signed envelope does not declare a signature algorithm")]
    MissingAlgorithm,
    #[error("legacy v1 signatures are not enabled in this trust policy")]
    LegacySignatureRejected,
    #[error("invalid signature encoding")]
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
    /// Construct a schema 2 release signed over the canonical serialized payload.
    pub fn sign(
        mut payload: ComponentReleasePayload,
        key_id: String,
        key: &IdentityKeyPair,
    ) -> Self {
        payload.schema_version = DISTRIBUTION_SCHEMA_VERSION;
        payload.signature_algorithm = Some(SignatureAlgorithm::Ed25519);
        let payload_bytes =
            canonical_json(&payload).expect("ComponentReleasePayload serialization is infallible");
        let message = v2_signing_message(
            RELEASE_DOMAIN_V2,
            SignatureAlgorithm::Ed25519,
            &key_id,
            &payload_bytes,
        );
        Self {
            payload,
            key_id,
            signature_hex: encode_hex(&key.sign(&message)),
        }
    }

    /// Construct a schema 2 release signed with an ML-DSA-65 key-generation seed.
    pub fn sign_ml_dsa65(
        mut payload: ComponentReleasePayload,
        key_id: String,
        seed: &[u8; 32],
    ) -> Result<Self, DistributionError> {
        payload.schema_version = DISTRIBUTION_SCHEMA_VERSION;
        payload.signature_algorithm = Some(SignatureAlgorithm::MlDsa65V1);
        let payload_bytes =
            canonical_json(&payload).expect("ComponentReleasePayload serialization is infallible");
        let message = v2_signing_message(
            RELEASE_DOMAIN_V2,
            SignatureAlgorithm::MlDsa65V1,
            &key_id,
            &payload_bytes,
        );
        let signature = sign_ml_dsa_65(seed, &message)
            .map_err(|error: SigningError| DistributionError::Serialization(error.to_string()))?;
        Ok(Self {
            payload,
            key_id,
            signature_hex: encode_hex(&signature),
        })
    }

    /// Construct a legacy schema 1 release for the bounded dual-verify window.
    pub fn sign_legacy_v1(
        mut payload: ComponentReleasePayload,
        key_id: String,
        key: &IdentityKeyPair,
    ) -> Self {
        payload.schema_version = 1;
        payload.signature_algorithm = None;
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
        trust: &SigningTrustStore,
    ) -> Result<VerifiedComponentRelease, DistributionError> {
        self.verify_signature(trust)
    }

    fn verify_signature(
        &self,
        trust: &SigningTrustStore,
    ) -> Result<VerifiedComponentRelease, DistributionError> {
        validate_release(&self.payload)?;
        validate_key_id(&self.key_id)?;
        match self.payload.schema_version {
            1 => {
                if self.payload.signature_algorithm.is_some() {
                    return Err(DistributionError::InvalidField(
                        "legacy release cannot declare an algorithm",
                    ));
                }
                if !trust.allow_legacy_v1() {
                    return Err(DistributionError::LegacySignatureRejected);
                }
                let key = trust
                    .get(&self.key_id)
                    .ok_or_else(|| DistributionError::UnknownKey(self.key_id.clone()))?;
                if key.algorithm() != SignatureAlgorithm::Ed25519 {
                    return Err(DistributionError::AlgorithmMismatch {
                        key_id: self.key_id.clone(),
                        expected: SignatureAlgorithm::Ed25519,
                        actual: key.algorithm(),
                    });
                }
                let signature = decode_signature_hex(&self.signature_hex, ED25519_SIGNATURE_BYTES)
                    .ok_or(DistributionError::InvalidSignatureEncoding)?;
                let payload_bytes = canonical_json(&self.payload)
                    .map_err(|error| DistributionError::Serialization(error.to_string()))?;
                let mut message = RELEASE_DOMAIN.to_vec();
                message.extend_from_slice(&payload_bytes);
                if !crate::signing::verify_signature(
                    SignatureAlgorithm::Ed25519,
                    key.public_key(),
                    &message,
                    &signature,
                ) {
                    return Err(DistributionError::SignatureVerificationFailed);
                }
            }
            2 => {
                let algorithm = self
                    .payload
                    .signature_algorithm
                    .ok_or(DistributionError::MissingAlgorithm)?;
                let key = trust
                    .require(&self.key_id, algorithm)
                    .map_err(map_trust_error)?;
                let signature =
                    decode_signature_hex(&self.signature_hex, algorithm.signature_len())
                        .ok_or(DistributionError::InvalidSignatureEncoding)?;
                let payload_bytes = canonical_json(&self.payload)
                    .map_err(|error| DistributionError::Serialization(error.to_string()))?;
                let message =
                    v2_signing_message(RELEASE_DOMAIN_V2, algorithm, &self.key_id, &payload_bytes);
                if !crate::signing::verify_signature(
                    algorithm,
                    key.public_key(),
                    &message,
                    &signature,
                ) {
                    return Err(DistributionError::SignatureVerificationFailed);
                }
            }
            version => return Err(DistributionError::UnsupportedSchema(version)),
        }
        Ok(VerifiedComponentRelease {
            payload: self.payload.clone(),
            signed_record: self.clone(),
        })
    }
}

impl SignedComponentCatalog {
    /// Sign a schema 2 catalog payload. Callers should first validate payload bounds.
    pub fn sign(mut payload: CatalogPayload, key_id: String, key: &IdentityKeyPair) -> Self {
        payload.schema_version = DISTRIBUTION_SCHEMA_VERSION;
        payload.signature_algorithm = Some(SignatureAlgorithm::Ed25519);
        let payload_bytes =
            canonical_json(&payload).expect("CatalogPayload serialization is infallible");
        let message = v2_signing_message(
            CATALOG_DOMAIN_V2,
            SignatureAlgorithm::Ed25519,
            &key_id,
            &payload_bytes,
        );
        Self {
            payload,
            key_id,
            signature_hex: encode_hex(&key.sign(&message)),
        }
    }

    /// Sign a schema 2 catalog with an ML-DSA-65 key-generation seed.
    pub fn sign_ml_dsa65(
        mut payload: CatalogPayload,
        key_id: String,
        seed: &[u8; 32],
    ) -> Result<Self, DistributionError> {
        payload.schema_version = DISTRIBUTION_SCHEMA_VERSION;
        payload.signature_algorithm = Some(SignatureAlgorithm::MlDsa65V1);
        let payload_bytes =
            canonical_json(&payload).expect("CatalogPayload serialization is infallible");
        let message = v2_signing_message(
            CATALOG_DOMAIN_V2,
            SignatureAlgorithm::MlDsa65V1,
            &key_id,
            &payload_bytes,
        );
        let signature = sign_ml_dsa_65(seed, &message)
            .map_err(|error: SigningError| DistributionError::Serialization(error.to_string()))?;
        Ok(Self {
            payload,
            key_id,
            signature_hex: encode_hex(&signature),
        })
    }

    /// Construct a legacy schema 1 catalog for the bounded dual-verify window.
    pub fn sign_legacy_v1(
        mut payload: CatalogPayload,
        key_id: String,
        key: &IdentityKeyPair,
    ) -> Self {
        payload.schema_version = 1;
        payload.signature_algorithm = None;
        let payload_bytes =
            canonical_json(&payload).expect("CatalogPayload serialization is infallible");
        let mut message = CATALOG_DOMAIN.to_vec();
        message.extend_from_slice(&payload_bytes);
        Self {
            payload,
            key_id,
            signature_hex: encode_hex(&key.sign(&message)),
        }
    }

    /// Verify catalog signature, expiry, size limits, and every included release.
    pub fn verify(
        &self,
        trust: &SigningTrustStore,
        now_unix: u64,
    ) -> Result<VerifiedComponentCatalog, DistributionError> {
        let payload = &self.payload;
        if !matches!(payload.schema_version, 1 | 2) {
            return Err(DistributionError::UnsupportedSchema(payload.schema_version));
        }
        if payload.schema_version == 1 && payload.signature_algorithm.is_some() {
            return Err(DistributionError::InvalidField(
                "legacy catalog cannot declare an algorithm",
            ));
        }
        if payload.schema_version == 2 && payload.signature_algorithm.is_none() {
            return Err(DistributionError::MissingAlgorithm);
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
        let payload_bytes = canonical_json(payload)
            .map_err(|error| DistributionError::Serialization(error.to_string()))?;
        if payload.schema_version == 1 {
            if !trust.allow_legacy_v1() {
                return Err(DistributionError::LegacySignatureRejected);
            }
            let key = trust
                .get(&self.key_id)
                .ok_or_else(|| DistributionError::UnknownKey(self.key_id.clone()))?;
            if key.algorithm() != SignatureAlgorithm::Ed25519 {
                return Err(DistributionError::AlgorithmMismatch {
                    key_id: self.key_id.clone(),
                    expected: SignatureAlgorithm::Ed25519,
                    actual: key.algorithm(),
                });
            }
            let signature = decode_signature_hex(&self.signature_hex, ED25519_SIGNATURE_BYTES)
                .ok_or(DistributionError::InvalidSignatureEncoding)?;
            let mut message = CATALOG_DOMAIN.to_vec();
            message.extend_from_slice(&payload_bytes);
            if !crate::signing::verify_signature(
                SignatureAlgorithm::Ed25519,
                key.public_key(),
                &message,
                &signature,
            ) {
                return Err(DistributionError::SignatureVerificationFailed);
            }
        } else {
            let algorithm = payload
                .signature_algorithm
                .ok_or(DistributionError::MissingAlgorithm)?;
            let key = trust
                .require(&self.key_id, algorithm)
                .map_err(map_trust_error)?;
            let signature = decode_signature_hex(&self.signature_hex, algorithm.signature_len())
                .ok_or(DistributionError::InvalidSignatureEncoding)?;
            let message =
                v2_signing_message(CATALOG_DOMAIN_V2, algorithm, &self.key_id, &payload_bytes);
            if !crate::signing::verify_signature(algorithm, key.public_key(), &message, &signature)
            {
                return Err(DistributionError::SignatureVerificationFailed);
            }
        }

        let revoked: std::collections::HashSet<&str> = payload
            .revoked_release_ids
            .iter()
            .map(String::as_str)
            .collect();
        let mut verified = Vec::with_capacity(payload.releases.len());
        for release in &payload.releases {
            let release = release.verify_signature(trust)?;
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
    if !matches!(payload.schema_version, 1 | 2) {
        return Err(DistributionError::UnsupportedSchema(payload.schema_version));
    }
    if payload.schema_version == 1 && payload.signature_algorithm.is_some() {
        return Err(DistributionError::InvalidField(
            "legacy release cannot declare an algorithm",
        ));
    }
    if payload.schema_version == 2 && payload.signature_algorithm.is_none() {
        return Err(DistributionError::MissingAlgorithm);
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

fn map_trust_error(error: TrustLookupError) -> DistributionError {
    match error {
        TrustLookupError::UnknownKey(key_id) => DistributionError::UnknownKey(key_id),
        TrustLookupError::AlgorithmMismatch {
            key_id,
            expected,
            actual,
        } => DistributionError::AlgorithmMismatch {
            key_id,
            expected,
            actual,
        },
        TrustLookupError::BadSignature(_) => DistributionError::SignatureVerificationFailed,
    }
}

#[cfg(test)]
mod contract_vectors {
    use super::*;
    use crate::signing::{ml_dsa_65_public_key, ML_DSA_65_PUBLIC_KEY_BYTES};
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
            signature_algorithm: None,
        }
    }

    fn trust(key: &IdentityKeyPair) -> SigningTrustStore {
        let mut store = SigningTrustStore::new();
        store
            .insert_ed25519("publisher-1", key.public_key())
            .unwrap();
        store
    }

    #[test]
    fn ed25519_release_checks_signature_key_digest_and_size() {
        let key = test_key();
        let signed = SignedComponentRelease::sign(payload(b"firmware"), "publisher-1".into(), &key);
        let trusted = trust(&key);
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
            signed.verify(&SigningTrustStore::new()),
            Err(DistributionError::UnknownKey(_))
        ));

        let mut tampered = signed.clone();
        tampered.payload.target_triple = "aarch64-unknown-linux-gnu".into();
        assert_eq!(
            tampered.verify(&trusted),
            Err(DistributionError::SignatureVerificationFailed)
        );
        let mut revoked = SigningTrustStore::new();
        revoked
            .insert_ed25519(
                "publisher-1",
                IdentityKeyPair::from_seed(&[8; 32]).public_key(),
            )
            .unwrap();
        assert_eq!(
            signed.verify(&revoked),
            Err(DistributionError::SignatureVerificationFailed)
        );
        assert_eq!(signed.payload.schema_version, 2);
        assert_eq!(
            signed.payload.signature_algorithm,
            Some(SignatureAlgorithm::Ed25519)
        );
    }

    #[test]
    fn ml_dsa_release_and_catalog_dual_verify() {
        let seed = [9; 32];
        let signed = SignedComponentRelease::sign_ml_dsa65(
            payload(b"firmware"),
            "publisher-ml".into(),
            &seed,
        )
        .unwrap();
        let mut trusted = SigningTrustStore::new();
        trusted
            .insert(
                "publisher-ml",
                SignatureAlgorithm::MlDsa65V1,
                ml_dsa_65_public_key(&seed).unwrap(),
            )
            .unwrap();
        signed.verify(&trusted).unwrap();

        let catalog = SignedComponentCatalog::sign_ml_dsa65(
            CatalogPayload {
                schema_version: DISTRIBUTION_SCHEMA_VERSION,
                generation: 5,
                generated_at: 1_700_000_000,
                expires_at: 1_700_000_100,
                releases: vec![signed],
                revoked_release_ids: Vec::new(),
                signature_algorithm: None,
            },
            "publisher-ml".into(),
            &seed,
        )
        .unwrap();
        let verified = catalog.verify(&trusted, 1_700_000_050).unwrap();
        assert_eq!(verified.generation, 5);
        assert_eq!(verified.releases.len(), 1);
    }

    #[test]
    fn legacy_v1_requires_explicit_opt_in_and_rejects_relabelling() {
        let key = test_key();
        let legacy = SignedComponentRelease::sign_legacy_v1(
            payload(b"firmware"),
            "publisher-1".into(),
            &key,
        );
        let closed = trust(&key);
        assert_eq!(
            legacy.verify(&closed),
            Err(DistributionError::LegacySignatureRejected)
        );

        let mut overlap = SigningTrustStore::with_legacy_v1(true);
        overlap
            .insert_ed25519("publisher-1", key.public_key())
            .unwrap();
        legacy.verify(&overlap).unwrap();

        let catalog = SignedComponentCatalog::sign_legacy_v1(
            CatalogPayload {
                schema_version: 1,
                generation: 1,
                generated_at: 1_700_000_000,
                expires_at: 1_700_000_100,
                releases: vec![legacy.clone()],
                revoked_release_ids: Vec::new(),
                signature_algorithm: None,
            },
            "publisher-1".into(),
            &key,
        );
        assert_eq!(
            catalog.verify(&closed, 1_700_000_050),
            Err(DistributionError::LegacySignatureRejected)
        );
        assert_eq!(
            catalog
                .verify(&overlap, 1_700_000_050)
                .unwrap()
                .releases
                .len(),
            1
        );

        // Re-labelling a legacy signature as v2 does not verify.
        let mut relabelled = legacy.clone();
        relabelled.payload.schema_version = 2;
        relabelled.payload.signature_algorithm = Some(SignatureAlgorithm::Ed25519);
        assert_eq!(
            relabelled.verify(&overlap),
            Err(DistributionError::SignatureVerificationFailed)
        );

        // A v1 payload that declares an algorithm is rejected before crypto.
        let mut labelled = legacy.clone();
        labelled.payload.signature_algorithm = Some(SignatureAlgorithm::Ed25519);
        assert_eq!(
            labelled.verify(&overlap),
            Err(DistributionError::InvalidField(
                "legacy release cannot declare an algorithm"
            ))
        );
    }

    #[test]
    fn algorithm_confusion_and_wrong_key_id_are_rejected() {
        let key = test_key();
        let signed = SignedComponentRelease::sign(payload(b"firmware"), "publisher-1".into(), &key);

        let mut ml_trust = SigningTrustStore::new();
        ml_trust
            .insert(
                "publisher-1",
                SignatureAlgorithm::MlDsa65V1,
                vec![0; ML_DSA_65_PUBLIC_KEY_BYTES],
            )
            .unwrap();
        assert!(matches!(
            signed.verify(&ml_trust),
            Err(DistributionError::AlgorithmMismatch {
                expected: SignatureAlgorithm::Ed25519,
                ..
            })
        ));

        let mut wrong_id = signed.clone();
        wrong_id.key_id = "publisher-2".into();
        assert!(matches!(
            wrong_id.verify(&trust(&key)),
            Err(DistributionError::UnknownKey(id)) if id == "publisher-2"
        ));

        let mut relabelled = signed.clone();
        relabelled.payload.signature_algorithm = Some(SignatureAlgorithm::MlDsa65V1);
        assert!(matches!(
            relabelled.verify(&trust(&key)),
            Err(DistributionError::AlgorithmMismatch { .. })
        ));
    }

    #[test]
    fn release_rejects_oversize_and_catalog_requires_v2_algorithm() {
        let key = test_key();
        let mut too_large = payload(b"x");
        too_large.artifact_size = MAX_ARTIFACT_BYTES + 1;
        let signed = SignedComponentRelease::sign(too_large, "publisher-1".into(), &key);
        assert_eq!(
            signed.verify(&trust(&key)),
            Err(DistributionError::ArtifactTooLarge(MAX_ARTIFACT_BYTES + 1))
        );

        let mut catalog = SignedComponentCatalog::sign(
            CatalogPayload {
                schema_version: DISTRIBUTION_SCHEMA_VERSION,
                generation: 1,
                generated_at: 1_700_000_000,
                expires_at: 1_700_000_100,
                releases: Vec::new(),
                revoked_release_ids: Vec::new(),
                signature_algorithm: None,
            },
            "publisher-1".into(),
            &key,
        );
        catalog.payload.signature_algorithm = None;
        assert_eq!(
            catalog.verify(&trust(&key), 1_700_000_050),
            Err(DistributionError::MissingAlgorithm)
        );
    }
}
