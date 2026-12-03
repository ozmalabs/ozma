// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Build-time validated device IR artifacts embedded in the node binary.

use ozma_device_ir::{
    decode_artifact, parse_trusted_key, ArtifactError, CompiledArtifact, MAX_ARTIFACT_BYTES,
};
use std::collections::BTreeMap;
use std::io::Read;
use std::path::Path;

pub const TRUSTED_KEYS_ENV: &str = "OZMA_DEVICE_IR_TRUSTED_KEYS";
pub const REQUIRE_SIGNATURE_ENV: &str = "OZMA_DEVICE_IR_REQUIRE_SIGNATURE";

const SI7021: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/si7021.device-artifact.json"));
const SHT31: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/sht31.device-artifact.json"));
const INA219: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/ina219.device-artifact.json"));
const INA226: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/ina226.device-artifact.json"));
const BME280: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/bme280.device-artifact.json"));
const SCD40: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/scd40.device-artifact.json"));
const LIS3DH: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/lis3dh.device-artifact.json"));
const ADXL345: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/adxl345.device-artifact.json"));
const WS2812: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/ws2812.device-artifact.json"));
const STUSB4500: &[u8] =
    include_bytes!(concat!(env!("OUT_DIR"), "/stusb4500.device-artifact.json"));
const LINUX_TYPEC_PORT: &[u8] = include_bytes!(concat!(
    env!("OUT_DIR"),
    "/linux-typec-port.device-artifact.json"
));

/// Load and verify the embedded declarative device catalog. No hardware is
/// opened; callers may select a definition only after bus capabilities and
/// addresses have been explicitly configured.
pub fn embedded_catalog() -> Result<Vec<CompiledArtifact>, ArtifactError> {
    Ok(vec![
        decode_artifact(SI7021)?,
        decode_artifact(SHT31)?,
        decode_artifact(INA219)?,
        decode_artifact(INA226)?,
        decode_artifact(BME280)?,
        decode_artifact(SCD40)?,
        decode_artifact(LIS3DH)?,
        decode_artifact(ADXL345)?,
        decode_artifact(WS2812)?,
        decode_artifact(STUSB4500)?,
        decode_artifact(LINUX_TYPEC_PORT)?,
    ])
}

/// Trust policy for external device IR artifacts.
///
/// Embedded artifacts compiled into the node binary are trusted build inputs
/// and are not subject to this policy; it applies to files supplied at runtime.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DeviceTrustPolicy {
    pub trusted_keys: BTreeMap<String, [u8; 32]>,
    /// When true an unsigned artifact is rejected. Signed artifacts are always
    /// verified, even in optional mode.
    pub require_signature: bool,
}

/// Result of evaluating one artifact against the trust policy.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ArtifactTrust {
    Unsigned,
    Signed { signer_key_id: String },
}

impl DeviceTrustPolicy {
    /// Read `OZMA_DEVICE_IR_TRUSTED_KEYS` (`key-id=hex[,key-id=hex...]`) and
    /// `OZMA_DEVICE_IR_REQUIRE_SIGNATURE` (`true`/`false`).
    pub fn from_env() -> Result<Self, String> {
        let keys = std::env::var(TRUSTED_KEYS_ENV).ok();
        let require = std::env::var(REQUIRE_SIGNATURE_ENV).ok();
        Self::from_config(keys.as_deref(), require.as_deref())
    }

    /// Parse explicit configuration values. `None` leaves the default.
    pub fn from_config(
        trusted_keys: Option<&str>,
        require_signature: Option<&str>,
    ) -> Result<Self, String> {
        let mut policy = Self::default();
        if let Some(entries) = trusted_keys {
            for entry in entries
                .split([',', ';'])
                .map(str::trim)
                .filter(|entry| !entry.is_empty())
            {
                policy.add_trusted_key(entry)?;
            }
        }
        if let Some(value) = require_signature {
            policy.require_signature = parse_bool(REQUIRE_SIGNATURE_ENV, value)?;
        }
        Ok(policy)
    }

    /// Build a policy from repeated CLI `KEY_ID=PUBLIC_KEY` values.
    pub fn from_cli(trusted_keys: &[String], require_signature: bool) -> Result<Self, String> {
        let mut policy = Self {
            require_signature,
            ..Self::default()
        };
        for entry in trusted_keys {
            policy.add_trusted_key(entry)?;
        }
        Ok(policy)
    }

    pub fn add_trusted_key(&mut self, spec: &str) -> Result<(), String> {
        let (key_id, key) =
            parse_trusted_key(spec).map_err(|error| format!("invalid trusted key: {error}"))?;
        if self.trusted_keys.insert(key_id.clone(), key).is_some() {
            return Err(format!("duplicate trusted device IR key id `{key_id}`"));
        }
        Ok(())
    }
}

