// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
use crate::{validate, DeviceSpec, ValidationLimits};
use aws_lc_rs::signature::{
    KeyPair, PqdsaKeyPair, UnparsedPublicKey, ML_DSA_65, ML_DSA_65_SIGNING,
};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use thiserror::Error;

pub const DEVICE_ARTIFACT_VERSION: u32 = 2;
/// Artifact version 1 used an incompatible Ed25519 signature envelope.
const LEGACY_DEVICE_ARTIFACT_VERSION: u32 = 1;
/// Bump when runtime execution semantics or the serialized spec contract
/// changes incompatibly.
pub const DEVICE_RUNTIME_ABI: u32 = 7;
pub const MAX_ARTIFACT_BYTES: usize = 1_048_576;
pub const MAX_SIGNER_KEY_ID_BYTES: usize = 128;
pub const CATALOG_MANIFEST_VERSION: u32 = 2;
pub const SIGNING_PUBLIC_KEY_BYTES: usize = 1952;
pub const SIGNATURE_BYTES: usize = 3309;

/// Domain separation prefix for the ML-DSA-65 signature over a device artifact's
/// identity fields. The encoding is specified in `docs/device-ir-artifact-signing.md`.
pub const ARTIFACT_SIGNATURE_DOMAIN: &[u8] = b"ozma.device-ir.artifact-signature.v2.ml-dsa-65";

/// Domain separation prefix for the ML-DSA-65 signature over the embedded device
/// catalog manifest.
pub const CATALOG_SIGNATURE_DOMAIN: &[u8] = b"ozma.device-ir.catalog-signature.v2.ml-dsa-65";

/// A pinned ML-DSA-65 public key with optional inclusive Unix-second validity
/// bounds. Both bounds are authenticated by configuration only; the artifact
/// signature itself carries no validity metadata.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TrustedKey {
    pub public_key: [u8; SIGNING_PUBLIC_KEY_BYTES],
    pub not_before: Option<u64>,
    pub not_after: Option<u64>,
}

impl TrustedKey {
    pub fn new(public_key: [u8; SIGNING_PUBLIC_KEY_BYTES]) -> Self {
        Self {
            public_key,
            not_before: None,
            not_after: None,
        }
    }

    pub fn is_valid_at(&self, now: u64) -> bool {
        self.not_before.is_none_or(|bound| now >= bound)
            && self.not_after.is_none_or(|bound| now <= bound)
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
pub struct CompiledArtifact {
    pub artifact_version: u32,
    pub runtime_abi: u32,
    pub device_id: String,
    /// BLAKE3 of the canonical JSON serialization of `spec`.
    pub spec_digest: String,
    pub spec: DeviceSpec,
    /// Optional ML-DSA-65 envelope. Unsigned version 2 artifacts remain
    /// decodable so development loaders can explicitly opt in; production
    /// loaders must require a signature.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signature: Option<ArtifactSignature>,
}

/// Signature envelope written outside `spec`; it never changes the spec digest.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct ArtifactSignature {
    pub profile: SignatureProfile,
    /// Opaque trust-store identifier for the ML-DSA-65 public key.
    pub signer_key_id: String,
    /// Lowercase hex encoding of the ML-DSA-65 signature.
    pub signature_hex: String,
    /// Signing time as Unix seconds. Authenticated together with the artifact
    /// identity fields when present.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signed_at: Option<u64>,
}

#[derive(Clone, Copy, Debug, Serialize, PartialEq, Eq)]
pub enum SignatureProfile {
    #[serde(rename = "ml-dsa-65-v1")]
    MlDsa65V1,
    /// Decoded envelope naming a profile this build does not implement. It is
    /// never produced by signing and is rejected during validation/verification.
    #[serde(rename = "unsupported")]
    Unsupported,
}

impl<'de> Deserialize<'de> for SignatureProfile {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let value = String::deserialize(deserializer)?;
        Ok(match value.as_str() {
            "ml-dsa-65-v1" => Self::MlDsa65V1,
            _ => Self::Unsupported,
        })
    }
}

impl SignatureProfile {
    /// Suite byte bound into the signed payload. Only implemented profiles
    /// return a value; signing and verification must reject `None`.
    pub const fn suite_byte(self) -> Option<u8> {
        match self {
            Self::MlDsa65V1 => Some(1),
            Self::Unsupported => None,
        }
    }
}

/// Signed list of embedded artifacts. The manifest is built next to the
/// compiled artifacts and authenticated independently of their own envelopes.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct CatalogManifest {
    pub manifest_version: u32,
    pub artifacts: Vec<CatalogEntry>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signature: Option<CatalogSignature>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct CatalogEntry {
    pub device_id: String,
    /// BLAKE3 of the canonical JSON serialization of the artifact spec.
    pub spec_digest: String,
}

/// Signature envelope for [`CatalogManifest`]; deliberately separate from
/// [`ArtifactSignature`] so a catalog signature cannot be replayed as an
/// artifact signature or vice versa.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct CatalogSignature {
    pub profile: SignatureProfile,
    pub signer_key_id: String,
    pub signature_hex: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signed_at: Option<u64>,
}

#[derive(Debug, Error)]
pub enum ArtifactError {
    #[error("device specification is invalid: {0}")]
    InvalidSpec(String),
    #[error("device artifact exceeds {MAX_ARTIFACT_BYTES} bytes")]
    TooLarge,
    #[error("device artifact JSON is invalid: {0}")]
    Json(#[from] serde_json::Error),
    #[error("unsupported device artifact format version {0}")]
    FormatVersion(u32),
    #[error(
        "legacy Ed25519 signature format unsupported: device artifact version 1 must be \
         recompiled with the ML-DSA-65 version 2 format"
    )]
    LegacySignatureFormat,
    #[error("unsupported device artifact signature profile")]
    UnsupportedSignatureProfile,
    #[error("device artifact runtime ABI {found} is incompatible with {expected}")]
    RuntimeAbi { found: u32, expected: u32 },
    #[error("device artifact spec digest does not match its payload")]
    DigestMismatch,
    #[error("device artifact device id does not match its spec")]
    DeviceIdMismatch,
    #[error("device artifact is unsigned but a signature is required")]
    MissingSignature,
    #[error("device artifact signer key id is invalid")]
    InvalidSignerKeyId,
    #[error("device artifact signature encoding is invalid")]
    MalformedSignatureEncoding,
    #[error("device artifact signature verification failed")]
    BadSignature,
    #[error("could not create a Device IR signature")]
    SigningFailed,
    #[error("device artifact is signed by untrusted key '{0}'")]
    UnknownSigner(String),
    #[error("trusted device artifact key '{key_id}' is malformed")]
    MalformedTrustedKey { key_id: String },
    #[error("trusted device artifact key '{key_id}' has invalid validity bounds")]
    InvalidKeyValidity { key_id: String },
    #[error("device artifact signer key '{0}' has been revoked")]
    RevokedSigner(String),
    #[error("device artifact signature has been revoked")]
    RevokedSignature,
    #[error("device artifact signer key '{key_id}' is not valid before {not_before}")]
    SignerNotYetValid { key_id: String, not_before: u64 },
    #[error("device artifact signer key '{key_id}' expired at {not_after}")]
    SignerExpired { key_id: String, not_after: u64 },
    #[error("revoked device artifact signature encoding is invalid")]
    MalformedRevokedSignature,
    #[error("device catalog manifest version {0} is unsupported")]
    CatalogFormatVersion(u32),
    #[error("device catalog manifest device id '{0}' is invalid")]
    InvalidCatalogDeviceId(String),
    #[error("device catalog manifest entry digest is invalid")]
    CatalogEntryDigest,
    #[error("device catalog manifest contains duplicate device id '{0}'")]
    DuplicateCatalogDevice(String),
    #[error("device catalog manifest does not list the embedded artifact '{0}'")]
    CatalogEntryMissing(String),
    #[error("device catalog manifest lists an unexpected artifact '{0}'")]
    CatalogEntryUnexpected(String),
    #[error(
        "device catalog manifest digest for '{device_id}' does not match the embedded artifact"
    )]
    CatalogDigestMismatch { device_id: String },
    #[error("device catalog manifest is unsigned but a catalog signature is required")]
    MissingCatalogSignature,
    #[error("device catalog manifest signature verification failed")]
    BadCatalogSignature,
    #[error("device catalog manifest signature encoding is invalid")]
    MalformedCatalogSignatureEncoding,
    #[error("device IR trust configuration is invalid: {0}")]
    TrustConfiguration(String),
}

