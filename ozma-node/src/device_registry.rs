// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Build-time validated device IR artifacts embedded in the node binary.

use ozma_device_ir::{
    decode_artifact, decode_catalog_manifest, parse_revoked_key, parse_revoked_signature,
    parse_trusted_key, ArtifactError, CatalogManifest, CompiledArtifact, TrustedKey,
    MAX_ARTIFACT_BYTES, SIGNATURE_BYTES,
};
use std::collections::{BTreeMap, BTreeSet};
use std::io::Read;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

pub const TRUSTED_KEYS_ENV: &str = "OZMA_DEVICE_IR_TRUSTED_KEYS";
pub const REQUIRE_SIGNATURE_ENV: &str = "OZMA_DEVICE_IR_REQUIRE_SIGNATURE";
pub const ALLOW_UNSIGNED_ENV: &str = "OZMA_DEVICE_IR_ALLOW_UNSIGNED";
pub const REVOKED_KEYS_ENV: &str = "OZMA_DEVICE_IR_REVOKED_KEYS";
pub const REVOKED_SIGNATURES_ENV: &str = "OZMA_DEVICE_IR_REVOKED_SIGNATURES";
pub const REQUIRE_CATALOG_SIGNATURE_ENV: &str = "OZMA_DEVICE_IR_REQUIRE_CATALOG_SIGNATURE";

const CATALOG_MANIFEST: &[u8] =
    include_bytes!(concat!(env!("OUT_DIR"), "/device-catalog.manifest.json"));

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

/// How the embedded catalog manifest was trusted.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CatalogTrust {
    UnsignedDevelopment,
    Signed { signer_key_id: String },
}

/// Decode the catalog manifest embedded by `build.rs`.
pub fn embedded_catalog_manifest() -> Result<CatalogManifest, ArtifactError> {
    decode_catalog_manifest(CATALOG_MANIFEST)
}

/// Load and verify the embedded declarative device catalog. No hardware is
/// opened; callers may select a definition only after bus capabilities and
/// addresses have been explicitly configured.
pub fn embedded_catalog() -> Result<Vec<CompiledArtifact>, ArtifactError> {
    let policy = DeviceTrustPolicy::from_env().map_err(ArtifactError::TrustConfiguration)?;
    embedded_catalog_with_policy(&policy)
}

/// Load the embedded catalog against an explicit trust policy. Every embedded
/// artifact must be listed by device id and digest in the build-time manifest.
/// The manifest signature is verified whenever it is present; it is mandatory
/// with `require_catalog_signature`.
pub fn embedded_catalog_with_policy(
    policy: &DeviceTrustPolicy,
) -> Result<Vec<CompiledArtifact>, ArtifactError> {
    let artifacts = vec![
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
    ];
    let manifest = embedded_catalog_manifest()?;
    manifest.verify_artifacts(&artifacts)?;
    match catalog_trust(
        &manifest,
        policy,
        policy.require_catalog_signature,
        unix_now(),
    )? {
        CatalogTrust::Signed { signer_key_id } => tracing::info!(
            signer_key_id,
            artifacts = artifacts.len(),
            "embedded device IR catalog manifest signature verified"
        ),
        CatalogTrust::UnsignedDevelopment => tracing::warn!(
            artifacts = artifacts.len(),
            "embedded device IR catalog manifest is unsigned (development build); \
             set OZMA_DEVICE_IR_CATALOG_SIGNING_KEY when building and \
             OZMA_DEVICE_IR_REQUIRE_CATALOG_SIGNATURE=1 at runtime for release"
        ),
    }
    Ok(artifacts)
}

/// Evaluate the catalog manifest signature, if any, against a policy.
pub fn catalog_trust(
    manifest: &CatalogManifest,
    policy: &DeviceTrustPolicy,
    require_signature: bool,
    now: u64,
) -> Result<CatalogTrust, ArtifactError> {
    match &manifest.signature {
        Some(_) => {
            manifest.verify_signature(
                &policy.trusted_keys,
                &policy.revoked_keys,
                &policy.revoked_signatures,
                now,
            )?;
            Ok(CatalogTrust::Signed {
                signer_key_id: manifest
                    .signature
                    .as_ref()
                    .expect("signature checked above")
                    .signer_key_id
                    .clone(),
            })
        }
        None if require_signature => Err(ArtifactError::MissingCatalogSignature),
        None => Ok(CatalogTrust::UnsignedDevelopment),
    }
}

