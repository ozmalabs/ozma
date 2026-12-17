//! Signed contracts for firmware and declarative Device IR updates.
//!
//! This is intentionally separate from native component packages: the
//! `artifact_type` and operation are signed and checked before artifact bytes
//! can be handed to a target-specific adapter.
use std::collections::BTreeSet;

use ozma_crypto::IdentityKeyPair;
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::signing::{
    decode_signature_hex, encode_hex, sign_ml_dsa_65, v2_signing_message, SignatureAlgorithm,
    SigningError, SigningTrustStore, TrustLookupError, ED25519_SIGNATURE_BYTES,
};

pub const CONTRACT_VERSION: u32 = 2;
pub const MAX_UPDATE_BYTES: u64 = 128 * 1024 * 1024;
const DOMAIN: &[u8] = b"ozma-device-update-v1\0";
const DOMAIN_V2: &[u8] = b"ozma-device-update-v2";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ArtifactType {
    FirmwareImage,
    DeviceIrBundle,
}

/// How strongly an adapter established the identity of the physical target.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IdentityAssurance {
    /// Read by the adapter from hardware the target software cannot rewrite,
    /// such as a boot ROM reporting eFuse values.
    HardwareMeasured,
    /// An operator with physical access confirmed this exact unit for the job.
    OperatorAttested,
    /// Reported by software running on the target, for example a MAC address
    /// or `/proc/cpuinfo` read through a vendor shell. Root on the target can
    /// forge every such value.
    SoftwareReported,
}

