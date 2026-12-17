// SPDX-License-Identifier: MIT
//! Signed, bounded metadata for distributing native components to nodes.
//!
//! Signatures authenticate release metadata; they do not sandbox a native
//! library. A successfully verified component executes with the node process's
//! privileges. Callers must still apply local publisher and capability policy.

use ozma_crypto_suite::{EntryOutcome, IgnoredReason, SetRejection, SignatureEntry, Signer};
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::{
    manifest::validate_component_id,
    sha256_hex,
    signing::{
        canonical_json, decode_signature_hex, encode_hex, sign_ml_dsa_65, unix_now,
        v2_signing_message, Ed25519Signer, SignatureAlgorithm, SigningError, SigningTrustStore,
        TrustLookupError, COMPONENT_DISTRIBUTION_DOMAIN, ED25519_SIGNATURE_BYTES,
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
const RELEASE_DOMAIN_V2_STR: &str = "ozma-component-release-v2";
const CATALOG_DOMAIN_V2_STR: &str = "ozma-component-catalog-v2";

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

/// A release record with its publisher key ID and signature.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SignedComponentRelease {
    pub payload: ComponentReleasePayload,
    pub key_id: String,
    /// Lowercase hexadecimal signature for `payload.signature_algorithm`.
    pub signature_hex: String,
    /// Further signatures over the same payload (schema 2 only), for key
    /// rotation and hybrid policies. Absent from the wire when empty, so
    /// single-signature envelopes are unchanged.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub additional_signatures: Vec<SignatureEntry>,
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
    /// Further signatures over the same catalog payload; see
    /// [`SignedComponentRelease::additional_signatures`].
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub additional_signatures: Vec<SignatureEntry>,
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
    #[error("{algorithm} is not acceptable under the trust policy: {reason}")]
    AlgorithmRejected { algorithm: String, reason: String },
    #[error("signing key '{0}' is outside its validity window")]
    KeyNotValid(String),
    #[error("no installed provider implements {0}")]
    UnsupportedAlgorithm(String),
    #[error("signature set does not satisfy the trust policy: {0}")]
    PolicyRejected(String),
    #[error("unsupported signing profile '{profile}' version {version} for domain '{domain}'")]
    UnsupportedProfile {
        domain: String,
        version: u32,
        profile: String,
    },
    #[error("trust store belongs to signing domain '{actual}', expected '{expected}'")]
    WrongTrustDomain { expected: String, actual: String },
}

impl SignedComponentRelease {
    /// Construct a schema 2 release signed over the canonical serialized payload.
    pub fn sign(
        mut payload: ComponentReleasePayload,
        key_id: String,
        key: &(impl Ed25519Signer + ?Sized),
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
            signature_hex: encode_hex(&key.sign_ed25519(&message)),
            additional_signatures: Vec::new(),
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
            additional_signatures: Vec::new(),
        })
    }

    /// Construct a legacy schema 1 release for the bounded dual-verify window.
    pub fn sign_legacy_v1(
        mut payload: ComponentReleasePayload,
        key_id: String,
        key: &(impl Ed25519Signer + ?Sized),
    ) -> Self {
        payload.schema_version = 1;
        payload.signature_algorithm = None;
        let message = signing_message(RELEASE_DOMAIN, &payload)
            .expect("ComponentReleasePayload serialization is infallible");
        Self {
            payload,
            key_id,
            signature_hex: encode_hex(&key.sign_ed25519(&message)),
            additional_signatures: Vec::new(),
        }
    }

    /// Construct a schema 2 release signed by any [`Signer`] (software,
    /// HSM, KMS or TPM) whose algorithm has a suite byte.
    pub fn sign_with(
        mut payload: ComponentReleasePayload,
        key_id: String,
        signer: &dyn Signer,
    ) -> Result<Self, DistributionError> {
        let algorithm = suite_algorithm(signer)?;
        payload.schema_version = DISTRIBUTION_SCHEMA_VERSION;
        payload.signature_algorithm = Some(algorithm);
        let payload_bytes = canonical_json(&payload)
            .map_err(|error| DistributionError::Serialization(error.to_string()))?;
        let message = v2_signing_message(RELEASE_DOMAIN_V2, algorithm, &key_id, &payload_bytes);
        let signature = signer
            .sign(&message)
            .map_err(|error| DistributionError::Serialization(error.to_string()))?;
        Ok(Self {
            payload,
            key_id,
            signature_hex: encode_hex(&signature),
            additional_signatures: Vec::new(),
        })
    }

    /// Add a signature over the unchanged payload, for key rotation or a
    /// hybrid policy. The primary signature stays valid.
    pub fn add_signature(
        &mut self,
        key_id: String,
        signer: &dyn Signer,
    ) -> Result<(), DistributionError> {
        let entry = additional_entry(
            RELEASE_DOMAIN_V2,
            &self.payload,
            self.payload.schema_version,
            key_id,
            signer,
        )?;
        self.additional_signatures.push(entry);
        Ok(())
    }

    /// Verify the signature and structural limits before trusting the
    /// digest, evaluating the trust policy at the current system time.
    pub fn verify(
        &self,
        trust: &SigningTrustStore,
    ) -> Result<VerifiedComponentRelease, DistributionError> {
        self.verify_signature(trust, unix_now())
    }

    /// [`Self::verify`] with an explicit Unix time for policy windows,
    /// deprecation and key validity.
    pub fn verify_at(
        &self,
        trust: &SigningTrustStore,
        now_unix: u64,
    ) -> Result<VerifiedComponentRelease, DistributionError> {
        self.verify_signature(trust, now_unix)
    }

    fn verify_signature(
        &self,
        trust: &SigningTrustStore,
        now_unix: u64,
    ) -> Result<VerifiedComponentRelease, DistributionError> {
        check_trust_domain(trust)?;
        validate_release(&self.payload)?;
        validate_key_id(&self.key_id)?;
        let payload_bytes = canonical_json(&self.payload)
            .map_err(|error| DistributionError::Serialization(error.to_string()))?;
        match self.payload.schema_version {
            1 => {
                if self.payload.signature_algorithm.is_some() {
                    return Err(DistributionError::InvalidField(
                        "legacy release cannot declare an algorithm",
                    ));
                }
                verify_legacy_v1(
                    trust,
                    RELEASE_DOMAIN,
                    &payload_bytes,
                    &self.key_id,
                    &self.signature_hex,
                    &self.additional_signatures,
                    now_unix,
                )?;
            }
            2 => {
                let algorithm = self
                    .payload
                    .signature_algorithm
                    .ok_or(DistributionError::MissingAlgorithm)?;
                verify_v2(
                    trust,
                    RELEASE_DOMAIN_V2_STR,
                    &payload_bytes,
                    algorithm,
                    &self.key_id,
                    &self.signature_hex,
                    &self.additional_signatures,
                    now_unix,
                )?;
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
    pub fn sign(
        mut payload: CatalogPayload,
        key_id: String,
        key: &(impl Ed25519Signer + ?Sized),
    ) -> Self {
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
            signature_hex: encode_hex(&key.sign_ed25519(&message)),
            additional_signatures: Vec::new(),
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
            additional_signatures: Vec::new(),
        })
    }

    /// Construct a legacy schema 1 catalog for the bounded dual-verify window.
    pub fn sign_legacy_v1(
        mut payload: CatalogPayload,
        key_id: String,
        key: &(impl Ed25519Signer + ?Sized),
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
            signature_hex: encode_hex(&key.sign_ed25519(&message)),
            additional_signatures: Vec::new(),
        }
    }

    /// Sign a schema 2 catalog with any [`Signer`] whose algorithm has a
    /// suite byte.
    pub fn sign_with(
        mut payload: CatalogPayload,
        key_id: String,
        signer: &dyn Signer,
    ) -> Result<Self, DistributionError> {
        let algorithm = suite_algorithm(signer)?;
        payload.schema_version = DISTRIBUTION_SCHEMA_VERSION;
        payload.signature_algorithm = Some(algorithm);
        let payload_bytes = canonical_json(&payload)
            .map_err(|error| DistributionError::Serialization(error.to_string()))?;
        let message = v2_signing_message(CATALOG_DOMAIN_V2, algorithm, &key_id, &payload_bytes);
        let signature = signer
            .sign(&message)
            .map_err(|error| DistributionError::Serialization(error.to_string()))?;
        Ok(Self {
            payload,
            key_id,
            signature_hex: encode_hex(&signature),
            additional_signatures: Vec::new(),
        })
    }

    /// Add a signature over the unchanged catalog payload.
    pub fn add_signature(
        &mut self,
        key_id: String,
        signer: &dyn Signer,
    ) -> Result<(), DistributionError> {
        let entry = additional_entry(
            CATALOG_DOMAIN_V2,
            &self.payload,
            self.payload.schema_version,
            key_id,
            signer,
        )?;
        self.additional_signatures.push(entry);
        Ok(())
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
        check_trust_domain(trust)?;
        validate_key_id(&self.key_id)?;
        let payload_bytes = canonical_json(payload)
            .map_err(|error| DistributionError::Serialization(error.to_string()))?;
        if payload.schema_version == 1 {
            verify_legacy_v1(
                trust,
                CATALOG_DOMAIN,
                &payload_bytes,
                &self.key_id,
                &self.signature_hex,
                &self.additional_signatures,
                now_unix,
            )?;
        } else {
            let algorithm = payload
                .signature_algorithm
                .ok_or(DistributionError::MissingAlgorithm)?;
            verify_v2(
                trust,
                CATALOG_DOMAIN_V2_STR,
                &payload_bytes,
                algorithm,
                &self.key_id,
                &self.signature_hex,
                &self.additional_signatures,
                now_unix,
            )?;
        }

        let revoked: std::collections::HashSet<&str> = payload
            .revoked_release_ids
            .iter()
            .map(String::as_str)
            .collect();
        let mut verified = Vec::with_capacity(payload.releases.len());
        for release in &payload.releases {
            let release = release.verify_signature(trust, now_unix)?;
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

fn check_trust_domain(trust: &SigningTrustStore) -> Result<(), DistributionError> {
    if trust.domain() == COMPONENT_DISTRIBUTION_DOMAIN {
        Ok(())
    } else {
        Err(DistributionError::WrongTrustDomain {
            expected: COMPONENT_DISTRIBUTION_DOMAIN.to_owned(),
            actual: trust.domain().to_owned(),
        })
    }
}

fn suite_algorithm(signer: &dyn Signer) -> Result<SignatureAlgorithm, DistributionError> {
    SignatureAlgorithm::from_id(signer.algorithm().as_str())
        .ok_or_else(|| DistributionError::UnsupportedAlgorithm(signer.algorithm().to_string()))
}

fn additional_entry<T: Serialize>(
    domain: &[u8],
    payload: &T,
    schema_version: u32,
    key_id: String,
    signer: &dyn Signer,
) -> Result<SignatureEntry, DistributionError> {
    if schema_version != DISTRIBUTION_SCHEMA_VERSION {
        return Err(DistributionError::UnsupportedSchema(schema_version));
    }
    validate_key_id(&key_id)?;
    let algorithm = suite_algorithm(signer)?;
    let payload_bytes = canonical_json(payload)
        .map_err(|error| DistributionError::Serialization(error.to_string()))?;
    let message = v2_signing_message(domain, algorithm, &key_id, &payload_bytes);
    let signature = signer
        .sign(&message)
        .map_err(|error| DistributionError::Serialization(error.to_string()))?;
    Ok(SignatureEntry {
        algorithm: algorithm.id().to_string(),
        key_id,
        signature,
    })
}

/// Legacy v1: Ed25519 over `domain-with-NUL || payload`, accepted only with
/// the explicit opt-in and while the policy still accepts Ed25519.
fn verify_legacy_v1(
    trust: &SigningTrustStore,
    domain: &[u8],
    payload_bytes: &[u8],
    key_id: &str,
    signature_hex: &str,
    additional: &[SignatureEntry],
    now_unix: u64,
) -> Result<(), DistributionError> {
    if !trust.allow_legacy_v1() {
        return Err(DistributionError::LegacySignatureRejected);
    }
    if !additional.is_empty() {
        return Err(DistributionError::InvalidField(
            "legacy envelope cannot carry a signature set",
        ));
    }
    let key = trust
        .get(key_id)
        .ok_or_else(|| DistributionError::UnknownKey(key_id.to_owned()))?;
    if key.algorithm() != SignatureAlgorithm::Ed25519 {
        return Err(DistributionError::AlgorithmMismatch {
            key_id: key_id.to_owned(),
            expected: SignatureAlgorithm::Ed25519,
            actual: key.algorithm(),
        });
    }
    let signature = decode_signature_hex(signature_hex, ED25519_SIGNATURE_BYTES)
        .ok_or(DistributionError::InvalidSignatureEncoding)?;
    let mut message = domain.to_vec();
    message.extend_from_slice(payload_bytes);
    trust
        .verify_at(
            key_id,
            SignatureAlgorithm::Ed25519,
            &message,
            &signature,
            now_unix,
        )
        .map_err(map_trust_error)
}

/// Schema 2: the primary signature plus any additional signatures form one
/// signature set, evaluated under the trust store's policy.
#[allow(clippy::too_many_arguments)]
fn verify_v2(
    trust: &SigningTrustStore,
    domain_string: &str,
    payload_bytes: &[u8],
    algorithm: SignatureAlgorithm,
    key_id: &str,
    signature_hex: &str,
    additional: &[SignatureEntry],
    now_unix: u64,
) -> Result<(), DistributionError> {
    if additional.is_empty() {
        // Single signature: keep the precise errors of the original format.
        trust.require(key_id, algorithm).map_err(map_trust_error)?;
    }
    let signature = decode_signature_hex(signature_hex, algorithm.signature_len())
        .ok_or(DistributionError::InvalidSignatureEncoding)?;
    let mut entries = Vec::with_capacity(1 + additional.len());
    entries.push(SignatureEntry {
        algorithm: algorithm.id().to_string(),
        key_id: key_id.to_owned(),
        signature,
    });
    entries.extend_from_slice(additional);
    trust
        .verify_set(domain_string, payload_bytes, &entries, now_unix)
        .map(|_| ())
        .map_err(map_set_rejection)
}

fn map_set_rejection(error: SetRejection) -> DistributionError {
    match error {
        SetRejection::RuleNotMet { rule, verdict } => {
            if let [(algorithm, key_id, EntryOutcome::Ignored(reason))] =
                verdict.outcomes.as_slice()
            {
                match reason {
                    IgnoredReason::InvalidSignature => {
                        DistributionError::SignatureVerificationFailed
                    }
                    IgnoredReason::UnknownKey => DistributionError::UnknownKey(key_id.clone()),
                    IgnoredReason::KeyNotValid => DistributionError::KeyNotValid(key_id.clone()),
                    IgnoredReason::Unavailable => {
                        DistributionError::UnsupportedAlgorithm(algorithm.clone())
                    }
                    other => DistributionError::AlgorithmRejected {
                        algorithm: algorithm.clone(),
                        reason: format!("{other:?}"),
                    },
                }
            } else {
                DistributionError::PolicyRejected(format!(
                    "rule {rule:?} not met; counted {:?}; outcomes {:?}",
                    verdict.counted, verdict.outcomes
                ))
            }
        }
        SetRejection::Forbidden(algorithm) => DistributionError::AlgorithmRejected {
            algorithm: algorithm.to_string(),
            reason: "forbidden".into(),
        },
        SetRejection::Malformed { .. } => DistributionError::InvalidSignatureEncoding,
        SetRejection::Duplicate { .. } => DistributionError::InvalidField("duplicate signature"),
        SetRejection::TooMany(_) | SetRejection::Empty => {
            DistributionError::InvalidField("signature set size")
        }
        SetRejection::WrongDomain(actual) => DistributionError::WrongTrustDomain {
            expected: COMPONENT_DISTRIBUTION_DOMAIN.to_owned(),
            actual,
        },
        SetRejection::WrongProfile {
            domain,
            version,
            profile,
        } => DistributionError::UnsupportedProfile {
            domain,
            version,
            profile,
        },
        SetRejection::UnsupportedFraming(framing) => {
            DistributionError::Serialization(format!("unsupported framing {framing:?}"))
        }
    }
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
        TrustLookupError::AlgorithmRejected { algorithm, reason } => {
            DistributionError::AlgorithmRejected {
                algorithm: algorithm.to_string(),
                reason,
            }
        }
        TrustLookupError::KeyNotValid(key_id) => DistributionError::KeyNotValid(key_id),
    }
}

#[cfg(test)]
mod contract_vectors {
    use super::*;
    use crate::signing::{ml_dsa_65_public_key, ML_DSA_65_PUBLIC_KEY_BYTES};
    use crate::{ComponentManifest, ComponentOrigin};
    use ed25519_dalek::SigningKey;

    fn test_key() -> SigningKey {
        SigningKey::from_bytes(&[7; 32])
    }

    #[test]
    fn profile_specific_signature_is_rejected_by_generic_component_verifier() {
        assert_eq!(
            map_set_rejection(SetRejection::WrongProfile {
                domain: "portable-app-publisher".into(),
                version: 3,
                profile: "portable-app-manifest-v3".into(),
            }),
            DistributionError::UnsupportedProfile {
                domain: "portable-app-publisher".into(),
                version: 3,
                profile: "portable-app-manifest-v3".into(),
            }
        );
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

    fn trust(key: &SigningKey) -> SigningTrustStore {
        let mut store = SigningTrustStore::new();
        store
            .insert_ed25519("publisher-1", key.verifying_key().to_bytes())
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
                SigningKey::from_bytes(&[8; 32]).verifying_key().to_bytes(),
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
            .insert_ed25519("publisher-1", key.verifying_key().to_bytes())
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
