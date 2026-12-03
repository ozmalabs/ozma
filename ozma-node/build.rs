// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
use ozma_device_ir::{
    parse_signing_seed, sign_catalog_manifest, CatalogEntry, CatalogManifest,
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
