// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! End-to-end file loading for signed and unsigned device IR artifacts.

use ozma_device_ir::{compile, decode_artifact, sign_artifact, signing_public_key, TrustedKey};
use ozma_node::device_registry::{
    load_artifact_file_with_policy, verify_artifact_trust, ArtifactTrust, DeviceTrustPolicy,
};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

const SEED: [u8; 32] = [5u8; 32];
const KEY_ID: &str = "integration-test-key";

fn temp_path(name: &str) -> PathBuf {
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    std::env::temp_dir().join(format!(
        "ozma-device-ir-signing-{name}-{}-{nonce}",
        std::process::id()
    ))
}

fn write_artifact(path: &Path, signed: bool) -> Vec<u8> {
    let spec: ozma_device_ir::DeviceSpec =
        serde_json::from_str(include_str!("../../examples/device/si7021.device.json")).unwrap();
    let mut artifact = decode_artifact(&compile(&spec).unwrap()).unwrap();
    if signed {
        sign_artifact(&mut artifact, KEY_ID, &SEED, Some(1_766_000_000)).unwrap();
    }
    let bytes = serde_json::to_vec(&artifact).unwrap();
    std::fs::write(path, &bytes).unwrap();
    bytes
}

fn trusted_policy(require_signature: bool) -> DeviceTrustPolicy {
    let mut trusted_keys = BTreeMap::new();
    trusted_keys.insert(
        KEY_ID.to_owned(),
        TrustedKey::new(signing_public_key(&SEED).unwrap()),
    );
    DeviceTrustPolicy {
        trusted_keys,
        require_signature,
        ..DeviceTrustPolicy::default()
    }
}

#[test]
fn signed_artifact_file_loads_and_verifies() {
    let path = temp_path("signed");
    write_artifact(&path, true);
    let artifact = load_artifact_file_with_policy(&path, &trusted_policy(true)).unwrap();
    assert_eq!(artifact.device_id, "si7021");
    assert!(artifact.signature.is_some());
    assert_eq!(
        verify_artifact_trust(&artifact, &trusted_policy(true)).unwrap(),
        ArtifactTrust::Signed {
            signer_key_id: KEY_ID.to_owned()
        }
    );
    std::fs::remove_file(path).unwrap();
}

#[test]
fn unsigned_artifact_file_is_development_only() {
    let path = temp_path("unsigned");
    write_artifact(&path, false);
    let development = DeviceTrustPolicy {
        require_signature: false,
        ..DeviceTrustPolicy::default()
    };

    let artifact = load_artifact_file_with_policy(&path, &development).unwrap();
    assert!(artifact.signature.is_none());
    assert_eq!(
        verify_artifact_trust(&artifact, &development).unwrap(),
        ArtifactTrust::Unsigned
    );

    for policy in [trusted_policy(true), DeviceTrustPolicy::default()] {
        let error = load_artifact_file_with_policy(&path, &policy).unwrap_err();
        assert!(
            error.contains("unsigned but a signature is required"),
            "{error}"
        );
    }
    std::fs::remove_file(path).unwrap();
}