pub fn compile(spec: &DeviceSpec) -> Result<Vec<u8>, ArtifactError> {
    validate(spec, ValidationLimits::default()).map_err(|ds| {
        ArtifactError::InvalidSpec(
            ds.into_iter()
                .map(|d| format!("{}: {}", d.path, d.message))
                .collect::<Vec<_>>()
                .join("; "),
        )
    })?;
    let canonical = serde_json::to_vec(spec)?;
    if canonical.len() > MAX_ARTIFACT_BYTES {
        return Err(ArtifactError::TooLarge);
    }
    let artifact = CompiledArtifact {
        artifact_version: DEVICE_ARTIFACT_VERSION,
        runtime_abi: DEVICE_RUNTIME_ABI,
        device_id: spec.id.clone(),
        spec_digest: blake3::hash(&canonical).to_hex().to_string(),
        spec: spec.clone(),
        signature: None,
    };
    let bytes = serde_json::to_vec(&artifact)?;
    if bytes.len() > MAX_ARTIFACT_BYTES {
        return Err(ArtifactError::TooLarge);
    }
    Ok(bytes)
}

pub fn decode_artifact(bytes: &[u8]) -> Result<CompiledArtifact, ArtifactError> {
    if bytes.len() > MAX_ARTIFACT_BYTES {
        return Err(ArtifactError::TooLarge);
    }
    // Detect the pre-ML-DSA format before deserializing the whole envelope so
    // legacy artifacts always get the typed compatibility error.
    #[derive(Deserialize)]
    struct VersionProbe {
        artifact_version: u32,
    }
    if let Ok(probe) = serde_json::from_slice::<VersionProbe>(bytes) {
        if probe.artifact_version == LEGACY_DEVICE_ARTIFACT_VERSION {
            return Err(ArtifactError::LegacySignatureFormat);
        }
    }
    let artifact: CompiledArtifact = serde_json::from_slice(bytes)?;
    validate_artifact(&artifact)?;
    Ok(artifact)
}

/// Attach an ML-DSA-65 signature over the artifact identity fields.
///
/// The 32-byte `seed` is an ML-DSA-65 key-generation seed, matching the key
/// material accepted by `ozma-device-sign`. The seed is never serialized.
pub fn sign_artifact(
    artifact: &mut CompiledArtifact,
    signer_key_id: &str,
    seed: &[u8; 32],
    signed_at: Option<u64>,
) -> Result<(), ArtifactError> {
    validate_artifact(artifact)?;
    let profile = SignatureProfile::MlDsa65V1;
    let payload = artifact_signing_payload(artifact, profile, signer_key_id, signed_at)?;
    artifact.signature = Some(ArtifactSignature {
        profile,
        signer_key_id: signer_key_id.to_owned(),
        signature_hex: sign_payload(seed, &payload)?,
        signed_at,
    });
    Ok(())
}

/// Derive the raw ML-DSA-65 public key for a 32-byte seed.
pub fn signing_public_key(
    seed: &[u8; 32],
) -> Result<[u8; SIGNING_PUBLIC_KEY_BYTES], ArtifactError> {
    let key = PqdsaKeyPair::from_seed(&ML_DSA_65_SIGNING, seed)
        .map_err(|_| ArtifactError::SigningFailed)?;
    key.public_key()
        .as_ref()
        .try_into()
        .map_err(|_| ArtifactError::SigningFailed)
}

fn sign_payload(seed: &[u8; 32], payload: &[u8]) -> Result<String, ArtifactError> {
    let key = PqdsaKeyPair::from_seed(&ML_DSA_65_SIGNING, seed)
        .map_err(|_| ArtifactError::SigningFailed)?;
    let mut signature = [0; SIGNATURE_BYTES];
    key.sign(payload, &mut signature)
        .map_err(|_| ArtifactError::SigningFailed)?;
    Ok(encode_hex(&signature))
}

/// Canonical, domain-separated bytes covered by the signature.
///
/// Layout: `domain || 0x00 || signature_suite (u8) ||
/// artifact_version (u32 BE) || runtime_abi (u32 BE) ||
/// len(device_id) (u32 BE) || device_id || spec_digest (32 raw bytes) ||
/// len(key_id) (u32 BE) || key_id || signed_at_present (u8) ||
/// signed_at (u64 BE when present)`.
pub fn artifact_signing_payload(
    artifact: &CompiledArtifact,
    profile: SignatureProfile,
    signer_key_id: &str,
    signed_at: Option<u64>,
) -> Result<Vec<u8>, ArtifactError> {
    if !is_valid_signer_key_id(signer_key_id) {
        return Err(ArtifactError::InvalidSignerKeyId);
    }
    let suite = profile
        .suite_byte()
        .ok_or(ArtifactError::UnsupportedSignatureProfile)?;
    let digest = decode_hex::<32>(&artifact.spec_digest).ok_or(ArtifactError::DigestMismatch)?;
    let mut payload = Vec::with_capacity(
        ARTIFACT_SIGNATURE_DOMAIN.len()
            + 1
            + 1
            + 4
            + 4
            + 4
            + artifact.device_id.len()
            + 32
            + 4
            + signer_key_id.len()
            + 9,
    );
    payload.extend_from_slice(ARTIFACT_SIGNATURE_DOMAIN);
    payload.push(0);
    payload.push(suite);
    payload.extend_from_slice(&artifact.artifact_version.to_be_bytes());
    payload.extend_from_slice(&artifact.runtime_abi.to_be_bytes());
    payload.extend_from_slice(&(artifact.device_id.len() as u32).to_be_bytes());
    payload.extend_from_slice(artifact.device_id.as_bytes());
    payload.extend_from_slice(&digest);
    payload.extend_from_slice(&(signer_key_id.len() as u32).to_be_bytes());
    payload.extend_from_slice(signer_key_id.as_bytes());
    match signed_at {
        Some(timestamp) => {
            payload.push(1);
            payload.extend_from_slice(&timestamp.to_be_bytes());
        }
        None => payload.push(0),
    }
    Ok(payload)
}

