//! Target-bound verification before a Device IR bundle reaches the runtime.
//!
//! The update envelope is distinct from native component distribution. The
//! runtime still applies its bus allowlists for every operation after this
//! admission check.
use std::collections::BTreeSet;

use crate::buses::BusState;
use crate::device_ir_runtime::{DeviceIrRuntime, DeviceIrRuntimeError};
use crate::device_registry::{verify_artifact_trust_at, DeviceTrustPolicy};
use crate::serial::SerialService;
use ozma_component::update_contract::{ArtifactType, SignedUpdate, UpdateError};
use ozma_component::SigningTrustStore;
use ozma_device_ir::{decode_artifact, ArtifactError, CompiledArtifact, DEVICE_RUNTIME_ABI};
use std::collections::BTreeMap;

#[derive(Debug, thiserror::Error)]
pub enum DeviceIrUpdateError {
    #[error("signed update rejected: {0}")]
    Envelope(#[from] UpdateError),
    #[error("invalid Device IR artifact: {0}")]
    Artifact(#[from] ArtifactError),
    #[error("signed release is not a Device IR bundle")]
    WrongArtifactType,
    #[error("artifact bus bindings exceed the node's assignment allowlist")]
    BindingExpansion,
    #[error("signed resource bindings do not match the artifact")]
    BindingMetadataMismatch,
    #[error("artifact capabilities exceed the node's capability grants")]
    CapabilityExpansion,
}

pub struct VerifiedDeviceIrBundle {
    pub release_id: String,
    pub artifact: CompiledArtifact,
    pub effective_bindings: BTreeSet<String>,
}

/// Admit and construct the runtime in one call so callers cannot accidentally
/// skip signature, target, capability, or binding validation before loading.
#[allow(clippy::too_many_arguments)]
pub fn load_verified_device_ir(
    release: &SignedUpdate,
    keys: &SigningTrustStore,
    now: u64,
    target_id: &str,
    hardware: &str,
    grants: &BTreeSet<String>,
    revoked: &BTreeSet<String>,
    allowed_bindings: &BTreeSet<String>,
    allowed_capabilities: &BTreeSet<String>,
    trust: &DeviceTrustPolicy,
    bytes: &[u8],
    buses: BusState,
    i2c_bus_numbers: BTreeMap<String, u16>,
    spi_device_paths: BTreeMap<String, String>,
    serial_services: BTreeMap<String, SerialService>,
) -> Result<DeviceIrRuntime, LoadDeviceIrError> {
    let verified = verify_device_ir_bundle(
        release,
        keys,
        now,
        target_id,
        hardware,
        grants,
        revoked,
        allowed_bindings,
        allowed_capabilities,
        trust,
        bytes,
    )?;
    Ok(
        DeviceIrRuntime::from_artifact(
            verified.artifact,
            buses,
            i2c_bus_numbers,
            spi_device_paths,
        )?
        .with_serial_services(serial_services),
    )
}

#[derive(Debug, thiserror::Error)]
pub enum LoadDeviceIrError {
    #[error(transparent)]
    Admission(#[from] DeviceIrUpdateError),
    #[error("Device IR runtime construction failed: {0}")]
    Runtime(#[from] DeviceIrRuntimeError),
}

/// Verify publisher, target, expiry, permission, digest, size, runtime ABI,
/// artifact schema, ML-DSA envelope, and the exact logical bus IDs allowed by
/// the assignment. Physical device/path mappings remain enforced by the
/// runtime's BusState. An unsigned artifact is rejected unless the caller
/// passes an explicit development trust policy.
#[allow(clippy::too_many_arguments)]
pub fn verify_device_ir_bundle(
    release: &SignedUpdate,
    keys: &SigningTrustStore,
    now: u64,
    target_id: &str,
    hardware: &str,
    grants: &BTreeSet<String>,
    revoked: &BTreeSet<String>,
    allowed_bindings: &BTreeSet<String>,
    allowed_capabilities: &BTreeSet<String>,
    trust: &DeviceTrustPolicy,
    bytes: &[u8],
) -> Result<VerifiedDeviceIrBundle, DeviceIrUpdateError> {
    if release.payload.artifact_type != ArtifactType::DeviceIrBundle
        || release.payload.operation != "device_ir_activate"
    {
        return Err(DeviceIrUpdateError::WrongArtifactType);
    }
    release.verify(
        keys,
        now,
        target_id,
        hardware,
        Some(DEVICE_RUNTIME_ABI),
        grants,
        revoked,
        bytes,
    )?;
    let artifact = decode_artifact(bytes)?;
    // The publisher update envelope authenticates transport metadata; it does
    // not authenticate the artifact author. Reject a missing, untrusted,
    // revoked, expired or bad ML-DSA envelope before the bundle is accepted.
    verify_artifact_trust_at(&artifact, trust, now)?;
    if artifact.runtime_abi != DEVICE_RUNTIME_ABI {
        return Err(UpdateError::Incompatible.into());
    }
    let effective_bindings: BTreeSet<_> = artifact
        .spec
        .buses
        .iter()
        .map(|bus| bus.id.clone())
        .collect();
    if effective_bindings != release.payload.resource_bindings {
        return Err(DeviceIrUpdateError::BindingMetadataMismatch);
    }
    if !effective_bindings.is_subset(allowed_bindings) {
        return Err(DeviceIrUpdateError::BindingExpansion);
    }
    if !release.payload.capabilities.is_subset(allowed_capabilities) {
        return Err(DeviceIrUpdateError::CapabilityExpansion);
    }
    Ok(VerifiedDeviceIrBundle {
        release_id: release.payload.release_id.clone(),
        artifact,
        effective_bindings,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use ozma_component::update_contract::UpdatePayload;
    use ozma_crypto::IdentityKeyPair;
    use ozma_device_ir::{
        compile, decode_artifact, sign_artifact, signing_public_key, DeviceSpec, TrustedKey,
    };
    use sha2::Digest;

    const DEVICE_KEY_ID: &str = "device-signer";
    const DEVICE_SEED: [u8; 32] = [91; 32];

    fn spec() -> DeviceSpec {
        serde_json::from_value(serde_json::json!({
            "ir_version": 1, "id": "bundle-test", "name": "test",
            "provenance": {"source": "test"},
            "buses": [{"id": "bus-a", "kind": "i2c", "address": 64}],
            "program": {"init": [], "sample": [], "controls": {"noop": []}},
            "outputs": []
        }))
        .unwrap()
    }

    fn fixture_with_bytes(bytes: Vec<u8>) -> (SignedUpdate, SigningTrustStore) {
        let digest = format!("{:x}", sha2::Sha256::digest(&bytes));
        let key = IdentityKeyPair::from_seed(&[71; 32]);
        let payload = UpdatePayload {
            contract_version: 1,
            release_id: "ir-release".into(),
            operation: "device_ir_activate".into(),
            flash_method_id: None,
            artifact_type: ArtifactType::DeviceIrBundle,
            target_id: "node-1".into(),
            compatible_hardware: vec!["linux-host".into()],
            artifact_size: bytes.len() as u64,
            sha256: digest,
            expires_at: 100,
            required_permission: "device_ir.activate".into(),
            runtime_abi: Some(DEVICE_RUNTIME_ABI),
            capabilities: BTreeSet::new(),
            resource_bindings: BTreeSet::from(["bus-a".into()]),
            signature_algorithm: None,
        };
        let mut trust = SigningTrustStore::new();
        trust.insert_ed25519("publisher", key.public_key()).unwrap();
        (SignedUpdate::sign(payload, "publisher".into(), &key), trust)
    }

    fn fixture() -> (SignedUpdate, SigningTrustStore, Vec<u8>) {
        let bytes = compile(&spec()).unwrap();
        let (release, keys) = fixture_with_bytes(bytes.clone());
        (release, keys, bytes)
    }

    fn signed_fixture() -> (SignedUpdate, SigningTrustStore, Vec<u8>, DeviceTrustPolicy) {
        let mut artifact = decode_artifact(&compile(&spec()).unwrap()).unwrap();
        sign_artifact(
            &mut artifact,
            DEVICE_KEY_ID,
            &DEVICE_SEED,
            Some(1_766_000_000),
        )
        .unwrap();
        let bytes = serde_json::to_vec(&artifact).unwrap();
        let (release, keys) = fixture_with_bytes(bytes.clone());
        let mut trust = DeviceTrustPolicy::default();
        trust.trusted_keys.insert(
            DEVICE_KEY_ID.to_owned(),
            TrustedKey::new(signing_public_key(&DEVICE_SEED).unwrap()),
        );
        (release, keys, bytes, trust)
    }

    fn unsigned_policy() -> DeviceTrustPolicy {
        DeviceTrustPolicy {
            require_signature: false,
            ..DeviceTrustPolicy::default()
        }
    }

    fn check(
        release: &SignedUpdate,
        keys: &SigningTrustStore,
        bytes: &[u8],
        trust: &DeviceTrustPolicy,
    ) -> Result<VerifiedDeviceIrBundle, DeviceIrUpdateError> {
        verify_device_ir_bundle(
            release,
            keys,
            1,
            "node-1",
            "linux-host",
            &BTreeSet::from(["device_ir.activate".into()]),
            &BTreeSet::new(),
            &BTreeSet::from(["bus-a".into()]),
            &BTreeSet::new(),
            trust,
            bytes,
        )
    }

    #[test]
    fn rejects_binding_metadata_and_capability_expansion() {
        let (mut release, keys, bytes) = fixture();
        release.payload.resource_bindings = BTreeSet::from(["bus-b".into()]);
        // Re-sign to make the malformed metadata an authenticated publisher claim.
        let key = IdentityKeyPair::from_seed(&[71; 32]);
        release = SignedUpdate::sign(release.payload, "publisher".into(), &key);
        assert!(matches!(
            verify_device_ir_bundle(
                &release,
                &keys,
                1,
                "node-1",
                "linux-host",
                &BTreeSet::from(["device_ir.activate".into()]),
                &BTreeSet::new(),
                &BTreeSet::new(),
                &BTreeSet::new(),
                &unsigned_policy(),
                &bytes,
            ),
            Err(DeviceIrUpdateError::BindingMetadataMismatch)
        ));

        let (release, keys, bytes) = fixture();
        assert!(matches!(
            verify_device_ir_bundle(
                &release,
                &keys,
                1,
                "node-1",
                "linux-host",
                &BTreeSet::from(["device_ir.activate".into()]),
                &BTreeSet::new(),
                &BTreeSet::new(),
                &BTreeSet::new(),
                &unsigned_policy(),
                &bytes,
            ),
            Err(DeviceIrUpdateError::BindingExpansion)
        ));

        let (mut release, keys, bytes) = fixture();
        release.payload.capabilities.insert("gpio.write".into());
        let key = IdentityKeyPair::from_seed(&[71; 32]);
        release = SignedUpdate::sign(release.payload, "publisher".into(), &key);
        assert!(matches!(
            verify_device_ir_bundle(
                &release,
                &keys,
                1,
                "node-1",
                "linux-host",
                &BTreeSet::from(["device_ir.activate".into()]),
                &BTreeSet::new(),
                &BTreeSet::from(["bus-a".into()]),
                &BTreeSet::new(),
                &unsigned_policy(),
                &bytes,
            ),
            Err(DeviceIrUpdateError::CapabilityExpansion)
        ));
    }

    #[test]
    fn rejects_abi_digest_expiry_publisher_and_permission_failures() {
        let (release, keys, bytes) = fixture();
        let grants = BTreeSet::from(["device_ir.activate".into()]);
        let revoked = BTreeSet::new();
        let bindings = BTreeSet::from(["bus-a".into()]);
        let key = IdentityKeyPair::from_seed(&[71; 32]);
        let trust = unsigned_policy();
        let check = |release: &SignedUpdate,
                     now,
                     keys: &SigningTrustStore,
                     grants: &BTreeSet<String>,
                     bytes: &[u8]| {
            verify_device_ir_bundle(
                release,
                keys,
                now,
                "node-1",
                "linux-host",
                grants,
                &revoked,
                &bindings,
                &BTreeSet::new(),
                &trust,
                bytes,
            )
        };

        let mut payload = release.payload.clone();
        payload.runtime_abi = Some(DEVICE_RUNTIME_ABI + 1);
        let wrong_abi = SignedUpdate::sign(payload, "publisher".into(), &key);
        assert!(matches!(
            check(&wrong_abi, 1, &keys, &grants, &bytes),
            Err(DeviceIrUpdateError::Envelope(UpdateError::WrongType))
        ));

        let mut payload = release.payload.clone();
        payload.sha256 = "0".repeat(64);
        let bad_digest = SignedUpdate::sign(payload, "publisher".into(), &key);
        assert!(matches!(
            check(&bad_digest, 1, &keys, &grants, &bytes),
            Err(DeviceIrUpdateError::Envelope(UpdateError::Artifact))
        ));

        assert!(matches!(
            check(&release, 100, &keys, &grants, &bytes),
            Err(DeviceIrUpdateError::Envelope(UpdateError::Expired))
        ));
        assert!(matches!(
            check(&release, 1, &SigningTrustStore::new(), &grants, &bytes),
            Err(DeviceIrUpdateError::Envelope(UpdateError::UntrustedKey))
        ));
        assert!(matches!(
            check(&release, 1, &keys, &BTreeSet::new(), &bytes),
            Err(DeviceIrUpdateError::Envelope(UpdateError::Permission))
        ));
    }

    #[test]
    fn unsigned_bundles_fail_closed_unless_development_trust_is_explicit() {
        let (release, keys, bytes) = fixture();
        assert!(matches!(
            check(&release, &keys, &bytes, &DeviceTrustPolicy::default()),
            Err(DeviceIrUpdateError::Artifact(
                ArtifactError::MissingSignature
            ))
        ));
        check(&release, &keys, &bytes, &unsigned_policy()).unwrap();
    }

    #[test]
    fn signed_bundle_is_accepted_and_bad_trust_is_rejected() {
        let (release, keys, bytes, trust) = signed_fixture();
        check(&release, &keys, &bytes, &trust).unwrap();

        let mut wrong_key = DeviceTrustPolicy::default();
        wrong_key.trusted_keys.insert(
            DEVICE_KEY_ID.to_owned(),
            TrustedKey::new(signing_public_key(&[92; 32]).unwrap()),
        );
        assert!(matches!(
            check(&release, &keys, &bytes, &wrong_key),
            Err(DeviceIrUpdateError::Artifact(ArtifactError::BadSignature))
        ));

        let mut unknown = DeviceTrustPolicy::default();
        unknown.trusted_keys.insert(
            "other-signer".to_owned(),
            TrustedKey::new(signing_public_key(&DEVICE_SEED).unwrap()),
        );
        assert!(matches!(
            check(&release, &keys, &bytes, &unknown),
            Err(DeviceIrUpdateError::Artifact(
                ArtifactError::UnknownSigner(key)
            )) if key == DEVICE_KEY_ID
        ));

        let mut revoked_key = trust.clone();
        revoked_key.revoked_keys.insert(DEVICE_KEY_ID.to_owned());
        assert!(matches!(
            check(&release, &keys, &bytes, &revoked_key),
            Err(DeviceIrUpdateError::Artifact(
                ArtifactError::RevokedSigner(key)
            )) if key == DEVICE_KEY_ID
        ));

        let signature = decode_artifact(&bytes)
            .unwrap()
            .signature
            .unwrap()
            .signature_hex;
        let mut revoked_signature = trust.clone();
        revoked_signature.add_revoked_signature(&signature).unwrap();
        assert!(matches!(
            check(&release, &keys, &bytes, &revoked_signature),
            Err(DeviceIrUpdateError::Artifact(
                ArtifactError::RevokedSignature
            ))
        ));
    }

    #[test]
    fn tampered_signed_bundle_is_rejected_after_the_publisher_envelope_passes() {
        let (_, _, bytes, trust) = signed_fixture();
        let mut artifact = decode_artifact(&bytes).unwrap();
        let hex = &mut artifact.signature.as_mut().unwrap().signature_hex;
        let replacement = if hex.starts_with("00") { "01" } else { "00" };
        hex.replace_range(..2, replacement);
        let tampered = serde_json::to_vec(&artifact).unwrap();
        let (release, keys) = fixture_with_bytes(tampered.clone());
        assert!(matches!(
            check(&release, &keys, &tampered, &trust),
            Err(DeviceIrUpdateError::Artifact(ArtifactError::BadSignature))
        ));
        // Sanity check: the correct bytes still pass with the same envelope.
        let (release, keys, bytes, trust) = signed_fixture();
        check(&release, &keys, &bytes, &trust).unwrap();
    }

    #[test]
    fn legacy_and_profile_confused_artifacts_are_rejected_with_typed_errors() {
        let (_, _, bytes, trust) = signed_fixture();
        let artifact = decode_artifact(&bytes).unwrap();

        let mut legacy = serde_json::to_value(&artifact).unwrap();
        legacy["artifact_version"] = serde_json::json!(1);
        let legacy = serde_json::to_vec(&legacy).unwrap();
        let (release, keys_legacy) = fixture_with_bytes(legacy.clone());
        assert!(matches!(
            check(&release, &keys_legacy, &legacy, &trust),
            Err(DeviceIrUpdateError::Artifact(
                ArtifactError::LegacySignatureFormat
            ))
        ));

        let mut confused = serde_json::to_value(&artifact).unwrap();
        confused["signature"]["profile"] = serde_json::json!("ed25519");
        let confused = serde_json::to_vec(&confused).unwrap();
        let (release, keys_confused) = fixture_with_bytes(confused.clone());
        assert!(matches!(
            check(&release, &keys_confused, &confused, &trust),
            Err(DeviceIrUpdateError::Artifact(
                ArtifactError::UnsupportedSignatureProfile
            ))
        ));
    }
}
