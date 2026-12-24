// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Runs the declaration-compiler mutation/rejection suite used by build.rs.

use std::path::PathBuf;
use std::process::Command;

#[test]
fn declaration_binding_compiler_accepts_shared_specs_and_rejects_mutations() {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let script = manifest_dir.join("tests/test_spec_binding.py");
    let output = Command::new("python3")
        .arg(&script)
        .arg(&manifest_dir)
        .output()
        .expect("execute tests/test_spec_binding.py with python3");
    assert!(
        output.status.success(),
        "spec binding tests failed\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("spec binding tests: ok"), "{stdout}");
}