impl CompiledArtifact {
    /// Verify the envelope against a trust store. The spec digest is
    /// revalidated first, then revocation, signer key id, validity bounds and
    /// finally the signature. Revoked keys are rejected even when they remain
    /// in `trusted_keys`. `now` is Unix seconds.
    pub fn verify_signature(
        &self,
        trusted_keys: &BTreeMap<String, TrustedKey>,
        revoked_keys: &BTreeSet<String>,
        revoked_signatures: &BTreeSet<[u8; SIGNATURE_BYTES]>,
        now: u64,
    ) -> Result<(), ArtifactError> {
        validate_artifact(self)?;
        let envelope = self
            .signature
            .as_ref()
            .ok_or(ArtifactError::MissingSignature)?;
        match envelope.profile {
            SignatureProfile::MlDsa65V1 => {}
            SignatureProfile::Unsupported => {
                return Err(ArtifactError::UnsupportedSignatureProfile)
            }
        }
        if revoked_keys.contains(&envelope.signer_key_id) {
            return Err(ArtifactError::RevokedSigner(envelope.signer_key_id.clone()));
        }
        let signature = decode_signature(&envelope.signature_hex)?;
        if revoked_signatures.contains(&signature) {
            return Err(ArtifactError::RevokedSignature);
        }
        let trusted = trusted_keys
            .get(&envelope.signer_key_id)
            .ok_or_else(|| ArtifactError::UnknownSigner(envelope.signer_key_id.clone()))?;
        if let Some(not_before) = trusted.not_before {
            if now < not_before {
                return Err(ArtifactError::SignerNotYetValid {
                    key_id: envelope.signer_key_id.clone(),
                    not_before,
                });
            }
        }
        if let Some(not_after) = trusted.not_after {
            if now > not_after {
                return Err(ArtifactError::SignerExpired {
                    key_id: envelope.signer_key_id.clone(),
                    not_after,
                });
            }
        }
        let payload = artifact_signing_payload(
            self,
            envelope.profile,
            &envelope.signer_key_id,
            envelope.signed_at,
        )?;
        UnparsedPublicKey::new(&ML_DSA_65, &trusted.public_key)
            .verify(&payload, &signature)
            .map_err(|_| ArtifactError::BadSignature)
    }
}

/// Parse one `KEY_ID=hex-public-key[@not-before[@not-after]]` entry from CLI
/// or environment config. Bounds are inclusive Unix seconds; omit either side
/// for an open-ended rotation overlap.
pub fn parse_trusted_key(spec: &str) -> Result<(String, TrustedKey), ArtifactError> {
    let (key_id, rest) =
        spec.split_once('=')
            .ok_or_else(|| ArtifactError::MalformedTrustedKey {
                key_id: spec.trim().to_owned(),
            })?;
    let key_id = key_id.trim();
    if !is_valid_signer_key_id(key_id) {
        return Err(ArtifactError::MalformedTrustedKey {
            key_id: key_id.to_owned(),
        });
    }
    let mut fields = rest.trim().split('@');
    let key_hex = fields.next().unwrap_or_default();
    let not_before =
        match fields.next() {
            Some(value) => Some(parse_unix_seconds(value).ok_or_else(|| {
                ArtifactError::MalformedTrustedKey {
                    key_id: key_id.to_owned(),
                }
            })?),
            None => None,
        };
    let not_after =
        match fields.next() {
            Some(value) => Some(parse_unix_seconds(value).ok_or_else(|| {
                ArtifactError::MalformedTrustedKey {
                    key_id: key_id.to_owned(),
                }
            })?),
            None => None,
        };
    if fields.next().is_some() {
        return Err(ArtifactError::MalformedTrustedKey {
            key_id: key_id.to_owned(),
        });
    }
    if matches!((not_before, not_after), (Some(start), Some(end)) if start > end) {
        return Err(ArtifactError::InvalidKeyValidity {
            key_id: key_id.to_owned(),
        });
    }
    let key = decode_hex::<SIGNING_PUBLIC_KEY_BYTES>(key_hex.trim()).ok_or_else(|| {
        ArtifactError::MalformedTrustedKey {
            key_id: key_id.to_owned(),
        }
    })?;
    Ok((
        key_id.to_owned(),
        TrustedKey {
            public_key: key,
            not_before,
            not_after,
        },
    ))
}

/// Parse one revoked key id. Revocation accepts the same id alphabet as a
/// trusted key so it can be supplied before or after rotation.
pub fn parse_revoked_key(key_id: &str) -> Result<String, ArtifactError> {
    let key_id = key_id.trim();
    if !is_valid_signer_key_id(key_id) {
        return Err(ArtifactError::MalformedTrustedKey {
            key_id: key_id.to_owned(),
        });
    }
    Ok(key_id.to_owned())
}

/// Parse one revoked ML-DSA-65 signature from hex.
pub fn parse_revoked_signature(encoded: &str) -> Result<[u8; SIGNATURE_BYTES], ArtifactError> {
    decode_hex::<SIGNATURE_BYTES>(encoded.trim()).ok_or(ArtifactError::MalformedRevokedSignature)
}

/// Parse a decimal Unix-second validity bound.
fn parse_unix_seconds(value: &str) -> Option<u64> {
    let value = value.trim();
    if value.is_empty() {
        return None;
    }
    value.parse().ok()
}

/// Attach an ML-DSA-65 signature over the catalog manifest identity fields.
pub fn sign_catalog_manifest(
    manifest: &mut CatalogManifest,
    signer_key_id: &str,
    seed: &[u8; 32],
    signed_at: Option<u64>,
) -> Result<(), ArtifactError> {
    validate_catalog_manifest(manifest)?;
    let profile = SignatureProfile::MlDsa65V1;
    let payload = catalog_signing_payload(manifest, profile, signer_key_id, signed_at)?;
    manifest.signature = Some(CatalogSignature {
        profile,
        signer_key_id: signer_key_id.to_owned(),
        signature_hex: sign_payload(seed, &payload)?,
        signed_at,
    });
    Ok(())
}

