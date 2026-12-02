// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
use crate::{validate, DeviceSpec, ValidationLimits};
use ed25519_dalek::{Signature, Signer, SigningKey, VerifyingKey};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use thiserror::Error;

pub const DEVICE_ARTIFACT_VERSION: u32 = 1;
/// Bump when runtime execution semantics or the serialized spec contract
/// changes incompatibly.
pub const DEVICE_RUNTIME_ABI: u32 = 7;
pub const MAX_ARTIFACT_BYTES: usize = 1_048_576;
pub const MAX_SIGNER_KEY_ID_BYTES: usize = 128;

/// Domain separation prefix for the Ed25519 signature over a device artifact's
/// identity fields. The encoding is specified in `docs/device-ir-artifact-signing.md`.
pub const ARTIFACT_SIGNATURE_DOMAIN: &[u8] = b"ozma.device-ir.artifact-signature.v1";

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
pub struct CompiledArtifact {
    pub artifact_version: u32,
    pub runtime_abi: u32,
    pub device_id: String,
    /// BLAKE3 of the canonical JSON serialization of `spec`.
    pub spec_digest: String,
    pub spec: DeviceSpec,
    /// Optional Ed25519 envelope. Unsigned artifacts remain decodable for
    /// development; loaders decide whether a signature is mandatory.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signature: Option<ArtifactSignature>,
}

/// Signature envelope written outside `spec`; it never changes the spec digest.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct ArtifactSignature {
    /// Opaque trust-store identifier for the Ed25519 public key.
    pub signer_key_id: String,
    /// Lowercase hex encoding of the 64-byte Ed25519 signature.
    pub signature_hex: String,
    /// Signing time as Unix seconds. Authenticated together with the artifact
    /// identity fields when present.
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
    #[error("device artifact is signed by untrusted key '{0}'")]
    UnknownSigner(String),
    #[error("trusted device artifact key '{key_id}' is malformed")]
    MalformedTrustedKey { key_id: String },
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
    let artifact: CompiledArtifact = serde_json::from_slice(bytes)?;
    validate_artifact(&artifact)?;
    Ok(artifact)
}

/// Attach an Ed25519 signature over the artifact identity fields.
///
/// The 32-byte `seed` is an Ed25519 private scalar seed, matching the key
/// material accepted by `ozma-device-sign`. The seed is never serialized.
pub fn sign_artifact(
    artifact: &mut CompiledArtifact,
    signer_key_id: &str,
    seed: &[u8; 32],
    signed_at: Option<u64>,
) -> Result<(), ArtifactError> {
    validate_artifact(artifact)?;
    let payload = artifact_signing_payload(artifact, signer_key_id, signed_at)?;
    let signing_key = SigningKey::from_bytes(seed);
    let signature: Signature = signing_key.sign(&payload);
    artifact.signature = Some(ArtifactSignature {
        signer_key_id: signer_key_id.to_owned(),
        signature_hex: encode_hex(&signature.to_bytes()),
        signed_at,
    });
    Ok(())
}

/// Derive the 32-byte Ed25519 public key for a 32-byte seed.
pub fn signing_public_key(seed: &[u8; 32]) -> [u8; 32] {
    SigningKey::from_bytes(seed).verifying_key().to_bytes()
}