fn parse_bool(name: &str, value: &str) -> Result<bool, String> {
    match value.trim().to_ascii_lowercase().as_str() {
        "" | "0" | "false" | "no" | "off" => Ok(false),
        "1" | "true" | "yes" | "on" => Ok(true),
        other => Err(format!(
            "invalid {name} value {other:?}; expected true/false, 1/0, yes/no, or on/off"
        )),
    }
}

/// Check one decoded artifact against the policy. The digest has already been
/// validated by `decode_artifact`; signed artifacts are additionally verified
/// against the trusted key set.
pub fn verify_artifact_trust(
    artifact: &CompiledArtifact,
    policy: &DeviceTrustPolicy,
) -> Result<ArtifactTrust, ArtifactError> {
    match &artifact.signature {
        Some(envelope) => {
            artifact.verify_signature(&policy.trusted_keys)?;
            Ok(ArtifactTrust::Signed {
                signer_key_id: envelope.signer_key_id.clone(),
            })
        }
        None if policy.require_signature => Err(ArtifactError::MissingSignature),
        None => Ok(ArtifactTrust::Unsigned),
    }
}

/// Load one explicitly configured artifact. Input is bounded before JSON
/// decoding and every artifact is revalidated against the runtime ABI/digest.
/// The trust policy is read from the environment.
pub fn load_artifact_file(path: &Path) -> Result<CompiledArtifact, String> {
    let policy = DeviceTrustPolicy::from_env()
        .map_err(|error| format!("invalid device IR trust configuration: {error}"))?;
    load_artifact_file_with_policy(path, &policy)
}