/// Trust policy for external device IR artifacts.
///
/// Embedded artifacts compiled into the node binary are trusted build inputs;
/// the catalog manifest and every external artifact are checked against this
/// policy. Revoked keys are rejected even when they remain in `trusted_keys`.
/// Signatures are required by default; accepting an unsigned artifact needs an
/// explicit development opt-in.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeviceTrustPolicy {
    pub trusted_keys: BTreeMap<String, TrustedKey>,
    pub revoked_keys: BTreeSet<String>,
    pub revoked_signatures: BTreeSet<[u8; SIGNATURE_BYTES]>,
    /// When true an unsigned artifact is rejected. Signed artifacts are always
    /// verified, even in optional mode.
    pub require_signature: bool,
    /// When true the embedded catalog manifest must carry a valid signature.
    pub require_catalog_signature: bool,
}

impl Default for DeviceTrustPolicy {
    fn default() -> Self {
        Self {
            trusted_keys: BTreeMap::new(),
            revoked_keys: BTreeSet::new(),
            revoked_signatures: BTreeSet::new(),
            require_signature: true,
            require_catalog_signature: false,
        }
    }
}

/// Result of evaluating one artifact against the trust policy.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ArtifactTrust {
    Unsigned,
    Signed { signer_key_id: String },
}

impl DeviceTrustPolicy {
    /// Read `OZMA_DEVICE_IR_TRUSTED_KEYS` (comma/semicolon separated
    /// `KEY_ID=PUBLIC_KEY[@not-before[@not-after]]`),
    /// `OZMA_DEVICE_IR_REVOKED_KEYS`, `OZMA_DEVICE_IR_REVOKED_SIGNATURES`,
    /// `OZMA_DEVICE_IR_REQUIRE_SIGNATURE`,
    /// `OZMA_DEVICE_IR_ALLOW_UNSIGNED` and
    /// `OZMA_DEVICE_IR_REQUIRE_CATALOG_SIGNATURE`. Signatures are required
    /// unless `OZMA_DEVICE_IR_ALLOW_UNSIGNED=true` is set explicitly.
    pub fn from_env() -> Result<Self, String> {
        Self::from_env_with_default(true)
    }

    /// Environment policy for `ozma-device-run`, whose explicit
    /// `--device-ir-require-signature` flag remains the opt-in for signing.
    pub fn from_env_dev() -> Result<Self, String> {
        Self::from_env_with_default(false)
    }

    fn from_env_with_default(require_signature_default: bool) -> Result<Self, String> {
        let keys = std::env::var(TRUSTED_KEYS_ENV).ok();
        let require = std::env::var(REQUIRE_SIGNATURE_ENV).ok();
        let mut policy = Self {
            require_signature: require_signature_default,
            ..Self::default()
        };
        if let Some(entries) = keys.as_deref() {
            for entry in split_entries(entries) {
                policy.add_trusted_key(entry)?;
            }
        }
        if let Some(value) = require.as_deref() {
            policy.require_signature = parse_bool(REQUIRE_SIGNATURE_ENV, value)?;
        }
        if let Ok(value) = std::env::var(ALLOW_UNSIGNED_ENV) {
            if parse_bool(ALLOW_UNSIGNED_ENV, &value)? {
                if require.is_some() && policy.require_signature {
                    return Err(format!(
                        "{ALLOW_UNSIGNED_ENV} cannot be combined with an explicit \
                         {REQUIRE_SIGNATURE_ENV}=true"
                    ));
                }
                policy.require_signature = false;
            }
        }
        if let Ok(entries) = std::env::var(REVOKED_KEYS_ENV) {
            for entry in split_entries(&entries) {
                policy.add_revoked_key(entry)?;
            }
        }
        if let Ok(entries) = std::env::var(REVOKED_SIGNATURES_ENV) {
            for entry in split_entries(&entries) {
                policy.add_revoked_signature(entry)?;
            }
        }
        if let Ok(value) = std::env::var(REQUIRE_CATALOG_SIGNATURE_ENV) {
            policy.require_catalog_signature = parse_bool(REQUIRE_CATALOG_SIGNATURE_ENV, &value)?;
        }
        Ok(policy)
    }

