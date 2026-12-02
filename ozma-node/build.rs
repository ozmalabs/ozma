// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
use std::{env, fs, path::PathBuf};

fn main() {
    let manifest_dir = PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").expect("manifest dir"));
    let spec_path = manifest_dir.join("../examples/device/si7021.device.json");
    println!("cargo:rerun-if-changed={}", spec_path.display());
    let spec_bytes = fs::read(&spec_path).expect("read Si7021 device IR");
    let spec: ozma_device_ir::DeviceSpec = serde_json::from_slice(&spec_bytes).expect("parse Si7021 device IR");
    let artifact = ozma_device_ir::compile(&spec).expect("validate and compile Si7021 device IR");
    let out_dir = PathBuf::from(env::var_os("OUT_DIR").expect("build output dir"));
    fs::write(out_dir.join("si7021.device-artifact.json"), artifact).expect("write compiled Si7021 artifact");
}