/// Refuse operations whose required identity strength the target lacks.
///
/// Boot firmware writes can make a target unrecoverable, so they require an
/// identity the target's own software cannot forge. Device IR activation runs
/// inside a host that keeps its own boot path, so a software-reported identity
/// is acceptable for it.
pub fn check_identity_assurance(
    operation: &str,
    assurance: IdentityAssurance,
) -> Result<(), UpdateError> {
    match operation {
        "initial_flash" | "firmware_ota" => match assurance {
            IdentityAssurance::HardwareMeasured | IdentityAssurance::OperatorAttested => Ok(()),
            IdentityAssurance::SoftwareReported => Err(UpdateError::WeakIdentity),
        },
        "device_ir_activate" => Ok(()),
        _ => Err(UpdateError::WrongType),
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UpdatePayload {
    pub contract_version: u32,
    pub release_id: String,
    pub operation: String,
    /// The declared Device IR flash method used by this firmware release.
    /// Required for firmware releases and absent for Device IR activation;
    /// firmware adapters must match it before performing I/O.
    pub flash_method_id: Option<String>,
    pub artifact_type: ArtifactType,
    pub target_id: String,
    pub compatible_hardware: Vec<String>,
    pub artifact_size: u64,
    pub sha256: String,
    pub expires_at: u64,
    pub required_permission: String,
    pub runtime_abi: Option<u32>,
    /// Signed capabilities requested by this release. Firmware may leave these empty.
    #[serde(default)]
    pub capabilities: BTreeSet<String>,
    /// Exact logical Device IR bus/resource binding IDs declared by the release.
    #[serde(default)]
    pub resource_bindings: BTreeSet<String>,
    /// Signature profile bound by the v2 signature. Always `None` for legacy
    /// contract version 1; re-labelling a legacy release is rejected.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signature_algorithm: Option<SignatureAlgorithm>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SignedUpdate {
    pub key_id: String,
    pub payload: UpdatePayload,
    pub signature_hex: String,
}

#[derive(Debug, Error, PartialEq, Eq)]
pub enum UpdateError {
    #[error("unknown or revoked publisher key")]
    UntrustedKey,
    #[error("signing key '{key_id}' uses {actual}, expected {expected}")]
    AlgorithmMismatch {
        key_id: String,
        expected: SignatureAlgorithm,
        actual: SignatureAlgorithm,
    },
    #[error("signed update does not declare a signature algorithm")]
    MissingAlgorithm,
    #[error("legacy v1 signatures are not enabled in this trust policy")]
    LegacySignatureRejected,
    #[error("invalid signature")]
    Signature,
    #[error("invalid update metadata: {0}")]
    Invalid(&'static str),
    #[error("update expired")]
    Expired,
    #[error("wrong target")]
    WrongTarget,
    #[error("wrong artifact type for operation")]
    WrongType,
    #[error("incompatible runtime ABI")]
    Incompatible,
    #[error("permission denied")]
    Permission,
    #[error("artifact size or digest mismatch")]
    Artifact,
    #[error("target identity is too weak for this operation")]
    WeakIdentity,
}

impl SignedUpdate {
    /// Construct a contract v2 update signed with Ed25519.
    pub fn sign(mut payload: UpdatePayload, key_id: String, key: &IdentityKeyPair) -> Self {
        payload.contract_version = CONTRACT_VERSION;
        payload.signature_algorithm = Some(SignatureAlgorithm::Ed25519);
        let bytes = canonical(&payload);
        let msg = v2_signing_message(DOMAIN_V2, SignatureAlgorithm::Ed25519, &key_id, &bytes);
        Self {
            key_id,
            payload,
            signature_hex: encode_hex(&key.sign(&msg)),
        }
    }

    /// Construct a contract v2 update signed with an ML-DSA-65 seed.
    pub fn sign_ml_dsa65(
        mut payload: UpdatePayload,
        key_id: String,
        seed: &[u8; 32],
    ) -> Result<Self, UpdateError> {
        payload.contract_version = CONTRACT_VERSION;
        payload.signature_algorithm = Some(SignatureAlgorithm::MlDsa65V1);
        let bytes = canonical(&payload);
        let msg = v2_signing_message(DOMAIN_V2, SignatureAlgorithm::MlDsa65V1, &key_id, &bytes);
        let signature = sign_ml_dsa_65(seed, &msg).map_err(|error: SigningError| {
            UpdateError::Invalid(match error {
                SigningError::MlDsaSigningFailed => "ML-DSA-65 signing failed",
                _ => "invalid signing configuration",
            })
        })?;
        Ok(Self {
            key_id,
            payload,
            signature_hex: encode_hex(&signature),
        })
    }

    /// Construct a legacy contract v1 update for the bounded overlap window.
    pub fn sign_legacy_v1(
        mut payload: UpdatePayload,
        key_id: String,
        key: &IdentityKeyPair,
    ) -> Self {
        payload.contract_version = 1;
        payload.signature_algorithm = None;
        let mut msg = DOMAIN.to_vec();
        msg.extend(canonical(&payload));
        Self {
            key_id,
            payload,
            signature_hex: encode_hex(&key.sign(&msg)),
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn verify(
        &self,
        trust: &SigningTrustStore,
        now: u64,
        target_id: &str,
        hardware: &str,
        abi: Option<u32>,
        grants: &BTreeSet<String>,
        revoked_releases: &BTreeSet<String>,
        bytes: &[u8],
    ) -> Result<(), UpdateError> {
        let p = &self.payload;
        if !matches!(p.contract_version, 1 | CONTRACT_VERSION)
            || p.release_id.is_empty()
            || p.target_id.is_empty()
            || p.compatible_hardware.is_empty()
            || p.artifact_size == 0
            || p.artifact_size > MAX_UPDATE_BYTES
            || p.sha256.len() != 64
            || !p
                .sha256
                .bytes()
                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
        {
            return Err(UpdateError::Invalid("fields or bounds"));
        }
        if p.contract_version == 1 && p.signature_algorithm.is_some() {
            return Err(UpdateError::Invalid(
                "legacy update cannot declare an algorithm",
            ));
        }
        if p.contract_version == CONTRACT_VERSION && p.signature_algorithm.is_none() {
            return Err(UpdateError::MissingAlgorithm);
        }
        if matches!(p.operation.as_str(), "initial_flash" | "firmware_ota")
            && p.flash_method_id.as_ref().is_some_and(|id| {
                id.is_empty()
                    || id.len() > 128
                    || !id
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
            })
        {
            return Err(UpdateError::Invalid("flash_method_id"));
        }
        if p.expires_at <= now || revoked_releases.contains(&p.release_id) {
            return Err(UpdateError::Expired);
        }
        let bytes_to_verify = canonical(p);
        if p.contract_version == 1 {
            if !trust.allow_legacy_v1() {
                return Err(UpdateError::LegacySignatureRejected);
            }
            let key = trust.get(&self.key_id).ok_or(UpdateError::UntrustedKey)?;
            if key.algorithm() != SignatureAlgorithm::Ed25519 {
                return Err(UpdateError::AlgorithmMismatch {
                    key_id: self.key_id.clone(),
                    expected: SignatureAlgorithm::Ed25519,
                    actual: key.algorithm(),
                });
            }
            let sig = decode_signature_hex(&self.signature_hex, ED25519_SIGNATURE_BYTES)
                .ok_or(UpdateError::Signature)?;
            let mut msg = DOMAIN.to_vec();
            msg.extend(bytes_to_verify);
            if !crate::signing::verify_signature(
                SignatureAlgorithm::Ed25519,
                key.public_key(),
                &msg,
                &sig,
            ) {
                return Err(UpdateError::Signature);
            }
        } else {
            let algorithm = p.signature_algorithm.ok_or(UpdateError::MissingAlgorithm)?;
            let key = trust
                .require(&self.key_id, algorithm)
                .map_err(map_trust_error)?;
            let sig = decode_signature_hex(&self.signature_hex, algorithm.signature_len())
                .ok_or(UpdateError::Signature)?;
            let msg = v2_signing_message(DOMAIN_V2, algorithm, &self.key_id, &bytes_to_verify);
            if !crate::signing::verify_signature(algorithm, key.public_key(), &msg, &sig) {
                return Err(UpdateError::Signature);
            }
        }
        if p.target_id != target_id || !p.compatible_hardware.iter().any(|h| h == hardware) {
            return Err(UpdateError::WrongTarget);
        }
        match (p.operation.as_str(), p.artifact_type) {
            ("initial_flash" | "firmware_ota", ArtifactType::FirmwareImage)
                if p.runtime_abi.is_none()
                    && p.flash_method_id.as_ref().is_some_and(|id| !id.is_empty()) => {}
            ("device_ir_activate", ArtifactType::DeviceIrBundle)
                if p.runtime_abi == abi && p.flash_method_id.is_none() => {}
            _ => return Err(UpdateError::WrongType),
        }
        // The signed publisher cannot choose a weaker operator grant by
        // putting an arbitrary permission string in the payload. Keep this
        // mapping aligned with the operation vocabulary in contract v1.
        let operation_grant = match p.operation.as_str() {
            "initial_flash" => "firmware.flash",
            "firmware_ota" => "firmware.ota",
            "device_ir_activate" => "device_ir.activate",
            _ => return Err(UpdateError::WrongType),
        };
        if p.required_permission != operation_grant {
            return Err(UpdateError::Permission);
        }
        if !grants.contains(&p.required_permission) {
            return Err(UpdateError::Permission);
        }
        if bytes.len() as u64 != p.artifact_size || sha256(bytes) != p.sha256 {
            return Err(UpdateError::Artifact);
        }
        Ok(())
    }
}

fn canonical<T: Serialize>(value: &T) -> Vec<u8> {
    // Convert through Value and sort object keys so struct fields and nested
    // maps use the same lexicographically ordered representation. The sort is
    // explicit because serde_json `preserve_order` keeps insertion order.
    let mut value = serde_json::to_value(value).expect("typed update payload serializes");
    sort_keys(&mut value);
    serde_json::to_vec(&value).expect("JSON value serializes")
}

fn sort_keys(value: &mut serde_json::Value) {
    match value {
        serde_json::Value::Object(map) => {
            map.sort_keys();
            map.values_mut().for_each(sort_keys);
        }
        serde_json::Value::Array(items) => items.iter_mut().for_each(sort_keys),
        _ => {}
    }
}

fn map_trust_error(error: TrustLookupError) -> UpdateError {
    match error {
        TrustLookupError::UnknownKey(_) => UpdateError::UntrustedKey,
        TrustLookupError::AlgorithmMismatch {
            key_id,
            expected,
            actual,
        } => UpdateError::AlgorithmMismatch {
            key_id,
            expected,
            actual,
        },
        TrustLookupError::BadSignature(_) => UpdateError::Signature,
    }
}

fn sha256(b: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    encode_hex(&Sha256::digest(b))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    type PayloadMutation = Box<dyn Fn(&mut UpdatePayload)>;
    fn fixture() -> (IdentityKeyPair, UpdatePayload, Vec<u8>) {
        let key = IdentityKeyPair::from_seed(&[41; 32]);
        let bytes = b"firmware".to_vec();
        let payload = UpdatePayload {
            contract_version: 1,
            release_id: "r1".into(),
            operation: "firmware_ota".into(),
            flash_method_id: Some("ota-main".into()),
            artifact_type: ArtifactType::FirmwareImage,
            target_id: "node1".into(),
            compatible_hardware: vec!["esp32".into()],
            artifact_size: bytes.len() as u64,
            sha256: sha256(&bytes),
            expires_at: 100,
            required_permission: "firmware.ota".into(),
            runtime_abi: None,
            capabilities: BTreeSet::new(),
            resource_bindings: BTreeSet::new(),
            signature_algorithm: None,
        };
        (key, payload, bytes)
    }

    fn trust(key: &IdentityKeyPair) -> SigningTrustStore {
        let mut store = SigningTrustStore::new();
        store.insert_ed25519("publisher", key.public_key()).unwrap();
        store
    }

    fn canonical_vector_payload() -> UpdatePayload {
        UpdatePayload {
            contract_version: 1,
            release_id: "release-vector-1".into(),
            operation: "device_ir_activate".into(),
            flash_method_id: None,
            artifact_type: ArtifactType::DeviceIrBundle,
            target_id: "node-雪".into(),
            compatible_hardware: vec!["family/model/rev-a".into(), "family/model/rev-b".into()],
            artifact_size: 4096,
            sha256: "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef".into(),
            expires_at: 1_900_000_000,
            required_permission: "device_ir.activate".into(),
            runtime_abi: Some(7),
            capabilities: BTreeSet::from(["display.read".into(), "sensor.temperature".into()]),
            resource_bindings: BTreeSet::from(["bus.i2c0".into(), "sensor.room".into()]),
            signature_algorithm: None,
        }
    }

    #[test]
    fn canonical_payload_matches_cross_language_vector() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../docs/fixtures/device-update-v1/canonical-payload.json");
        let vector: serde_json::Value = serde_json::from_str(
            &std::fs::read_to_string(path).expect("read canonical payload vector"),
        )
        .expect("parse canonical payload vector");
        let payload = canonical_vector_payload();
        let bytes = canonical(&payload);
        assert_eq!(bytes, vector["canonical_utf8"].as_str().unwrap().as_bytes());
        let key = IdentityKeyPair::from_seed(&[41; 32]);
        let signed = SignedUpdate::sign_legacy_v1(payload, "vector-key-1".into(), &key);
        assert_eq!(
            signed.signature_hex,
            vector["signature_hex"].as_str().unwrap()
        );
        assert_eq!(
            encode_hex(&key.public_key()),
            vector["public_key_hex"].as_str().unwrap()
        );
        let message = [DOMAIN, bytes.as_slice()].concat();
        let signature = crate::signing::decode_hex(&signed.signature_hex).unwrap();
        assert!(crate::signing::verify_signature(
            SignatureAlgorithm::Ed25519,
            &key.public_key(),
            &message,
            &signature
        ));
    }
    #[test]
    fn accepts_signed_firmware_and_rejects_security_failures() {
        let (key, payload, bytes) = fixture();
        let signed = SignedUpdate::sign(payload, "publisher".into(), &key);
        let trusted = trust(&key);
        let grants = BTreeSet::from(["firmware.ota".into()]);
        let revoked = BTreeSet::new();
        assert_eq!(
            signed.verify(&trusted, 1, "node1", "esp32", None, &grants, &revoked, &bytes),
            Ok(())
        );
        assert_eq!(
            signed.verify(
                &SigningTrustStore::new(),
                1,
                "node1",
                "esp32",
                None,
                &grants,
                &revoked,
                &bytes
            ),
            Err(UpdateError::UntrustedKey)
        );
        assert_eq!(
            signed.verify(&trusted, 100, "node1", "esp32", None, &grants, &revoked, &bytes),
            Err(UpdateError::Expired)
        );
        assert_eq!(
            signed.verify(&trusted, 1, "other", "esp32", None, &grants, &revoked, &bytes),
            Err(UpdateError::WrongTarget)
        );
        assert_eq!(
            signed.verify(
                &trusted,
                1,
                "node1",
                "esp32",
                None,
                &BTreeSet::new(),
                &revoked,
                &bytes
            ),
            Err(UpdateError::Permission)
        );
        assert_eq!(
            signed.verify(&trusted, 1, "node1", "esp32", None, &grants, &revoked, b"bad"),
            Err(UpdateError::Artifact)
        );
        assert_eq!(
            signed.verify(&trusted, 1, "node1", "other", None, &grants, &revoked, &bytes),
            Err(UpdateError::WrongTarget)
        );
        assert_eq!(
            signed.verify(
                &trusted,
                1,
                "node1",
                "esp32",
                None,
                &grants,
                &BTreeSet::from(["r1".into()]),
                &bytes
            ),
            Err(UpdateError::Expired)
        );
        let mut wrong = signed.payload.clone();
        wrong.artifact_type = ArtifactType::DeviceIrBundle;
        let wrong = SignedUpdate::sign(wrong, "publisher".into(), &key);
        assert_eq!(
            wrong.verify(&trusted, 1, "node1", "esp32", None, &grants, &revoked, &bytes),
            Err(UpdateError::WrongType)
        );
    }

    #[test]
    fn operation_grants_are_fixed_and_cannot_be_relabelled_as_device_ir_access() {
        let (key, payload, bytes) = fixture();
        let trusted = trust(&key);
        let revoked = BTreeSet::new();
        let read_or_action = BTreeSet::from([
            "device-ir.read:lamp".into(),
            "device-ir.action:lamp:power".into(),
        ]);

        // A publisher-signed firmware release cannot make either a read or
        // control grant sufficient by changing the required permission field.
        for grant in ["device-ir.read:lamp", "device-ir.action:lamp:power"] {
            let mut forged = payload.clone();
            forged.required_permission = grant.into();
            let signed = SignedUpdate::sign(forged, "publisher".into(), &key);
            assert_eq!(
                signed.verify(
                    &trusted,
                    1,
                    "node1",
                    "esp32",
                    None,
                    &read_or_action,
                    &revoked,
                    &bytes
                ),
                Err(UpdateError::Permission)
            );
        }

        let signed = SignedUpdate::sign(payload, "publisher".into(), &key);
        assert_eq!(
            signed.verify(
                &trusted,
                1,
                "node1",
                "esp32",
                None,
                &read_or_action,
                &revoked,
                &bytes
            ),
            Err(UpdateError::Permission)
        );
        assert!(signed
            .verify(
                &trusted,
                1,
                "node1",
                "esp32",
                None,
                &BTreeSet::from(["firmware.ota".into()]),
                &revoked,
                &bytes,
            )
            .is_ok());
    }

    #[test]
    fn boot_firmware_requires_measured_or_attested_identity() {
        use IdentityAssurance::*;
        for operation in ["initial_flash", "firmware_ota"] {
            assert_eq!(
                check_identity_assurance(operation, HardwareMeasured),
                Ok(())
            );
            assert_eq!(
                check_identity_assurance(operation, OperatorAttested),
                Ok(())
            );
            assert_eq!(
                check_identity_assurance(operation, SoftwareReported),
                Err(UpdateError::WeakIdentity)
            );
        }
        assert_eq!(
            check_identity_assurance("device_ir_activate", SoftwareReported),
            Ok(())
        );
        assert_eq!(
            check_identity_assurance("unknown", HardwareMeasured),
            Err(UpdateError::WrongType)
        );
    }

    #[test]
    fn published_update_metadata_is_immutable_without_resigning() {
        let (key, payload, bytes) = fixture();
        let signed = SignedUpdate::sign(payload, "publisher".into(), &key);
        let trusted = trust(&key);
        let grants = BTreeSet::from(["firmware.ota".into()]);
        let revoked = BTreeSet::new();
        let mutations: Vec<PayloadMutation> = vec![
            Box::new(|p| p.release_id.push_str("-changed")),
            Box::new(|p| p.operation = "initial_flash".into()),
            Box::new(|p| p.target_id = "other-node".into()),
            Box::new(|p| p.compatible_hardware[0] = "other-board".into()),
            Box::new(|p| p.artifact_size += 1),
            Box::new(|p| {
                let replacement = if p.sha256.starts_with('0') { "1" } else { "0" };
                p.sha256.replace_range(..1, replacement);
            }),
            Box::new(|p| p.expires_at += 1),
            Box::new(|p| p.required_permission = "firmware.flash".into()),
            Box::new(|p| {
                p.capabilities.insert("gpio.write".into());
            }),
            Box::new(|p| {
                p.resource_bindings.insert("bus.other".into());
            }),
        ];

        for mutate in mutations {
            let mut altered = signed.clone();
            mutate(&mut altered.payload);
            assert_eq!(
                altered.verify(&trusted, 1, "node1", "esp32", None, &grants, &revoked, &bytes,),
                Err(UpdateError::Signature)
            );
        }
    }

    #[test]
    fn ml_dsa_update_verifies_and_legacy_requires_explicit_overlap() {
        let seed = [55; 32];
        let (_, mut payload, bytes) = fixture();
        payload.signature_algorithm = None;
        let signed =
            SignedUpdate::sign_ml_dsa65(payload.clone(), "publisher-ml".into(), &seed).unwrap();
        let mut trusted = SigningTrustStore::new();
        trusted
            .insert(
                "publisher-ml",
                SignatureAlgorithm::MlDsa65V1,
                crate::signing::ml_dsa_65_public_key(&seed).unwrap(),
            )
            .unwrap();
        let grants = BTreeSet::from(["firmware.ota".into()]);
        let revoked = BTreeSet::new();
        signed
            .verify(
                &trusted, 1, "node1", "esp32", None, &grants, &revoked, &bytes,
            )
            .unwrap();

        let key = IdentityKeyPair::from_seed(&[41; 32]);
        let legacy = SignedUpdate::sign_legacy_v1(payload, "publisher".into(), &key);
        let closed = trust(&key);
        assert_eq!(
            legacy.verify(&closed, 1, "node1", "esp32", None, &grants, &revoked, &bytes),
            Err(UpdateError::LegacySignatureRejected)
        );
        let mut overlap = SigningTrustStore::with_legacy_v1(true);
        overlap
            .insert_ed25519("publisher", key.public_key())
            .unwrap();
        legacy
            .verify(
                &overlap, 1, "node1", "esp32", None, &grants, &revoked, &bytes,
            )
            .unwrap();

        // Re-labelling a legacy signature as v2 does not verify.
        let mut relabelled = legacy.clone();
        relabelled.payload.contract_version = CONTRACT_VERSION;
        relabelled.payload.signature_algorithm = Some(SignatureAlgorithm::Ed25519);
        assert_eq!(
            relabelled.verify(&overlap, 1, "node1", "esp32", None, &grants, &revoked, &bytes),
            Err(UpdateError::Signature)
        );
    }

    #[test]
    fn update_rejects_algorithm_confusion_and_missing_algorithm() {
        let (key, payload, bytes) = fixture();
        let signed = SignedUpdate::sign(payload, "publisher".into(), &key);
        let grants = BTreeSet::from(["firmware.ota".into()]);
        let revoked = BTreeSet::new();

        let mut ml_trust = SigningTrustStore::new();
        ml_trust
            .insert(
                "publisher",
                SignatureAlgorithm::MlDsa65V1,
                vec![0; crate::signing::ML_DSA_65_PUBLIC_KEY_BYTES],
            )
            .unwrap();
        assert!(matches!(
            signed.verify(&ml_trust, 1, "node1", "esp32", None, &grants, &revoked, &bytes),
            Err(UpdateError::AlgorithmMismatch {
                expected: SignatureAlgorithm::Ed25519,
                ..
            })
        ));

        let mut missing = signed.clone();
        missing.payload.signature_algorithm = None;
        assert_eq!(
            missing.verify(
                &trust(&key),
                1,
                "node1",
                "esp32",
                None,
                &grants,
                &revoked,
                &bytes
            ),
            Err(UpdateError::MissingAlgorithm)
        );

        let mut wrong_id = signed.clone();
        wrong_id.key_id = "other".into();
        assert_eq!(
            wrong_id.verify(
                &trust(&key),
                1,
                "node1",
                "esp32",
                None,
                &grants,
                &revoked,
                &bytes
            ),
            Err(UpdateError::UntrustedKey)
        );
    }
}
