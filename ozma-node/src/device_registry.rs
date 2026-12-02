// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Build-time validated device IR artifacts embedded in the node binary.

use ozma_device_ir::{ArtifactError, CompiledArtifact, MAX_ARTIFACT_BYTES, decode_artifact};
use std::io::Read;
use std::path::Path;

const SI7021: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/si7021.device-artifact.json"));
const SHT31: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/sht31.device-artifact.json"));
const INA219: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/ina219.device-artifact.json"));
const INA226: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/ina226.device-artifact.json"));
const BME280: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/bme280.device-artifact.json"));
const SCD40: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/scd40.device-artifact.json"));
const LIS3DH: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/lis3dh.device-artifact.json"));
const ADXL345: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/adxl345.device-artifact.json"));
const WS2812: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/ws2812.device-artifact.json"));
const STUSB4500: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/stusb4500.device-artifact.json"));
const LINUX_TYPEC_PORT: &[u8] =
    include_bytes!(concat!(env!("OUT_DIR"), "/linux-typec-port.device-artifact.json"));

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

/// Load one explicitly configured artifact. Input is bounded before JSON
/// decoding and every artifact is revalidated against the runtime ABI/digest.
pub fn load_artifact_file(path: &Path) -> Result<CompiledArtifact, String> {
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
    decode_artifact(&bytes)
        .map_err(|error| format!("invalid device IR artifact {}: {error}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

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

    #[test]
    fn embedded_catalog_contains_current_device_definitions() {
        let catalog = embedded_catalog().unwrap();
        assert!(
            catalog
                .iter()
                .any(|artifact| artifact.device_id == "si7021")
        );
        assert!(catalog.iter().any(|artifact| artifact.device_id == "sht31"));
        assert!(
            catalog
                .iter()
                .any(|artifact| artifact.device_id == "ina219")
        );
        assert!(
            catalog
                .iter()
                .any(|artifact| artifact.device_id == "ina226")
        );
        assert!(
            catalog
                .iter()
                .any(|artifact| artifact.device_id == "bme280")
        );
        assert!(catalog.iter().any(|artifact| artifact.device_id == "scd40"));
        assert!(
            catalog
                .iter()
                .any(|artifact| artifact.device_id == "lis3dh")
        );
        assert!(
            catalog
                .iter()
                .any(|artifact| artifact.device_id == "adxl345")
        );
        assert!(
            catalog
                .iter()
                .any(|artifact| artifact.device_id == "ws2812")
        );
        assert!(catalog.iter().any(|artifact| artifact.device_id == "stusb4500"));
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
        let artifact = load_artifact_file(&path).unwrap();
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
}
