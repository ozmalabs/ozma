// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Builds the raw wasm cdylib without wasm-bindgen and executes the shared
//! trace against the real WebAssembly module in Node.js.

use std::path::{Path, PathBuf};
use std::process::Command;

fn manifest_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn wasm_file_name() -> &'static str {
    "ozma_media_intent.wasm"
}

fn build_wasm() -> PathBuf {
    // Prefer an explicitly supplied module (for example the UI public copy).
    if let Some(path) = std::env::var_os("OZMA_MEDIA_INTENT_WASM") {
        let path = PathBuf::from(path);
        assert!(
            path.is_file(),
            "OZMA_MEDIA_INTENT_WASM does not exist: {}",
            path.display()
        );
        return path;
    }

    // Always rebuild into a separate target directory so the executed module
    // reflects the current source and declarations, while `cargo test` itself
    // is running, without contending for the default target lock.
    let target_dir = manifest_dir().join("target/wasm-test-build");
    let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    let status = Command::new(cargo)
        .current_dir(manifest_dir())
        .args([
            "build",
            "--release",
            "--locked",
            "--target",
            "wasm32-unknown-unknown",
            "--target-dir",
        ])
        .arg(&target_dir)
        .status()
        .expect("run cargo build for wasm32-unknown-unknown");
    assert!(status.success(), "wasm32-unknown-unknown build failed");
    let built = target_dir
        .join("wasm32-unknown-unknown/release")
        .join(wasm_file_name());
    assert!(
        built.is_file(),
        "built wasm is missing: {}",
        built.display()
    );
    built
}

fn assert_node_trace(wasm: &Path) {
    let runner = manifest_dir().join("tests/wasm_runner.mjs");
    let trace = manifest_dir().join("tests/trace.tsv");
    let output = Command::new("node")
        .arg(&runner)
        .arg(wasm)
        .arg(&trace)
        .output()
        .expect("execute Node.js wasm trace runner");
    assert!(
        output.status.success(),
        "wasm execution failed\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("wasm trace:") && stdout.contains("steps passed"),
        "unexpected wasm runner output: {stdout}"
    );
    assert!(
        stdout.contains("wasm admission: live mutations passed"),
        "unexpected wasm admission output: {stdout}"
    );
}

#[test]
fn wasm_module_executes_shared_playback_trace() {
    let wasm = build_wasm();
    assert_node_trace(&wasm);
}
