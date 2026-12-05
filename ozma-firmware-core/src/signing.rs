//! Detached, algorithm-tagged signatures for canonical firmware manifests.
//!
//! A `firmware-manifest-v1` document remains byte-identical on disk. The
//! signature lives next to it and authenticates the compact canonical JSON of
//! the typed manifest, the signature suite and the signing key id.

use ozma_component::signing::{
    decode_signature_hex, encode_hex, sign_ml_dsa_65, v2_signing_message, SignatureAlgorithm,
    SigningTrustStore,
};
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::{FirmwareManifestV1, MAX_MANIFEST_BYTES};

/// Domain for detached firmware-manifest signatures.
pub const FIRMWARE_MANIFEST_SIGNATURE_DOMAIN: &[u8] = b"ozma.firmware.manifest-signature.v1";

/// Detached signature envelope shipped beside a canonical firmware manifest.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct FirmwareManifestSignature {
    pub signature_version: u32,
    pub signature_algorithm: SignatureAlgorithm,
    pub key_id: String,
    /// Lowercase hexadecimal signature. Ed25519 is 128 characters, ML-DSA-65
    /// is 6,618 characters.
    pub signature_hex: String,
}

#[derive(Debug, Error, PartialEq, Eq)]
pub enum ManifestSignatureError {
    #[error("firmware manifest exceeds the input limit")]
    ManifestTooLarge,
    #[error("firmware manifest is malformed or unsupported")]
    InvalidManifest,
    #[error("unsupported firmware manifest signature version {0}")]
    UnsupportedVersion(u32),
    #[error("firmware manifest signature encoding or key id is invalid")]
    InvalidEncoding,
    #[error("unknown firmware manifest signature key '{0}'")]
    UnknownKey(String),
    #[error("firmware manifest signature algorithm mismatch for key '{key_id}'")]
    AlgorithmMismatch { key_id: String },
    #[error("firmware manifest signature verification failed")]
    BadSignature,
}

/// Canonical bytes covered by a detached firmware manifest signature. The
/// manifest is parsed as the typed contract first, so whitespace and JSON key
/// order cannot change the authenticated bytes.
pub fn canonical_firmware_manifest(
    manifest_bytes: &[u8],
) -> Result<Vec<u8>, ManifestSignatureError> {
    if manifest_bytes.len() > MAX_MANIFEST_BYTES {
        return Err(ManifestSignatureError::ManifestTooLarge);
    }
    let manifest: FirmwareManifestV1 = serde_json::from_slice(manifest_bytes)
        .map_err(|_| ManifestSignatureError::InvalidManifest)?;
    if manifest.format_version != 1 {
        return Err(ManifestSignatureError::InvalidManifest);
    }
    ozma_component::canonical_json(&manifest).map_err(|_| ManifestSignatureError::InvalidManifest)
}

pub fn firmware_manifest_signing_message(
    canonical_manifest: &[u8],
    algorithm: SignatureAlgorithm,
    key_id: &str,
) -> Vec<u8> {
    v2_signing_message(
        FIRMWARE_MANIFEST_SIGNATURE_DOMAIN,
        algorithm,
        key_id,
        canonical_manifest,
    )
}

/// Verify a detached manifest signature against an injected trust store.
///
/// Neither the signature nor the trust store is loaded from the manifest
/// itself. Callers that load firmware must verify before hashing/executing
/// payloads and must keep the trust store operator-provisioned.
pub fn verify_firmware_manifest_signature(
    manifest_bytes: &[u8],
    signature: &FirmwareManifestSignature,
    trust: &SigningTrustStore,
) -> Result<(), ManifestSignatureError> {
    if signature.signature_version != 1 {
        return Err(ManifestSignatureError::UnsupportedVersion(
            signature.signature_version,
        ));
    }
    if !ozma_component::signing::valid_key_id(&signature.key_id) {
        return Err(ManifestSignatureError::InvalidEncoding);
    }
    let canonical = canonical_firmware_manifest(manifest_bytes)?;
    let algorithm = signature.signature_algorithm;
    let key = trust
        .require(&signature.key_id, algorithm)
        .map_err(|error| match error {
            ozma_component::TrustLookupError::UnknownKey(_) => {
                ManifestSignatureError::UnknownKey(signature.key_id.clone())
            }
            ozma_component::TrustLookupError::AlgorithmMismatch { .. } => {
                ManifestSignatureError::AlgorithmMismatch {
                    key_id: signature.key_id.clone(),
                }
            }
            ozma_component::TrustLookupError::BadSignature(_) => {
                ManifestSignatureError::BadSignature
            }
        })?;
    let raw_signature = decode_signature_hex(&signature.signature_hex, algorithm.signature_len())
        .ok_or(ManifestSignatureError::InvalidEncoding)?;
    let message = firmware_manifest_signing_message(&canonical, algorithm, &signature.key_id);
    if !ozma_component::verify_signature(algorithm, key.public_key(), &message, &raw_signature) {
        return Err(ManifestSignatureError::BadSignature);
    }
    Ok(())
}

