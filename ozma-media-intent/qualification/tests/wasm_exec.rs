// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Builds the raw wasm qualification module and executes the pinned I5 corpus
//! and adapter trace in Node.js WebAssembly.

use std::path::{Path, PathBuf};
use std::process::Command;

fn manifest_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn wasm_file_name() -> &'static str {
    "ozma_media_qualification.wasm"
}

fn build_wasm() -> PathBuf {
    if let Some(path) = std::env::var_os("OZMA_MEDIA_QUAL_WASM") {
        let path = PathBuf::from(path);
        assert!(
            path.is_file(),
            "OZMA_MEDIA_QUAL_WASM does not exist: {}",
            path.display()
        );
        return path;
    }
    let target_dir = manifest_dir().join("target/wasm-test-build");
    let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    let status = Command::new(cargo)
        .current_dir(manifest_dir())
        .args([
            "build",
            "--release",
            "--locked",
            "--offline",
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

fn assert_node_execution(wasm: &Path) {
    let runner = manifest_dir().join("tests/wasm_runner.mjs");
    let adapter = manifest_dir().join("fixtures/adapter-trace.json");
    let output = Command::new("node")
        .arg(&runner)
        .arg(wasm)
        .arg(&adapter)
        .output()
        .expect("execute Node.js wasm runner");
    assert!(
        output.status.success(),
        "wasm execution failed\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("wasm owner trace: 13 cases passed"),
        "{stdout}"
    );
    assert!(
        stdout.contains("wasm adapter trace:") && stdout.contains("cases passed"),
        "{stdout}"
    );
    assert!(
        stdout.contains("wasm invalid-input refusal: ok"),
        "{stdout}"
    );
    assert!(
        stdout.contains("wasm qualification: exports") && stdout.contains("no imports"),
        "{stdout}"
    );
}

#[test]
fn wasm_module_executes_i5_vectors_and_adapter_trace() {
    let wasm = build_wasm();
    assert_node_execution(&wasm);
}