/// Canonical, domain-separated bytes covered by a catalog signature.
///
/// Layout: `domain || 0x00 || signature_suite (u8) ||
/// manifest_version (u32 BE) || entry_count (u32 BE) ||
/// for each entry: len(device_id) (u32 BE) || device_id ||
/// spec_digest (32 raw bytes) || len(key_id) (u32 BE) || key_id ||
/// signed_at_present (u8) || signed_at (u64 BE when present)`.
pub fn catalog_signing_payload(
    manifest: &CatalogManifest,
    profile: SignatureProfile,
    signer_key_id: &str,
    signed_at: Option<u64>,
) -> Result<Vec<u8>, ArtifactError> {
    validate_catalog_manifest(manifest)?;
    if !is_valid_signer_key_id(signer_key_id) {
        return Err(ArtifactError::InvalidSignerKeyId);
    }
    let suite = profile
        .suite_byte()
        .ok_or(ArtifactError::UnsupportedSignatureProfile)?;
    let mut payload = Vec::new();
    payload.extend_from_slice(CATALOG_SIGNATURE_DOMAIN);
    payload.push(0);
    payload.push(suite);
    payload.extend_from_slice(&manifest.manifest_version.to_be_bytes());
    payload.extend_from_slice(&(manifest.artifacts.len() as u32).to_be_bytes());
    for entry in &manifest.artifacts {
        let digest =
            decode_hex::<32>(&entry.spec_digest).ok_or(ArtifactError::CatalogEntryDigest)?;
        payload.extend_from_slice(&(entry.device_id.len() as u32).to_be_bytes());
        payload.extend_from_slice(entry.device_id.as_bytes());
        payload.extend_from_slice(&digest);
    }
    payload.extend_from_slice(&(signer_key_id.len() as u32).to_be_bytes());
    payload.extend_from_slice(signer_key_id.as_bytes());
    match signed_at {
        Some(timestamp) => {
            payload.push(1);
            payload.extend_from_slice(&timestamp.to_be_bytes());
        }
        None => payload.push(0),
    }
    Ok(payload)
}

/// Decode and structurally validate a catalog manifest.
pub fn decode_catalog_manifest(bytes: &[u8]) -> Result<CatalogManifest, ArtifactError> {
    if bytes.len() > MAX_ARTIFACT_BYTES {
        return Err(ArtifactError::TooLarge);
    }
    let manifest: CatalogManifest = serde_json::from_slice(bytes)?;
    validate_catalog_manifest(&manifest)?;
    Ok(manifest)
}

impl CatalogManifest {
    /// Verify the envelope against a trust store. Revocation and validity
    /// semantics match [`CompiledArtifact::verify_signature`].
    pub fn verify_signature(
        &self,
        trusted_keys: &BTreeMap<String, TrustedKey>,
        revoked_keys: &BTreeSet<String>,
        revoked_signatures: &BTreeSet<[u8; SIGNATURE_BYTES]>,
        now: u64,
    ) -> Result<(), ArtifactError> {
        validate_catalog_manifest(self)?;
        let envelope = self
            .signature
            .as_ref()
            .ok_or(ArtifactError::MissingCatalogSignature)?;
        match envelope.profile {
            SignatureProfile::MlDsa65V1 => {}
            SignatureProfile::Unsupported => {
                return Err(ArtifactError::UnsupportedSignatureProfile)
            }
        }
        if revoked_keys.contains(&envelope.signer_key_id) {
            return Err(ArtifactError::RevokedSigner(envelope.signer_key_id.clone()));
        }
        let signature = decode_catalog_signature(&envelope.signature_hex)?;
        if revoked_signatures.contains(&signature) {
            return Err(ArtifactError::RevokedSignature);
        }
        let trusted = trusted_keys
            .get(&envelope.signer_key_id)
            .ok_or_else(|| ArtifactError::UnknownSigner(envelope.signer_key_id.clone()))?;
        if let Some(not_before) = trusted.not_before {
            if now < not_before {
                return Err(ArtifactError::SignerNotYetValid {
                    key_id: envelope.signer_key_id.clone(),
                    not_before,
                });
            }
        }
        if let Some(not_after) = trusted.not_after {
            if now > not_after {
                return Err(ArtifactError::SignerExpired {
                    key_id: envelope.signer_key_id.clone(),
                    not_after,
                });
            }
        }
        let payload = catalog_signing_payload(
            self,
            envelope.profile,
            &envelope.signer_key_id,
            envelope.signed_at,
        )?;
        UnparsedPublicKey::new(&ML_DSA_65, &trusted.public_key)
            .verify(&payload, &signature)
            .map_err(|_| ArtifactError::BadCatalogSignature)
    }

    /// Check that this manifest describes exactly the supplied embedded
    /// artifacts by device id and spec digest.
    pub fn verify_artifacts(&self, artifacts: &[CompiledArtifact]) -> Result<(), ArtifactError> {
        validate_catalog_manifest(self)?;
        if self.artifacts.len() != artifacts.len() {
            let known: BTreeSet<&str> = self
                .artifacts
                .iter()
                .map(|entry| entry.device_id.as_str())
                .collect();
            for artifact in artifacts {
                if !known.contains(artifact.device_id.as_str()) {
                    return Err(ArtifactError::CatalogEntryMissing(
                        artifact.device_id.clone(),
                    ));
                }
            }
        }
        let entries: BTreeMap<&str, &str> = self
            .artifacts
            .iter()
            .map(|entry| (entry.device_id.as_str(), entry.spec_digest.as_str()))
            .collect();
        for artifact in artifacts {
            match entries.get(artifact.device_id.as_str()) {
                Some(digest) if *digest == artifact.spec_digest => {}
                Some(_) => {
                    return Err(ArtifactError::CatalogDigestMismatch {
                        device_id: artifact.device_id.clone(),
                    })
                }
                None => {
                    return Err(ArtifactError::CatalogEntryMissing(
                        artifact.device_id.clone(),
                    ))
                }
            }
        }
        for entry in &self.artifacts {
            if !artifacts
                .iter()
                .any(|artifact| artifact.device_id == entry.device_id)
            {
                return Err(ArtifactError::CatalogEntryUnexpected(
                    entry.device_id.clone(),
                ));
            }
        }
        Ok(())
    }
}

fn validate_catalog_manifest(manifest: &CatalogManifest) -> Result<(), ArtifactError> {
    if manifest.manifest_version != CATALOG_MANIFEST_VERSION {
        return Err(ArtifactError::CatalogFormatVersion(
            manifest.manifest_version,
        ));
    }
    let mut seen = BTreeSet::new();
    for entry in &manifest.artifacts {
        if !is_valid_signer_key_id(&entry.device_id) {
            return Err(ArtifactError::InvalidCatalogDeviceId(
                entry.device_id.clone(),
            ));
        }
        if decode_hex::<32>(&entry.spec_digest).is_none() {
            return Err(ArtifactError::CatalogEntryDigest);
        }
        if !seen.insert(entry.device_id.as_str()) {
            return Err(ArtifactError::DuplicateCatalogDevice(
                entry.device_id.clone(),
            ));
        }
    }
    if let Some(envelope) = &manifest.signature {
        if envelope.profile.suite_byte().is_none() {
            return Err(ArtifactError::UnsupportedSignatureProfile);
        }
        if !is_valid_signer_key_id(&envelope.signer_key_id) {
            return Err(ArtifactError::InvalidSignerKeyId);
        }
        decode_catalog_signature(&envelope.signature_hex)?;
    }
    Ok(())
}

fn decode_catalog_signature(encoded: &str) -> Result<[u8; SIGNATURE_BYTES], ArtifactError> {
    decode_hex::<SIGNATURE_BYTES>(encoded).ok_or(ArtifactError::MalformedCatalogSignatureEncoding)
}