/// Canonical, domain-separated bytes covered by the signature.
///
/// Layout: `domain || 0x00 || artifact_version (u32 BE) ||
/// runtime_abi (u32 BE) || len(device_id) (u32 BE) || device_id ||
/// spec_digest (32 raw bytes) || len(key_id) (u32 BE) || key_id ||
/// signed_at_present (u8) || signed_at (u64 BE when present)`.
pub fn artifact_signing_payload(
    artifact: &CompiledArtifact,
    signer_key_id: &str,
    signed_at: Option<u64>,
) -> Result<Vec<u8>, ArtifactError> {
    if !is_valid_signer_key_id(signer_key_id) {
        return Err(ArtifactError::InvalidSignerKeyId);
    }
    let digest = decode_hex::<32>(&artifact.spec_digest).ok_or(ArtifactError::DigestMismatch)?;
    let mut payload = Vec::with_capacity(
        ARTIFACT_SIGNATURE_DOMAIN.len()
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
    /// revalidated first, then the signer key id, then the signature.
    pub fn verify_signature(
        &self,
        trusted_keys: &BTreeMap<String, [u8; 32]>,
    ) -> Result<(), ArtifactError> {
        validate_artifact(self)?;
        let envelope = self
            .signature
            .as_ref()
            .ok_or(ArtifactError::MissingSignature)?;
        let key_bytes = trusted_keys
            .get(&envelope.signer_key_id)
            .ok_or_else(|| ArtifactError::UnknownSigner(envelope.signer_key_id.clone()))?;
        let verifying_key = VerifyingKey::from_bytes(key_bytes).map_err(|_| {
            ArtifactError::MalformedTrustedKey {
                key_id: envelope.signer_key_id.clone(),
            }
        })?;
        let signature = decode_signature(&envelope.signature_hex)?;
        let payload = artifact_signing_payload(self, &envelope.signer_key_id, envelope.signed_at)?;
        verifying_key
            .verify_strict(&payload, &signature)
            .map_err(|_| ArtifactError::BadSignature)
    }
}

/// Parse one `KEY_ID=64-hex-public-key` entry from CLI or environment config.
pub fn parse_trusted_key(spec: &str) -> Result<(String, [u8; 32]), ArtifactError> {
    let (key_id, key_hex) =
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
    let key =
        decode_hex::<32>(key_hex.trim()).ok_or_else(|| ArtifactError::MalformedTrustedKey {
            key_id: key_id.to_owned(),
        })?;
    VerifyingKey::from_bytes(&key).map_err(|_| ArtifactError::MalformedTrustedKey {
        key_id: key_id.to_owned(),
    })?;
    Ok((key_id.to_owned(), key))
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
    if blake3::hash(&canonical).to_hex().as_str() != artifact.spec_digest {
        return Err(ArtifactError::DigestMismatch);
    }
    if let Some(envelope) = &artifact.signature {
        if !is_valid_signer_key_id(&envelope.signer_key_id) {
            return Err(ArtifactError::InvalidSignerKeyId);
        }
        decode_signature(&envelope.signature_hex)?;
    }
    Ok(())
}

fn decode_signature(encoded: &str) -> Result<Signature, ArtifactError> {
    let bytes = decode_hex::<64>(encoded).ok_or(ArtifactError::MalformedSignatureEncoding)?;
    Ok(Signature::from_bytes(&bytes))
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
    const KEY_ID: &str = "ozma-dev-test-1";
    const SIGNED_AT: u64 = 1_766_000_000;

    fn artifact() -> CompiledArtifact {
        let spec: DeviceSpec =
            serde_json::from_str(include_str!("../../examples/device/si7021.device.json")).unwrap();
        decode_artifact(&compile(&spec).unwrap()).unwrap()
    }

    fn signed() -> (CompiledArtifact, BTreeMap<String, [u8; 32]>) {
        let mut artifact = artifact();
        sign_artifact(&mut artifact, KEY_ID, &SEED, Some(SIGNED_AT)).unwrap();
        let mut trusted = BTreeMap::new();
        trusted.insert(KEY_ID.to_owned(), signing_public_key(&SEED));
        (artifact, trusted)
    }

    #[test]
    fn unsigned_artifacts_still_decode_without_an_envelope() {
        let bytes = serde_json::to_vec(&artifact()).unwrap();
        let text = String::from_utf8(bytes).unwrap();
        assert!(!text.contains("\"signature\""));
        let decoded = decode_artifact(text.as_bytes()).unwrap();
        assert!(decoded.signature.is_none());
        assert!(matches!(
            decoded.verify_signature(&BTreeMap::new()),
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
        decoded.verify_signature(&trusted).unwrap();
    }

    #[test]
    fn tampered_spec_digest_is_rejected_before_the_signature() {
        let (mut artifact, _trusted) = signed();
        artifact.spec_digest = "0".repeat(64);
        artifact.signature.as_mut().unwrap().signature_hex = "0".repeat(128);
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
            decoded.verify_signature(&trusted),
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
            decoded.verify_signature(&trusted),
            Err(ArtifactError::BadSignature)
        ));
    }

    #[test]
    fn rewriting_the_key_id_breaks_the_signature() {
        let (mut artifact, mut trusted) = signed();
        trusted.insert("other-key".to_owned(), signing_public_key(&SEED));
        artifact.signature.as_mut().unwrap().signer_key_id = "other-key".to_owned();
        let bytes = serde_json::to_vec(&artifact).unwrap();
        let decoded = decode_artifact(&bytes).unwrap();
        assert!(matches!(
            decoded.verify_signature(&trusted),
            Err(ArtifactError::BadSignature)
        ));
    }

    #[test]
    fn unknown_signer_is_rejected() {
        let (artifact, _) = signed();
        let mut trusted = BTreeMap::new();
        trusted.insert("some-other-key".to_owned(), signing_public_key(&[9u8; 32]));
        assert!(matches!(
            artifact.verify_signature(&trusted),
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

    #[test]
    fn malformed_trusted_key_config_is_rejected() {
        let key = encode_hex(&signing_public_key(&SEED));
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
    fn signing_payload_binds_every_identity_field() {
        let artifact = artifact();
        let base = artifact_signing_payload(&artifact, KEY_ID, Some(SIGNED_AT)).unwrap();
        assert!(base.starts_with(ARTIFACT_SIGNATURE_DOMAIN));
        let other_key =
            artifact_signing_payload(&artifact, "another-key", Some(SIGNED_AT)).unwrap();
        let other_time = artifact_signing_payload(&artifact, KEY_ID, None).unwrap();
        let mut versioned = artifact.clone();
        versioned.artifact_version += 1;
        let other_version = artifact_signing_payload(&versioned, KEY_ID, Some(SIGNED_AT)).unwrap();
        assert_ne!(base, other_key);
        assert_ne!(base, other_time);
        assert_ne!(base, other_version);
    }
}