/// Sign canonical manifest bytes with Ed25519 or an ML-DSA-65 seed.
pub fn sign_firmware_manifest(
    manifest_bytes: &[u8],
    key_id: &str,
    algorithm: SignatureAlgorithm,
    ed25519: Option<&ozma_crypto::IdentityKeyPair>,
    ml_dsa_65_seed: Option<&[u8; 32]>,
) -> Result<FirmwareManifestSignature, ManifestSignatureError> {
    if !ozma_component::signing::valid_key_id(key_id) {
        return Err(ManifestSignatureError::InvalidEncoding);
    }
    let canonical = canonical_firmware_manifest(manifest_bytes)?;
    let message = firmware_manifest_signing_message(&canonical, algorithm, key_id);
    let signature = match algorithm {
        SignatureAlgorithm::Ed25519 => ed25519
            .ok_or(ManifestSignatureError::InvalidEncoding)?
            .sign(&message)
            .to_vec(),
        SignatureAlgorithm::MlDsa65V1 => {
            let seed = ml_dsa_65_seed.ok_or(ManifestSignatureError::InvalidEncoding)?;
            sign_ml_dsa_65(seed, &message).map_err(|_| ManifestSignatureError::BadSignature)?
        }
    };
    Ok(FirmwareManifestSignature {
        signature_version: 1,
        signature_algorithm: algorithm,
        key_id: key_id.to_owned(),
        signature_hex: encode_hex(&signature),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{CoreManifestEntry, HalManifestEntry, ModuleManifestEntry, Target};
    use ozma_component::signing::ml_dsa_65_public_key;
    use ozma_crypto::IdentityKeyPair;

    fn manifest() -> Vec<u8> {
        serde_json::to_vec(&FirmwareManifestV1 {
            format_version: 1,
            target: Target {
                family: "sample-mcu".into(),
                model: "sample-board-rev-a".into(),
            },
            core: CoreManifestEntry {
                id: "ozma.core.reference".into(),
                version: "0.1.0".into(),
                core_abi: 1,
                artifact_sha256: "a".repeat(64),
            },
            hal: HalManifestEntry {
                id: "ozma.hal.fixture".into(),
                version: "0.1.0".into(),
                hal_abi: 1,
                target: Target {
                    family: "sample-mcu".into(),
                    model: "sample-board-rev-a".into(),
                },
                capabilities: vec!["gpio.read".into()],
                artifact_sha256: "b".repeat(64),
            },
            modules: vec![ModuleManifestEntry::OzmaIr {
                id: "sensor.environment".into(),
                version: "1.0.0".into(),
                required_capabilities: vec!["gpio.read".into()],
                artifact_sha256: "c".repeat(64),
                device_ir_abi: 1,
            }],
        })
        .unwrap()
    }

    #[test]
    fn ed25519_manifest_signature_binds_canonical_bytes() {
        let key = IdentityKeyPair::from_seed(&[3; 32]);
        let manifest = manifest();
        let signature = sign_firmware_manifest(
            &manifest,
            "firmware-2026",
            SignatureAlgorithm::Ed25519,
            Some(&key),
            None,
        )
        .unwrap();
        let mut trust = SigningTrustStore::new();
        trust
            .insert_ed25519("firmware-2026", key.public_key())
            .unwrap();
        verify_firmware_manifest_signature(&manifest, &signature, &trust).unwrap();

        // Whitespace and key reordering canonicalise to the same bytes.
        let value: serde_json::Value = serde_json::from_slice(&manifest).unwrap();
        let reformatted = serde_json::to_vec_pretty(&value).unwrap();
        verify_firmware_manifest_signature(&reformatted, &signature, &trust).unwrap();

        let mut tampered: serde_json::Value = value;
        tampered["target"]["model"] = serde_json::json!("other-board");
        assert_eq!(
            verify_firmware_manifest_signature(
                &serde_json::to_vec(&tampered).unwrap(),
                &signature,
                &trust
            ),
            Err(ManifestSignatureError::BadSignature)
        );
    }

    #[test]
    fn ml_dsa_manifest_signature_and_algorithm_confusion() {
        let seed = [12; 32];
        let manifest = manifest();
        let signature = sign_firmware_manifest(
            &manifest,
            "firmware-ml",
            SignatureAlgorithm::MlDsa65V1,
            None,
            Some(&seed),
        )
        .unwrap();
        let mut trust = SigningTrustStore::new();
        trust
            .insert(
                "firmware-ml",
                SignatureAlgorithm::MlDsa65V1,
                ml_dsa_65_public_key(&seed).unwrap(),
            )
            .unwrap();
        verify_firmware_manifest_signature(&manifest, &signature, &trust).unwrap();

        let mut confused = signature.clone();
        confused.signature_algorithm = SignatureAlgorithm::Ed25519;
        assert_eq!(
            verify_firmware_manifest_signature(&manifest, &confused, &trust),
            Err(ManifestSignatureError::AlgorithmMismatch {
                key_id: "firmware-ml".into()
            })
        );

        let mut wrong_id = signature;
        wrong_id.key_id = "other".into();
        assert_eq!(
            verify_firmware_manifest_signature(&manifest, &wrong_id, &trust),
            Err(ManifestSignatureError::UnknownKey("other".into()))
        );
    }

    #[test]
    fn version_and_manifest_bounds_fail_closed() {
        let key = IdentityKeyPair::from_seed(&[3; 32]);
        let manifest = manifest();
        let mut signature = sign_firmware_manifest(
            &manifest,
            "firmware-2026",
            SignatureAlgorithm::Ed25519,
            Some(&key),
            None,
        )
        .unwrap();
        signature.signature_version = 2;
        let mut trust = SigningTrustStore::new();
        trust
            .insert_ed25519("firmware-2026", key.public_key())
            .unwrap();
        assert_eq!(
            verify_firmware_manifest_signature(&manifest, &signature, &trust),
            Err(ManifestSignatureError::UnsupportedVersion(2))
        );
        assert_eq!(
            canonical_firmware_manifest(&vec![b' '; MAX_MANIFEST_BYTES + 1]),
            Err(ManifestSignatureError::ManifestTooLarge)
        );
    }
}