/// Load one artifact and enforce an explicit trust policy.
pub fn load_artifact_file_with_policy(
    path: &Path,
    policy: &DeviceTrustPolicy,
) -> Result<CompiledArtifact, String> {
    let file = std::fs::File::open(path)
        .map_err(|error| format!("open device IR artifact {}: {error}", path.display()))?;
    let mut bytes = Vec::new();
    file.take((MAX_ARTIFACT_BYTES + 1) as u64)
        .read_to_end(&mut bytes)
        .map_err(|error| format!("read device IR artifact {}: {error}", path.display()))?;
    if bytes.len() > MAX_ARTIFACT_BYTES {
        return Err(format!(
            "device IR artifact {} exceeds {MAX_ARTIFACT_BYTES} bytes",
            path.display()
        ));
    }
    let artifact = decode_artifact(&bytes)
        .map_err(|error| format!("invalid device IR artifact {}: {error}", path.display()))?;
    let trust = verify_artifact_trust(&artifact, policy)
        .map_err(|error| format!("untrusted device IR artifact {}: {error}", path.display()))?;
    match trust {
        ArtifactTrust::Signed { signer_key_id } => tracing::info!(
            path = %path.display(),
            signer_key_id,
            "device IR artifact signature verified"
        ),
        ArtifactTrust::Unsigned => tracing::warn!(
            path = %path.display(),
            "device IR artifact is unsigned; accepted because signature verification is not required"
        ),
    }
    Ok(artifact)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ozma_device_ir::{compile, sign_artifact, signing_public_key};
    use std::time::{SystemTime, UNIX_EPOCH};

    const SEED: [u8; 32] = [11u8; 32];
    const KEY_ID: &str = "node-test-key";

    fn temp_path(name: &str) -> std::path::PathBuf {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        std::env::temp_dir().join(format!(
            "ozma-device-ir-{name}-{}-{nonce}",
            std::process::id()
        ))
    }

    fn compiled() -> Vec<u8> {
        let spec: ozma_device_ir::DeviceSpec =
            serde_json::from_str(include_str!("../../examples/device/si7021.device.json")).unwrap();
        compile(&spec).unwrap()
    }

    fn signed_bytes() -> Vec<u8> {
        let mut artifact = decode_artifact(&compiled()).unwrap();
        sign_artifact(&mut artifact, KEY_ID, &SEED, Some(1_766_000_000)).unwrap();
        serde_json::to_vec(&artifact).unwrap()
    }

    fn trusted_policy() -> DeviceTrustPolicy {
        let mut policy = DeviceTrustPolicy {
            require_signature: true,
            ..DeviceTrustPolicy::default()
        };
        policy
            .trusted_keys
            .insert(KEY_ID.to_owned(), signing_public_key(&SEED));
        policy
    }

    #[test]
    fn embedded_catalog_contains_current_device_definitions() {
        let catalog = embedded_catalog().unwrap();
        assert!(catalog
            .iter()
            .any(|artifact| artifact.device_id == "si7021"));
        assert!(catalog.iter().any(|artifact| artifact.device_id == "sht31"));
        assert!(catalog
            .iter()
            .any(|artifact| artifact.device_id == "ina219"));
        assert!(catalog
            .iter()
            .any(|artifact| artifact.device_id == "ina226"));
        assert!(catalog
            .iter()
            .any(|artifact| artifact.device_id == "bme280"));
        assert!(catalog.iter().any(|artifact| artifact.device_id == "scd40"));
        assert!(catalog
            .iter()
            .any(|artifact| artifact.device_id == "lis3dh"));
        assert!(catalog
            .iter()
            .any(|artifact| artifact.device_id == "adxl345"));
        assert!(catalog
            .iter()
            .any(|artifact| artifact.device_id == "ws2812"));
        assert!(catalog
            .iter()
            .any(|artifact| artifact.device_id == "stusb4500"));
        assert!(catalog
            .iter()
            .any(|artifact| artifact.device_id == "linux-typec-port"));
    }

    #[test]
    fn loads_and_revalidates_explicit_artifact_file() {
        let spec: ozma_device_ir::DeviceSpec =
            serde_json::from_str(include_str!("../../examples/device/si7021.device.json")).unwrap();
        let bytes = ozma_device_ir::compile(&spec).unwrap();
        let path = temp_path("valid");
        std::fs::write(&path, bytes).unwrap();
        let artifact =
            load_artifact_file_with_policy(&path, &DeviceTrustPolicy::default()).unwrap();
        assert_eq!(artifact.device_id, "si7021");
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn rejects_oversized_external_artifact_before_decode() {
        let path = temp_path("oversized");
        std::fs::write(&path, vec![b' '; MAX_ARTIFACT_BYTES + 1]).unwrap();
        let error = load_artifact_file(&path).unwrap_err();
        assert!(error.contains("exceeds"));
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn loads_signed_artifact_with_trusted_key() {
        let path = temp_path("signed");
        std::fs::write(&path, signed_bytes()).unwrap();
        let artifact = load_artifact_file_with_policy(&path, &trusted_policy()).unwrap();
        assert_eq!(artifact.device_id, "si7021");
        assert_eq!(
            verify_artifact_trust(&artifact, &trusted_policy()).unwrap(),
            ArtifactTrust::Signed {
                signer_key_id: KEY_ID.to_owned()
            }
        );
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn rejects_signed_artifact_from_unknown_key() {
        let path = temp_path("unknown-key");
        std::fs::write(&path, signed_bytes()).unwrap();
        let mut policy = trusted_policy();
        policy.trusted_keys.clear();
        policy
            .trusted_keys
            .insert("other-key".to_owned(), signing_public_key(&[12u8; 32]));
        let error = load_artifact_file_with_policy(&path, &policy).unwrap_err();
        assert!(error.contains("untrusted key"), "{error}");
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn rejects_unsigned_artifact_when_signature_is_required() {
        let path = temp_path("unsigned-required");
        std::fs::write(&path, compiled()).unwrap();
        let error = load_artifact_file_with_policy(&path, &trusted_policy()).unwrap_err();
        assert!(
            error.contains("unsigned but a signature is required"),
            "{error}"
        );
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn accepts_unsigned_artifact_in_development_mode() {
        let path = temp_path("unsigned-optional");
        std::fs::write(&path, compiled()).unwrap();
        let artifact =
            load_artifact_file_with_policy(&path, &DeviceTrustPolicy::default()).unwrap();
        assert_eq!(artifact.device_id, "si7021");
        assert_eq!(
            verify_artifact_trust(&artifact, &DeviceTrustPolicy::default()).unwrap(),
            ArtifactTrust::Unsigned
        );
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn parses_trust_environment_configuration() {
        let public = signing_public_key(&SEED);
        let public_hex = hex(&public);
        let trusted = format!("{KEY_ID}={public_hex},other-key={public_hex}");
        let policy = DeviceTrustPolicy::from_config(Some(&trusted), Some("yes")).unwrap();
        assert!(policy.require_signature);
        assert_eq!(policy.trusted_keys.len(), 2);
        assert!(policy.trusted_keys.contains_key(KEY_ID));

        let policy = DeviceTrustPolicy::from_config(Some(&trusted), Some("false")).unwrap();
        assert!(!policy.require_signature);

        let invalid = DeviceTrustPolicy::from_config(Some("broken"), None).unwrap_err();
        assert!(invalid.contains("invalid trusted key"), "{invalid}");
        let invalid = DeviceTrustPolicy::from_config(None, Some("maybe")).unwrap_err();
        assert!(invalid.contains("invalid"), "{invalid}");
    }

    fn hex(bytes: &[u8]) -> String {
        bytes.iter().map(|byte| format!("{byte:02x}")).collect()
    }
}