    /// Parse explicit trusted-key and signature-requirement configuration.
    /// `None` leaves the default (signatures required).
    pub fn from_config(
        trusted_keys: Option<&str>,
        require_signature: Option<&str>,
    ) -> Result<Self, String> {
        let mut policy = Self::default();
        if let Some(entries) = trusted_keys {
            for entry in split_entries(entries) {
                policy.add_trusted_key(entry)?;
            }
        }
        if let Some(value) = require_signature {
            policy.require_signature = parse_bool(REQUIRE_SIGNATURE_ENV, value)?;
        }
        Ok(policy)
    }

    /// Build a policy from repeated CLI values. `None` keeps the default
    /// (signature required); `allow_unsigned` is the explicit development
    /// override and cannot be combined with an explicit requirement.
    pub fn from_cli(
        trusted_keys: &[String],
        revoked_keys: &[String],
        revoked_signatures: &[String],
        require_signature: Option<bool>,
        allow_unsigned: bool,
    ) -> Result<Self, String> {
        if require_signature == Some(true) && allow_unsigned {
            return Err(
                "--device-ir-require-signature cannot be combined with --device-ir-allow-unsigned"
                    .to_owned(),
            );
        }
        let require_signature = match (require_signature, allow_unsigned) {
            (Some(value), _) => value,
            (None, true) => false,
            (None, false) => true,
        };
        let mut policy = Self {
            require_signature,
            ..Self::default()
        };
        for entry in trusted_keys {
            policy.add_trusted_key(entry)?;
        }
        for entry in revoked_keys {
            policy.add_revoked_key(entry)?;
        }
        for entry in revoked_signatures {
            policy.add_revoked_signature(entry)?;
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

    pub fn add_revoked_key(&mut self, key_id: &str) -> Result<(), String> {
        let key_id =
            parse_revoked_key(key_id).map_err(|error| format!("invalid revoked key: {error}"))?;
        self.revoked_keys.insert(key_id);
        Ok(())
    }

    pub fn add_revoked_signature(&mut self, encoded: &str) -> Result<(), String> {
        let signature = parse_revoked_signature(encoded)
            .map_err(|error| format!("invalid revoked signature: {error}"))?;
        self.revoked_signatures.insert(signature);
        Ok(())
    }
}

fn split_entries(value: &str) -> impl Iterator<Item = &str> {
    value
        .split([',', ';'])
        .map(str::trim)
        .filter(|entry| !entry.is_empty())
}

fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or(0)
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
    verify_artifact_trust_at(artifact, policy, unix_now())
}

/// Check one decoded artifact against the policy at an explicit Unix-second
/// instant (used by tests and deterministic callers).
pub fn verify_artifact_trust_at(
    artifact: &CompiledArtifact,
    policy: &DeviceTrustPolicy,
    now: u64,
) -> Result<ArtifactTrust, ArtifactError> {
    match &artifact.signature {
        Some(envelope) => {
            artifact.verify_signature(
                &policy.trusted_keys,
                &policy.revoked_keys,
                &policy.revoked_signatures,
                now,
            )?;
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
    use ozma_device_ir::{compile, sign_artifact, sign_catalog_manifest, signing_public_key};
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
        let mut policy = DeviceTrustPolicy::default();
        policy.trusted_keys.insert(
            KEY_ID.to_owned(),
            TrustedKey::new(signing_public_key(&SEED).unwrap()),
        );
        policy
    }

    fn development_policy() -> DeviceTrustPolicy {
        DeviceTrustPolicy {
            require_signature: false,
            ..DeviceTrustPolicy::default()
        }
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
        let artifact = load_artifact_file_with_policy(&path, &development_policy()).unwrap();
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
        policy.trusted_keys.insert(
            "other-key".to_owned(),
            TrustedKey::new(signing_public_key(&[12u8; 32]).unwrap()),
        );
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
        let artifact = load_artifact_file_with_policy(&path, &development_policy()).unwrap();
        assert_eq!(artifact.device_id, "si7021");
        assert_eq!(
            verify_artifact_trust(&artifact, &development_policy()).unwrap(),
            ArtifactTrust::Unsigned
        );
        assert!(matches!(
            load_artifact_file_with_policy(&path, &DeviceTrustPolicy::default()),
            Err(error) if error.contains("unsigned but a signature is required")
        ));
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn parses_trust_environment_configuration() {
        let public = signing_public_key(&SEED).unwrap();
        let public_hex = hex(&public);
        let trusted = format!("{KEY_ID}={public_hex},other-key={public_hex}");
        let policy = DeviceTrustPolicy::from_config(Some(&trusted), Some("yes")).unwrap();
        assert!(policy.require_signature);
        assert_eq!(policy.trusted_keys.len(), 2);
        assert!(policy.trusted_keys.contains_key(KEY_ID));

        assert!(
            DeviceTrustPolicy::from_config(Some(&trusted), None)
                .unwrap()
                .require_signature
        );

        let policy = DeviceTrustPolicy::from_config(Some(&trusted), Some("false")).unwrap();
        assert!(!policy.require_signature);

        let invalid = DeviceTrustPolicy::from_config(Some("broken"), None).unwrap_err();
        assert!(invalid.contains("invalid trusted key"), "{invalid}");
        let invalid = DeviceTrustPolicy::from_config(None, Some("maybe")).unwrap_err();
        assert!(invalid.contains("invalid"), "{invalid}");
    }

    #[test]
    fn policy_from_cli_accepts_bounds_and_revocations() {
        let public_hex = hex(&signing_public_key(&SEED).unwrap());
        let signature_hex = "ab".repeat(SIGNATURE_BYTES);
        let policy = DeviceTrustPolicy::from_cli(
            &[format!("{KEY_ID}={public_hex}@100@200")],
            &[KEY_ID.to_owned()],
            &[signature_hex],
            Some(true),
            false,
        )
        .unwrap();
        assert!(policy.require_signature);
        let trusted = policy.trusted_keys.get(KEY_ID).unwrap();
        assert_eq!(trusted.not_before, Some(100));
        assert_eq!(trusted.not_after, Some(200));
        assert!(policy.revoked_keys.contains(KEY_ID));
        assert_eq!(policy.revoked_signatures.len(), 1);

        let default = DeviceTrustPolicy::from_cli(&[], &[], &[], None, false).unwrap();
        assert!(default.require_signature);
        let development = DeviceTrustPolicy::from_cli(&[], &[], &[], None, true).unwrap();
        assert!(!development.require_signature);
        assert!(DeviceTrustPolicy::from_cli(&[], &[], &[], Some(true), true)
            .unwrap_err()
            .contains("cannot be combined"));

        let invalid =
            DeviceTrustPolicy::from_cli(&[], &["bad key id".to_owned()], &[], None, false)
                .unwrap_err();
        assert!(invalid.contains("invalid revoked key"), "{invalid}");
    }

    #[test]
    fn rejects_revoked_signer_and_revoked_signature() {
        let path = temp_path("revoked");
        // ML-DSA signing is hedged, so revoke the signature from the exact
        // bytes written to disk rather than re-signing the artifact.

        let bytes = signed_bytes();
        std::fs::write(&path, &bytes).unwrap();

        let mut revoked_key = trusted_policy();
        revoked_key.add_revoked_key(KEY_ID).unwrap();
        let error = load_artifact_file_with_policy(&path, &revoked_key).unwrap_err();
        assert!(error.contains("has been revoked"), "{error}");

        let artifact = decode_artifact(&bytes).unwrap();
        let signature = artifact.signature.as_ref().unwrap().signature_hex.clone();
        let mut revoked_signature = trusted_policy();
        revoked_signature.add_revoked_signature(&signature).unwrap();
        let error = load_artifact_file_with_policy(&path, &revoked_signature).unwrap_err();
        assert!(error.contains("signature has been revoked"), "{error}");

        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn rotation_bounds_reject_expired_and_not_yet_valid_keys() {
        let path = temp_path("rotation");
        std::fs::write(&path, signed_bytes()).unwrap();
        let artifact = decode_artifact(&signed_bytes()).unwrap();
        let mut policy = trusted_policy();

        policy.trusted_keys.insert(
            KEY_ID.to_owned(),
            TrustedKey {
                public_key: signing_public_key(&SEED).unwrap(),
                not_before: None,
                not_after: Some(100),
            },
        );
        assert!(matches!(
            verify_artifact_trust_at(&artifact, &policy, 101),
            Err(ArtifactError::SignerExpired { .. })
        ));

        policy.trusted_keys.insert(
            KEY_ID.to_owned(),
            TrustedKey {
                public_key: signing_public_key(&SEED).unwrap(),
                not_before: Some(200),
                not_after: None,
            },
        );
        assert!(matches!(
            verify_artifact_trust_at(&artifact, &policy, 199),
            Err(ArtifactError::SignerNotYetValid { .. })
        ));
        verify_artifact_trust_at(&artifact, &policy, 200).unwrap();

        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn embedded_catalog_manifest_matches_artifacts_and_reports_unsigned_mode() {
        let artifacts = embedded_catalog().unwrap();
        let manifest = embedded_catalog_manifest().unwrap();
        manifest.verify_artifacts(&artifacts).unwrap();

        let unsigned = CatalogManifest {
            signature: None,
            ..manifest
        };
        let policy = DeviceTrustPolicy::default();
        assert_eq!(
            catalog_trust(&unsigned, &policy, false, 1_766_000_000).unwrap(),
            CatalogTrust::UnsignedDevelopment
        );
        assert!(matches!(
            catalog_trust(&unsigned, &policy, true, 1_766_000_000),
            Err(ArtifactError::MissingCatalogSignature)
        ));
    }

    #[test]
    fn catalog_manifest_signature_is_verified_and_tampering_is_rejected() {
        let mut manifest = embedded_catalog_manifest().unwrap();
        manifest.signature = None;
        sign_catalog_manifest(&mut manifest, KEY_ID, &SEED, Some(1_766_000_000)).unwrap();
        let policy = trusted_policy();
        assert_eq!(
            catalog_trust(&manifest, &policy, true, 1_766_000_000).unwrap(),
            CatalogTrust::Signed {
                signer_key_id: KEY_ID.to_owned()
            }
        );

        let mut tampered = manifest.clone();
        tampered.artifacts[0].spec_digest = "0".repeat(64);
        assert!(matches!(
            catalog_trust(&tampered, &policy, true, 1_766_000_000),
            Err(ArtifactError::BadCatalogSignature)
        ));

        let mut revoked = trusted_policy();
        revoked.add_revoked_key(KEY_ID).unwrap();
        assert!(matches!(
            catalog_trust(&manifest, &revoked, true, 1_766_000_000),
            Err(ArtifactError::RevokedSigner(_))
        ));
    }

    #[cfg(unix)]
    #[test]
    fn release_signing_script_requires_key_and_supports_dry_run() {
        use std::process::Command;

        let script =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../scripts/sign-device-artifacts.sh");
        let run = |key: Option<&str>| {
            let mut command = Command::new("bash");
            command
                .arg(&script)
                .arg("--dry-run")
                .env_remove("DEVICE_IR_SIGNING_KEY")
                .env_remove("DEVICE_IR_SIGNING_KEY_ID")
                .env_remove("OZMA_DEVICE_IR_DIST_DIR");
            if let Some(key) = key {
                command
                    .env("DEVICE_IR_SIGNING_KEY", key)
                    .env("DEVICE_IR_SIGNING_KEY_ID", "test-key");
            }
            command.output().unwrap()
        };

        let missing = run(None);
        assert!(!missing.status.success());
        let stderr = String::from_utf8_lossy(&missing.stderr);
        assert!(stderr.contains("DEVICE_IR_SIGNING_KEY"), "{stderr}");

        let dry_run = run(Some(&"00".repeat(32)));
        assert!(dry_run.status.success());
        let stdout = String::from_utf8_lossy(&dry_run.stdout);
        assert!(stdout.contains("dry run"), "{stdout}");
        assert!(!stdout.contains("00000000000000000000000000000000"));
    }

    fn hex(bytes: &[u8]) -> String {
        bytes.iter().map(|byte| format!("{byte:02x}")).collect()
    }
}