/// Key ids follow the `ozma-component` release-signing convention.
pub fn is_valid_signer_key_id(key_id: &str) -> bool {
    !key_id.is_empty()
        && key_id.len() <= MAX_SIGNER_KEY_ID_BYTES
        && key_id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
}

fn validate_artifact(artifact: &CompiledArtifact) -> Result<(), ArtifactError> {
    if artifact.artifact_version == LEGACY_DEVICE_ARTIFACT_VERSION {
        return Err(ArtifactError::LegacySignatureFormat);
    }
    if artifact.artifact_version != DEVICE_ARTIFACT_VERSION {
        return Err(ArtifactError::FormatVersion(artifact.artifact_version));
    }
    if artifact.runtime_abi != DEVICE_RUNTIME_ABI {
        return Err(ArtifactError::RuntimeAbi {
            found: artifact.runtime_abi,
            expected: DEVICE_RUNTIME_ABI,
        });
    }
    if artifact.device_id != artifact.spec.id {
        return Err(ArtifactError::DeviceIdMismatch);
    }
    validate(&artifact.spec, ValidationLimits::default()).map_err(|ds| {
        ArtifactError::InvalidSpec(
            ds.into_iter()
                .map(|d| format!("{}: {}", d.path, d.message))
                .collect::<Vec<_>>()
                .join("; "),
        )
    })?;
    let canonical = serde_json::to_vec(&artifact.spec)?;
    if blake3::hash(&canonical).to_hex().as_str() != artifact.spec_digest
        && !matches_pre_firmware_digest(&artifact.spec, &artifact.spec_digest)?
    {
        return Err(ArtifactError::DigestMismatch);
    }
    if let Some(envelope) = &artifact.signature {
        if envelope.profile.suite_byte().is_none() {
            return Err(ArtifactError::UnsupportedSignatureProfile);
        }
        if !is_valid_signer_key_id(&envelope.signer_key_id) {
            return Err(ArtifactError::InvalidSignerKeyId);
        }
        decode_signature(&envelope.signature_hex)?;
    }
    Ok(())
}

fn matches_pre_firmware_digest(spec: &DeviceSpec, digest: &str) -> Result<bool, ArtifactError> {
    use crate::model::FirmwareReference;
    use serde::ser::SerializeStruct;

    if spec.firmware != FirmwareReference::default() {
        return Ok(false);
    }

    // Version 2 artifacts written before firmware provenance omit that field.
    // Reproduce the original ordered serialization only for empty provenance;
    // any actual provenance must be covered by the current digest.
    struct PreFirmwareSpec<'a>(&'a DeviceSpec);

    impl Serialize for PreFirmwareSpec<'_> {
        fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
            // Exhaustive so any new field forces a compatibility decision.
            let DeviceSpec {
                ir_version,
                id,
                name,
                provenance,
                buses,
                program,
                planning,
                firmware: _,
                evidence,
                outputs,
                limits,
            } = self.0;
            let mut state = serializer.serialize_struct("DeviceSpec", 10)?;
            state.serialize_field("ir_version", ir_version)?;
            state.serialize_field("id", id)?;
            state.serialize_field("name", name)?;
            state.serialize_field("provenance", provenance)?;
            state.serialize_field("buses", buses)?;
            state.serialize_field("program", program)?;
            state.serialize_field("planning", planning)?;
            state.serialize_field("evidence", evidence)?;
            state.serialize_field("outputs", outputs)?;
            state.serialize_field("limits", limits)?;
            state.end()
        }
    }

    let canonical = serde_json::to_vec(&PreFirmwareSpec(spec))?;
    Ok(blake3::hash(&canonical).to_hex().as_str() == digest)
}

fn decode_signature(encoded: &str) -> Result<[u8; SIGNATURE_BYTES], ArtifactError> {
    decode_hex::<SIGNATURE_BYTES>(encoded).ok_or(ArtifactError::MalformedSignatureEncoding)
}

/// Parse a hex-encoded, 32-byte ML-DSA key-generation seed.
pub fn parse_signing_seed(encoded: &str) -> Result<[u8; 32], &'static str> {
    decode_hex(encoded.trim()).ok_or("expected a 32-byte ML-DSA seed (64 hex characters)")
}

fn decode_hex<const N: usize>(encoded: &str) -> Option<[u8; N]> {
    if encoded.len() != N * 2 {
        return None;
    }
    let mut result = [0u8; N];
    let bytes = encoded.as_bytes();
    for (index, slot) in result.iter_mut().enumerate() {
        let pair = index * 2;
        *slot = (hex_nibble(bytes[pair])? << 4) | hex_nibble(bytes[pair + 1])?;
    }
    Some(result)
}

