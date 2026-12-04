//! Signed contracts for firmware and declarative Device IR updates.
//!
//! This is intentionally separate from native component packages: the
//! `artifact_type` and operation are signed and checked before artifact bytes
//! can be handed to a target-specific adapter.
use std::collections::{BTreeSet, HashMap};

use ozma_crypto::IdentityKeyPair;
use serde::{Deserialize, Serialize};
use thiserror::Error;

pub const CONTRACT_VERSION: u32 = 1;
pub const MAX_UPDATE_BYTES: u64 = 128 * 1024 * 1024;
const DOMAIN: &[u8] = b"ozma-device-update-v1\0";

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
    pub fn sign(payload: UpdatePayload, key_id: String, key: &IdentityKeyPair) -> Self {
        let bytes = canonical(&payload);
        let mut msg = DOMAIN.to_vec();
        msg.extend(bytes);
        Self {
            key_id,
            payload,
            signature_hex: hex(&key.sign(&msg)),
        }
    }

    pub fn verify(
        &self,
        keys: &HashMap<String, [u8; 32]>,
        now: u64,
        target_id: &str,
        hardware: &str,
        abi: Option<u32>,
        grants: &BTreeSet<String>,
        revoked_releases: &BTreeSet<String>,
        bytes: &[u8],
    ) -> Result<(), UpdateError> {
        let p = &self.payload;
        if p.contract_version != CONTRACT_VERSION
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
        let key = keys.get(&self.key_id).ok_or(UpdateError::UntrustedKey)?;
        let sig = unhex(&self.signature_hex).ok_or(UpdateError::Signature)?;
        let mut msg = DOMAIN.to_vec();
        msg.extend(canonical(p));
        if !IdentityKeyPair::verify(&msg, &sig, key) {
            return Err(UpdateError::Signature);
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
    // Convert through Value so struct fields and nested maps use the same
    // lexicographically ordered object representation across serializers.
    serde_json::to_vec(&serde_json::to_value(value).expect("typed update payload serializes"))
        .expect("JSON value serializes")
}
fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}
fn unhex(s: &str) -> Option<[u8; 64]> {
    if s.len() != 128 {
        return None;
    }
    let mut out = [0; 64];
    for (i, p) in s.as_bytes().chunks_exact(2).enumerate() {
        out[i] = (digit(p[0])? << 4) | digit(p[1])?;
    }
    Some(out)
}
fn digit(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        _ => None,
    }
}
fn sha256(b: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    hex(&Sha256::digest(b))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;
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
        };
        (key, payload, bytes)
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
        let signed = SignedUpdate::sign(payload, "vector-key-1".into(), &key);
        assert_eq!(
            signed.signature_hex,
            vector["signature_hex"].as_str().unwrap()
        );
        assert_eq!(
            hex(&key.public_key()),
            vector["public_key_hex"].as_str().unwrap()
        );
        let message = [DOMAIN, bytes.as_slice()].concat();
        let signature = unhex(&signed.signature_hex).unwrap();
        assert!(IdentityKeyPair::verify(
            &message,
            &signature,
            &key.public_key()
        ));
    }
    #[test]
    fn accepts_signed_firmware_and_rejects_security_failures() {
        let (key, payload, bytes) = fixture();
        let signed = SignedUpdate::sign(payload, "publisher".into(), &key);
        let keys = HashMap::from([("publisher".into(), key.public_key())]);
        let grants = BTreeSet::from(["firmware.ota".into()]);
        let revoked = BTreeSet::new();
        assert_eq!(
            signed.verify(&keys, 1, "node1", "esp32", None, &grants, &revoked, &bytes),
            Ok(())
        );
        assert_eq!(
            signed.verify(
                &HashMap::new(),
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
            signed.verify(&keys, 100, "node1", "esp32", None, &grants, &revoked, &bytes),
            Err(UpdateError::Expired)
        );
        assert_eq!(
            signed.verify(&keys, 1, "other", "esp32", None, &grants, &revoked, &bytes),
            Err(UpdateError::WrongTarget)
        );
        assert_eq!(
            signed.verify(
                &keys,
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
            signed.verify(&keys, 1, "node1", "esp32", None, &grants, &revoked, b"bad"),
            Err(UpdateError::Artifact)
        );
        assert_eq!(
            signed.verify(&keys, 1, "node1", "other", None, &grants, &revoked, &bytes),
            Err(UpdateError::WrongTarget)
        );
        assert_eq!(
            signed.verify(
                &keys,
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
            wrong.verify(&keys, 1, "node1", "esp32", None, &grants, &revoked, &bytes),
            Err(UpdateError::WrongType)
        );
    }

    #[test]
    fn operation_grants_are_fixed_and_cannot_be_relabelled_as_device_ir_access() {
        let (key, payload, bytes) = fixture();
        let keys = HashMap::from([("publisher".into(), key.public_key())]);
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
                    &keys,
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
                &keys,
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
                &keys,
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
        let keys = HashMap::from([("publisher".into(), key.public_key())]);
        let grants = BTreeSet::from(["firmware.ota".into()]);
        let revoked = BTreeSet::new();
        let mutations: Vec<Box<dyn Fn(&mut UpdatePayload)>> = vec![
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
                altered.verify(&keys, 1, "node1", "esp32", None, &grants, &revoked, &bytes,),
                Err(UpdateError::Signature)
            );
        }
    }
}
