// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Runs the shared Application IR / InterfaceIntent schema validation.

use std::path::PathBuf;
use std::process::Command;

#[test]
fn application_ir_and_interface_intent_fixtures_validate() {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let script = manifest_dir.join("tests/validate_fixtures.py");
    let output = Command::new("python3")
        .arg(&script)
        .output()
        .expect("execute tests/validate_fixtures.py with python3");
    assert!(
        output.status.success(),
        "fixture validation failed\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("media intent fixtures: ok"), "{stdout}");
    assert!(stdout.contains("negative ok:"), "{stdout}");
}
