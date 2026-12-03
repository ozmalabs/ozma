// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
use ozma_device_ir::{
    sign_catalog_manifest, signing_public_key, CatalogEntry, CatalogManifest,
    CATALOG_MANIFEST_VERSION,
};
use std::{env, fs, path::PathBuf};

fn main() {
    println!("cargo:rerun-if-env-changed=OZMA_DEVICE_IR_CATALOG_SIGNING_KEY");
    println!("cargo:rerun-if-env-changed=OZMA_DEVICE_IR_CATALOG_SIGNING_KEY_ID");

    let manifest_dir = PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").expect("manifest dir"));
    let out_dir = PathBuf::from(env::var_os("OUT_DIR").expect("build output dir"));
    let mut entries = Vec::new();
    for device_id in [
        "si7021",
        "sht31",
        "ina219",
        "ina226",
        "bme280",
        "scd40",
        "lis3dh",
        "adxl345",
        "ws2812",
        "stusb4500",
        "linux-typec-port",
    ] {
        let spec_path = manifest_dir.join(format!("../examples/device/{device_id}.device.json"));
        println!("cargo:rerun-if-changed={}", spec_path.display());
        let spec_bytes = fs::read(&spec_path)
            .unwrap_or_else(|error| panic!("read {device_id} device IR: {error}"));
        let spec: ozma_device_ir::DeviceSpec = serde_json::from_slice(&spec_bytes)
            .unwrap_or_else(|error| panic!("parse {device_id} device IR: {error}"));
        let artifact = ozma_device_ir::compile(&spec)
            .unwrap_or_else(|error| panic!("validate and compile {device_id} device IR: {error}"));
        let decoded = ozma_device_ir::decode_artifact(&artifact)
            .unwrap_or_else(|error| panic!("decode compiled {device_id} artifact: {error}"));
        entries.push(CatalogEntry {
            device_id: decoded.device_id,
            spec_digest: decoded.spec_digest,
        });
        fs::write(
            out_dir.join(format!("{device_id}.device-artifact.json")),
            artifact,
        )
        .unwrap_or_else(|error| panic!("write compiled {device_id} artifact: {error}"));
    }

    let mut manifest = CatalogManifest {
        manifest_version: CATALOG_MANIFEST_VERSION,
        artifacts: entries,
        signature: None,
    };
    if let Some(key) = env::var_os("OZMA_DEVICE_IR_CATALOG_SIGNING_KEY") {
        let key = key.to_string_lossy();
        let key = key.trim();
        if !key.is_empty() {
            let key_id = env::var("OZMA_DEVICE_IR_CATALOG_SIGNING_KEY_ID").unwrap_or_else(|_| {
                panic!(
                    "OZMA_DEVICE_IR_CATALOG_SIGNING_KEY is set but \
                     OZMA_DEVICE_IR_CATALOG_SIGNING_KEY_ID is not"
                )
            });
            let seed = parse_signing_seed(key)
                .unwrap_or_else(|error| panic!("invalid catalog signing key: {error}"));
            sign_catalog_manifest(&mut manifest, &key_id, &seed, None)
                .unwrap_or_else(|error| panic!("sign device catalog manifest: {error}"));
        }
    }
    let bytes = serde_json::to_vec_pretty(&manifest).expect("serialize device catalog manifest");
    fs::write(out_dir.join("device-catalog.manifest.json"), bytes)
        .unwrap_or_else(|error| panic!("write device catalog manifest: {error}"));
}

/// Accept the same key material as `ozma-device-sign`: a 32-byte seed as 64
/// hex characters or a 64-byte libsodium-style secret key as 128 hex chars.
/// The private key is never printed.
fn parse_signing_seed(encoded: &str) -> Result<[u8; 32], String> {
    let bytes = match encoded.len() {
        64 | 128 => decode_hex(encoded).ok_or_else(|| "signing key is not valid hex".to_owned())?,
        _ => {
            return Err(
                "signing key must be a 32-byte seed (64 hex chars) or a 64-byte secret key \
                 (128 hex chars)"
                    .to_owned(),
            )
        }
    };
    let mut seed = [0u8; 32];
    seed.copy_from_slice(&bytes[..32]);
    if bytes.len() == 64 && bytes[32..] != signing_public_key(&seed) {
        return Err("64-byte signing key public half does not match its seed".to_owned());
    }
    Ok(seed)
}

fn decode_hex(encoded: &str) -> Option<Vec<u8>> {
    let mut bytes = Vec::with_capacity(encoded.len() / 2);
    let raw = encoded.as_bytes();
    for pair in (0..raw.len()).step_by(2) {
        bytes.push((nibble(raw[pair])? << 4) | nibble(raw[pair + 1])?);
    }
    Some(bytes)
}

fn nibble(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}
