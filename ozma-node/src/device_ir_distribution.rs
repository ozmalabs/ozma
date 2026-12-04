//! Target-bound verification before a Device IR bundle reaches the runtime.
//!
//! The update envelope is distinct from native component distribution. The
//! runtime still applies its bus allowlists for every operation after this
//! admission check.
use std::collections::{BTreeSet, HashMap};

use crate::buses::BusState;
use crate::device_ir_runtime::{DeviceIrRuntime, DeviceIrRuntimeError};
use crate::serial::SerialService;
use ozma_component::update_contract::{ArtifactType, SignedUpdate, UpdateError};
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
    keys: &HashMap<String, [u8; 32]>,
    now: u64,
    target_id: &str,
    hardware: &str,
    grants: &BTreeSet<String>,
    revoked: &BTreeSet<String>,
    allowed_bindings: &BTreeSet<String>,
    allowed_capabilities: &BTreeSet<String>,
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
/// artifact schema, and the exact logical bus IDs allowed by the assignment.
/// Physical device/path mappings remain enforced by the runtime's BusState.
#[allow(clippy::too_many_arguments)]
pub fn verify_device_ir_bundle(
    release: &SignedUpdate,
    keys: &HashMap<String, [u8; 32]>,
    now: u64,
    target_id: &str,
    hardware: &str,
    grants: &BTreeSet<String>,
    revoked: &BTreeSet<String>,
    allowed_bindings: &BTreeSet<String>,
    allowed_capabilities: &BTreeSet<String>,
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
    use ozma_device_ir::{compile, DeviceSpec};
    use sha2::Digest;

    fn fixture() -> (SignedUpdate, HashMap<String, [u8; 32]>, Vec<u8>) {
        let spec: DeviceSpec = serde_json::from_value(serde_json::json!({
            "ir_version": 1, "id": "bundle-test", "name": "test",
            "provenance": {"source": "test"},
            "buses": [{"id": "bus-a", "kind": "i2c", "address": 64}],
            "program": {"init": [], "sample": [], "controls": {"noop": []}},
            "outputs": []
        }))
        .unwrap();
        let bytes = compile(&spec).unwrap();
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
        };
        (
            SignedUpdate::sign(payload, "publisher".into(), &key),
            HashMap::from([("publisher".into(), key.public_key())]),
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
        let check = |release: &SignedUpdate,
                     now,
                     keys: &HashMap<String, [u8; 32]>,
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
            check(&release, 1, &HashMap::new(), &grants, &bytes),
            Err(DeviceIrUpdateError::Envelope(UpdateError::UntrustedKey))
        ));
        assert!(matches!(
            check(&release, 1, &keys, &BTreeSet::new(), &bytes),
            Err(DeviceIrUpdateError::Envelope(UpdateError::Permission))
        ));
    }
}
