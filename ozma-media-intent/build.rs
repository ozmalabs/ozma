// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Compiles the shared Application IR and InterfaceIntent declarations into
//! reducer task bindings at build time using Python's standard library. Any
//! missing, ambiguous or mismatched declaration fails the build.

use std::env;
use std::path::PathBuf;
use std::process::Command;

fn main() {
    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"));
    let script = manifest_dir.join("build/spec_binding.py");
    let application = manifest_dir.join("spec/media-application-ir.json");
    let intent = manifest_dir.join("spec/media-interface-intent.json");

    for path in [&script, &application, &intent] {
        println!("cargo:rerun-if-changed={}", path.display());
    }

    let output_path = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR")).join("task_bindings.rs");
    let output = Command::new("python3")
        .arg(&script)
        .arg(&application)
        .arg(&intent)
        .arg(&output_path)
        .output()
        .unwrap_or_else(|error| panic!("media-intent binding: cannot run python3: {error}"));
    if !output.status.success() {
        panic!(
            "media-intent binding failed:\n{}{}",
            String::from_utf8_lossy(&output.stderr),
            String::from_utf8_lossy(&output.stdout)
        );
    }
    assert!(
        output_path.is_file(),
        "media-intent binding: generated file missing: {}",
        output_path.display()
    );
}