fn hex_nibble(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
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

#[cfg(test)]
mod tests {
    use super::*;

    const SEED: [u8; 32] = [7u8; 32];
    const OTHER_SEED: [u8; 32] = [8u8; 32];
    const KEY_ID: &str = "ozma-dev-test-1";
    const SIGNED_AT: u64 = 1_766_000_000;
    const NOW: u64 = SIGNED_AT + 10;

    fn artifact() -> CompiledArtifact {
        let spec: DeviceSpec =
            serde_json::from_str(include_str!("../../examples/device/si7021.device.json")).unwrap();
        decode_artifact(&compile(&spec).unwrap()).unwrap()
    }

    fn signed() -> (CompiledArtifact, BTreeMap<String, TrustedKey>) {
        let mut artifact = artifact();
        sign_artifact(&mut artifact, KEY_ID, &SEED, Some(SIGNED_AT)).unwrap();
        let mut trusted = BTreeMap::new();
        trusted.insert(
            KEY_ID.to_owned(),
            TrustedKey::new(signing_public_key(&SEED).unwrap()),
        );
        (artifact, trusted)
    }

    fn verify(
        artifact: &CompiledArtifact,
        trusted: &BTreeMap<String, TrustedKey>,
    ) -> Result<(), ArtifactError> {
        artifact.verify_signature(trusted, &BTreeSet::new(), &BTreeSet::new(), NOW)
    }

    #[test]
    fn unsigned_artifacts_still_decode_without_an_envelope() {
        let bytes = serde_json::to_vec(&artifact()).unwrap();
        let text = String::from_utf8(bytes).unwrap();
        assert!(!text.contains("\"signature\""));
        let decoded = decode_artifact(text.as_bytes()).unwrap();
        assert!(decoded.signature.is_none());
        assert!(matches!(
            decoded.verify_signature(&BTreeMap::new(), &BTreeSet::new(), &BTreeSet::new(), NOW),
            Err(ArtifactError::MissingSignature)
        ));
    }

    #[test]
    fn sign_and_verify_round_trip_through_serialized_artifact() {
        let (artifact, trusted) = signed();
        let bytes = serde_json::to_vec(&artifact).unwrap();
        assert!(String::from_utf8_lossy(&bytes).contains("\"signature\""));
        let decoded = decode_artifact(&bytes).unwrap();
        let envelope = decoded.signature.as_ref().unwrap();
        assert_eq!(envelope.signer_key_id, KEY_ID);
        assert_eq!(envelope.signed_at, Some(SIGNED_AT));
        verify(&decoded, &trusted).unwrap();
    }

    #[test]
    fn rejects_missing_and_unknown_signature_profiles() {
        let (artifact, trusted) = signed();
        let mut encoded = serde_json::to_value(&artifact).unwrap();
        encoded["signature"]["profile"] = serde_json::json!("ed25519");
        assert!(matches!(
            decode_artifact(&serde_json::to_vec(&encoded).unwrap()),
            Err(ArtifactError::UnsupportedSignatureProfile)
        ));

        let mut confused = artifact.clone();
        confused.signature.as_mut().unwrap().profile = SignatureProfile::Unsupported;
        assert!(matches!(
            verify(&confused, &trusted),
            Err(ArtifactError::UnsupportedSignatureProfile)
        ));

        encoded["signature"]
            .as_object_mut()
            .unwrap()
            .remove("profile");
        assert!(decode_artifact(&serde_json::to_vec(&encoded).unwrap()).is_err());
    }

    #[test]
    fn legacy_version_one_artifacts_are_rejected_with_a_typed_error() {
        let mut encoded = serde_json::to_value(artifact()).unwrap();
        encoded["artifact_version"] = serde_json::json!(1);
        assert!(matches!(
            decode_artifact(&serde_json::to_vec(&encoded).unwrap()),
            Err(ArtifactError::LegacySignatureFormat)
        ));
        let mut legacy = artifact();
        legacy.artifact_version = 1;
        assert!(matches!(
            sign_artifact(&mut legacy, KEY_ID, &SEED, Some(SIGNED_AT)),
            Err(ArtifactError::LegacySignatureFormat)
        ));
    }

    #[test]
    fn tampered_spec_digest_is_rejected_before_the_signature() {
        let (mut artifact, _trusted) = signed();
        artifact.spec_digest = "0".repeat(64);
        artifact.signature.as_mut().unwrap().signature_hex = "0".repeat(SIGNATURE_BYTES * 2);
        let bytes = serde_json::to_vec(&artifact).unwrap();
        assert!(matches!(
            decode_artifact(&bytes),
            Err(ArtifactError::DigestMismatch)
        ));
    }

    #[test]
    fn tampered_spec_is_rejected_as_a_digest_mismatch() {
        let (mut artifact, _) = signed();
        artifact.spec.name.push_str(" tampered");
        let bytes = serde_json::to_vec(&artifact).unwrap();
        assert!(matches!(
            decode_artifact(&bytes),
            Err(ArtifactError::DigestMismatch)
        ));
    }

    #[test]
    fn tampered_signature_is_rejected() {
        let (mut artifact, trusted) = signed();
        let original = artifact.signature.as_ref().unwrap().signature_hex.clone();
        let replacement = if original.starts_with("00") {
            "01"
        } else {
            "00"
        };
        artifact.signature.as_mut().unwrap().signature_hex =
            format!("{replacement}{}", &original[2..]);
        let bytes = serde_json::to_vec(&artifact).unwrap();
        let decoded = decode_artifact(&bytes).unwrap();
        assert!(matches!(
            verify(&decoded, &trusted),
            Err(ArtifactError::BadSignature)
        ));
    }

    #[test]
    fn tampered_signed_at_is_rejected() {
        let (mut artifact, trusted) = signed();
        artifact.signature.as_mut().unwrap().signed_at = Some(SIGNED_AT + 1);
        let bytes = serde_json::to_vec(&artifact).unwrap();
        let decoded = decode_artifact(&bytes).unwrap();
        assert!(matches!(
            verify(&decoded, &trusted),
            Err(ArtifactError::BadSignature)
        ));
    }

    #[test]
    fn rewriting_the_key_id_breaks_the_signature() {
        let (mut artifact, mut trusted) = signed();
        trusted.insert(
            "other-key".to_owned(),
            TrustedKey::new(signing_public_key(&SEED).unwrap()),
        );
        artifact.signature.as_mut().unwrap().signer_key_id = "other-key".to_owned();
        let bytes = serde_json::to_vec(&artifact).unwrap();
        let decoded = decode_artifact(&bytes).unwrap();
        assert!(matches!(
            verify(&decoded, &trusted),
            Err(ArtifactError::BadSignature)
        ));
    }

    #[test]
    fn unknown_signer_is_rejected() {
        let (artifact, _) = signed();
        let mut trusted = BTreeMap::new();
        trusted.insert(
            "some-other-key".to_owned(),
            TrustedKey::new(signing_public_key(&[9u8; 32]).unwrap()),
        );
        assert!(matches!(
            verify(&artifact, &trusted),
            Err(ArtifactError::UnknownSigner(key)) if key == KEY_ID
        ));
    }

    #[test]
    fn malformed_signature_encoding_is_rejected_during_decode() {
        let (mut artifact, _) = signed();
        artifact.signature.as_mut().unwrap().signature_hex = "abcd".to_owned();
        let bytes = serde_json::to_vec(&artifact).unwrap();
        assert!(matches!(
            decode_artifact(&bytes),
            Err(ArtifactError::MalformedSignatureEncoding)
        ));
    }

    fn pinned_fixture() -> (CompiledArtifact, BTreeMap<String, TrustedKey>) {
        const FIXTURE_KEY_ID: &str = "ozma-vector-key-1";
        let raw = include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../tests/fixtures/crypto/device-ir/si7021.signed.device-artifact.json"
        ));
        let artifact = decode_artifact(raw.as_bytes()).expect("decode pinned artifact");
        let public_key = include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../tests/fixtures/crypto/device-ir/ozma-vector-key-1.pub.hex"
        ))
        .trim();
        let (key_id, trusted) =
            parse_trusted_key(&format!("{FIXTURE_KEY_ID}={public_key}")).expect("trusted key");
        assert_eq!(key_id, FIXTURE_KEY_ID);
        assert_eq!(
            trusted.public_key,
            signing_public_key(&SEED).unwrap(),
            "pinned public key must match the documented test seed"
        );
        (artifact, BTreeMap::from([(key_id, trusted)]))
    }

    #[test]
    fn pinned_ml_dsa_fixture_verifies_and_rejects_tampering() {
        const FIXTURE_KEY_ID: &str = "ozma-vector-key-1";
        const FIXTURE_SIGNED_AT: u64 = 1_766_000_000;
        let (artifact, trusted) = pinned_fixture();
        let envelope = artifact.signature.as_ref().expect("signature envelope");
        assert_eq!(artifact.device_id, "si7021");
        assert_eq!(envelope.signer_key_id, FIXTURE_KEY_ID);
        assert_eq!(envelope.signed_at, Some(FIXTURE_SIGNED_AT));
        verify(&artifact, &trusted).expect("pinned fixture verifies");

        let mut tampered = artifact.clone();
        tampered.spec.firmware = serde_json::from_value(serde_json::json!({
            "flash_methods": [{
                "id": "vendor_ota",
                "kind": "vendor_ota",
                "description": "A valid firmware method absent from the signed fixture"
            }]
        }))
        .unwrap();
        assert!(matches!(
            verify(&tampered, &trusted),
            Err(ArtifactError::DigestMismatch)
        ));

        let current = decode_artifact(&compile(&tampered.spec).unwrap()).unwrap();
        assert_eq!(current.spec.firmware, tampered.spec.firmware);

        let mut tampered = artifact.clone();
        tampered.signature.as_mut().unwrap().signed_at = Some(FIXTURE_SIGNED_AT + 1);
        assert!(matches!(
            verify(&tampered, &trusted),
            Err(ArtifactError::BadSignature)
        ));

        let mut tampered = artifact.clone();
        let original = tampered.signature.as_ref().unwrap().signature_hex.clone();
        let replacement = if original.starts_with("00") {
            "01"
        } else {
            "00"
        };
        tampered.signature.as_mut().unwrap().signature_hex =
            format!("{replacement}{}", &original[2..]);
        assert!(matches!(
            verify(&tampered, &trusted),
            Err(ArtifactError::BadSignature)
        ));

        let mut relabelled = artifact.clone();
        relabelled.signature.as_mut().unwrap().signer_key_id = "ozma-other-key".to_owned();
        let mut relabelled_trust = trusted.clone();
        relabelled_trust.insert(
            "ozma-other-key".to_owned(),
            TrustedKey::new(signing_public_key(&SEED).unwrap()),
        );
        assert!(matches!(
            verify(&relabelled, &relabelled_trust),
            Err(ArtifactError::BadSignature)
        ));

        let mut wrong_key = BTreeMap::new();
        wrong_key.insert(
            FIXTURE_KEY_ID.to_owned(),
            TrustedKey::new(signing_public_key(&OTHER_SEED).unwrap()),
        );
        assert!(matches!(
            verify(&artifact, &wrong_key),
            Err(ArtifactError::BadSignature)
        ));

        assert!(matches!(
            verify(&artifact, &BTreeMap::new()),
            Err(ArtifactError::UnknownSigner(key)) if key == FIXTURE_KEY_ID
        ));
    }

    #[test]
    fn malformed_trusted_key_config_is_rejected() {
        let key = encode_hex(&signing_public_key(&SEED).unwrap());
        assert!(parse_trusted_key(&format!("{KEY_ID}={key}")).is_ok());
        for spec in [
            "missing-separator".to_owned(),
            format!("={key}"),
            format!("{KEY_ID}=not-hex"),
            format!("{KEY_ID}={}", &key[..62]),
            "bad key id=0000000000000000000000000000000000000000000000000000000000000000"
                .to_owned(),
        ] {
            assert!(
                matches!(
                    parse_trusted_key(&spec),
                    Err(ArtifactError::MalformedTrustedKey { .. })
                ),
                "accepted malformed config {spec:?}"
            );
        }
    }

    #[test]
    fn signing_payload_binds_every_identity_field_and_profile() {
        let artifact = artifact();
        let profile = SignatureProfile::MlDsa65V1;
        let base = artifact_signing_payload(&artifact, profile, KEY_ID, Some(SIGNED_AT)).unwrap();
        assert!(base.starts_with(ARTIFACT_SIGNATURE_DOMAIN));
        assert_eq!(
            base[ARTIFACT_SIGNATURE_DOMAIN.len() + 1],
            profile.suite_byte().unwrap()
        );
        let other_key =
            artifact_signing_payload(&artifact, profile, "another-key", Some(SIGNED_AT)).unwrap();
        let other_time = artifact_signing_payload(&artifact, profile, KEY_ID, None).unwrap();
        let mut versioned = artifact.clone();
        versioned.artifact_version += 1;
        let other_version =
            artifact_signing_payload(&versioned, profile, KEY_ID, Some(SIGNED_AT)).unwrap();
        assert_ne!(base, other_key);
        assert_ne!(base, other_time);
        assert_ne!(base, other_version);
        assert!(matches!(
            artifact_signing_payload(
                &artifact,
                SignatureProfile::Unsupported,
                KEY_ID,
                Some(SIGNED_AT)
            ),
            Err(ArtifactError::UnsupportedSignatureProfile)
        ));
    }

    #[test]
    fn catalog_signing_payload_binds_the_profile() {
        let manifest = catalog_manifest();
        let base = catalog_signing_payload(
            &manifest,
            SignatureProfile::MlDsa65V1,
            KEY_ID,
            Some(SIGNED_AT),
        )
        .unwrap();
        assert_eq!(
            base[CATALOG_SIGNATURE_DOMAIN.len() + 1],
            SignatureProfile::MlDsa65V1.suite_byte().unwrap()
        );
        assert!(matches!(
            catalog_signing_payload(
                &manifest,
                SignatureProfile::Unsupported,
                KEY_ID,
                Some(SIGNED_AT)
            ),
            Err(ArtifactError::UnsupportedSignatureProfile)
        ));
    }

    #[test]
    fn legacy_key_form_has_no_validity_bounds() {
        let key = encode_hex(&signing_public_key(&SEED).unwrap());
        let (key_id, trusted) = parse_trusted_key(&format!("{KEY_ID}={key}")).unwrap();
        assert_eq!(key_id, KEY_ID);
        assert_eq!(trusted.public_key, signing_public_key(&SEED).unwrap());
        assert_eq!(trusted.not_before, None);
        assert_eq!(trusted.not_after, None);
        assert!(trusted.is_valid_at(0));
        assert!(trusted.is_valid_at(u64::MAX));
    }

    #[test]
    fn key_validity_bounds_are_parsed_as_inclusive_unix_seconds() {
        let key = encode_hex(&signing_public_key(&SEED).unwrap());
        let (_, trusted) = parse_trusted_key(&format!("{KEY_ID}={key}@100@200")).unwrap();
        assert_eq!(trusted.not_before, Some(100));
        assert_eq!(trusted.not_after, Some(200));
        assert!(trusted.is_valid_at(100));
        assert!(trusted.is_valid_at(200));
        assert!(!trusted.is_valid_at(99));
        assert!(!trusted.is_valid_at(201));

        let (_, open_ended) = parse_trusted_key(&format!("{KEY_ID}={key}@100")).unwrap();
        assert_eq!(open_ended.not_before, Some(100));
        assert_eq!(open_ended.not_after, None);

        for spec in [
            format!("{KEY_ID}={key}@"),
            format!("{KEY_ID}={key}@@200"),
            format!("{KEY_ID}={key}@tomorrow"),
            format!("{KEY_ID}={key}@100@200@300"),
        ] {
            assert!(
                matches!(
                    parse_trusted_key(&spec),
                    Err(ArtifactError::MalformedTrustedKey { .. })
                ),
                "accepted malformed validity bounds {spec:?}"
            );
        }
        assert!(matches!(
            parse_trusted_key(&format!("{KEY_ID}={key}@200@100")),
            Err(ArtifactError::InvalidKeyValidity { .. })
        ));
    }

    #[test]
    fn rotation_overlap_accepts_both_keys() {
        let (old_artifact, _) = signed();
        let mut new_artifact = artifact();
        sign_artifact(
            &mut new_artifact,
            "ozma-dev-test-2",
            &OTHER_SEED,
            Some(SIGNED_AT),
        )
        .unwrap();
        let mut trusted = BTreeMap::new();
        trusted.insert(
            KEY_ID.to_owned(),
            TrustedKey {
                public_key: signing_public_key(&SEED).unwrap(),
                not_before: None,
                not_after: Some(NOW + 60),
            },
        );
        trusted.insert(
            "ozma-dev-test-2".to_owned(),
            TrustedKey {
                public_key: signing_public_key(&OTHER_SEED).unwrap(),
                not_before: Some(NOW - 60),
                not_after: None,
            },
        );
        verify(&old_artifact, &trusted).unwrap();
        verify(&new_artifact, &trusted).unwrap();
    }

    #[test]
    fn expired_and_not_yet_valid_keys_are_rejected_with_typed_errors() {
        let (artifact, _) = signed();
        let mut trusted = BTreeMap::new();
        trusted.insert(
            KEY_ID.to_owned(),
            TrustedKey {
                public_key: signing_public_key(&SEED).unwrap(),
                not_before: None,
                not_after: Some(NOW - 1),
            },
        );
        assert!(matches!(
            verify(&artifact, &trusted),
            Err(ArtifactError::SignerExpired { key_id, not_after })
                if key_id == KEY_ID && not_after == NOW - 1
        ));

        trusted.insert(
            KEY_ID.to_owned(),
            TrustedKey {
                public_key: signing_public_key(&SEED).unwrap(),
                not_before: Some(NOW + 1),
                not_after: None,
            },
        );
        assert!(matches!(
            verify(&artifact, &trusted),
            Err(ArtifactError::SignerNotYetValid { key_id, not_before })
                if key_id == KEY_ID && not_before == NOW + 1
        ));
    }

    #[test]
    fn revoked_key_is_rejected_even_when_still_trusted() {
        let (artifact, trusted) = signed();
        let mut revoked_keys = BTreeSet::new();
        revoked_keys.insert(KEY_ID.to_owned());
        assert!(matches!(
            artifact.verify_signature(
                &trusted,
                &revoked_keys,
                &BTreeSet::new(),
                NOW
            ),
            Err(ArtifactError::RevokedSigner(key)) if key == KEY_ID
        ));
    }

    #[test]
    fn revoked_signature_is_rejected_before_key_validity() {
        let (artifact, trusted) = signed();
        let bytes =
            parse_revoked_signature(&artifact.signature.as_ref().unwrap().signature_hex).unwrap();
        let mut revoked_signatures = BTreeSet::new();
        revoked_signatures.insert(bytes);
        assert!(matches!(
            artifact.verify_signature(&trusted, &BTreeSet::new(), &revoked_signatures, NOW),
            Err(ArtifactError::RevokedSignature)
        ));
        assert!(matches!(
            parse_revoked_signature("abcd"),
            Err(ArtifactError::MalformedRevokedSignature)
        ));
        assert!(matches!(
            parse_revoked_key("bad key id"),
            Err(ArtifactError::MalformedTrustedKey { .. })
        ));
    }

    fn catalog_manifest() -> CatalogManifest {
        let artifact = artifact();
        CatalogManifest {
            manifest_version: CATALOG_MANIFEST_VERSION,
            artifacts: vec![CatalogEntry {
                device_id: artifact.device_id.clone(),
                spec_digest: artifact.spec_digest.clone(),
            }],
            signature: None,
        }
    }

    #[test]
    fn catalog_manifest_signs_and_verifies_against_embedded_artifacts() {
        let mut manifest = catalog_manifest();
        sign_catalog_manifest(&mut manifest, KEY_ID, &SEED, Some(SIGNED_AT)).unwrap();
        let bytes = serde_json::to_vec(&manifest).unwrap();
        let decoded = decode_catalog_manifest(&bytes).unwrap();
        let (_, trusted) = parse_trusted_key(&format!(
            "{KEY_ID}={}",
            encode_hex(&signing_public_key(&SEED).unwrap())
        ))
        .unwrap();
        let mut trusted_keys = BTreeMap::new();
        trusted_keys.insert(KEY_ID.to_owned(), trusted);
        decoded
            .verify_signature(&trusted_keys, &BTreeSet::new(), &BTreeSet::new(), NOW)
            .unwrap();
        decoded.verify_artifacts(&[artifact()]).unwrap();
    }

    #[test]
    fn catalog_manifest_tamper_and_missing_signature_are_rejected() {
        let mut manifest = catalog_manifest();
        sign_catalog_manifest(&mut manifest, KEY_ID, &SEED, Some(SIGNED_AT)).unwrap();
        let mut trusted_keys = BTreeMap::new();
        trusted_keys.insert(
            KEY_ID.to_owned(),
            TrustedKey::new(signing_public_key(&SEED).unwrap()),
        );

        let mut tampered = manifest.clone();
        tampered.artifacts[0].spec_digest = "0".repeat(64);
        assert!(matches!(
            tampered.verify_signature(&trusted_keys, &BTreeSet::new(), &BTreeSet::new(), NOW),
            Err(ArtifactError::BadCatalogSignature)
        ));

        let mut confused = manifest.clone();
        confused.signature.as_mut().unwrap().profile = SignatureProfile::Unsupported;
        assert!(matches!(
            confused.verify_signature(&trusted_keys, &BTreeSet::new(), &BTreeSet::new(), NOW),
            Err(ArtifactError::UnsupportedSignatureProfile)
        ));
        assert!(matches!(
            decode_catalog_manifest(&serde_json::to_vec(&confused).unwrap()),
            Err(ArtifactError::UnsupportedSignatureProfile)
        ));

        let unsigned = CatalogManifest {
            signature: None,
            ..manifest
        };
        assert!(matches!(
            unsigned.verify_signature(&trusted_keys, &BTreeSet::new(), &BTreeSet::new(), NOW),
            Err(ArtifactError::MissingCatalogSignature)
        ));
    }

    #[test]
    fn catalog_manifest_detects_missing_extra_and_digest_mismatches() {
        let artifact = artifact();
        let manifest = catalog_manifest();
        let mut missing = manifest.clone();
        missing.artifacts.clear();
        assert!(matches!(
            missing.verify_artifacts(std::slice::from_ref(&artifact)),
            Err(ArtifactError::CatalogEntryMissing(id)) if id == artifact.device_id
        ));

        let mut digest = manifest.clone();
        digest.artifacts[0].spec_digest = "0".repeat(64);
        assert!(matches!(
            digest.verify_artifacts(std::slice::from_ref(&artifact)),
            Err(ArtifactError::CatalogDigestMismatch { device_id }) if device_id == artifact.device_id
        ));

        let mut extra = manifest;
        extra.artifacts.push(CatalogEntry {
            device_id: "not-embedded".to_owned(),
            spec_digest: "0".repeat(64),
        });
        assert!(matches!(
            extra.verify_artifacts(&[artifact]),
            Err(ArtifactError::CatalogEntryUnexpected(id)) if id == "not-embedded"
        ));
    }
}
