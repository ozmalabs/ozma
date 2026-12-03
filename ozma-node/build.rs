// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
use std::{env, fs, path::PathBuf};

fn main() {
    let manifest_dir = PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").expect("manifest dir"));
    let out_dir = PathBuf::from(env::var_os("OUT_DIR").expect("build output dir"));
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
        fs::write(
            out_dir.join(format!("{device_id}.device-artifact.json")),
            artifact,
        )
        .unwrap_or_else(|error| panic!("write compiled {device_id} artifact: {error}"));
    }
}
