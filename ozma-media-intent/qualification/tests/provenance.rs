// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Verifies pinned SDK copy, media declarations and I5 vector digests.

use std::path::PathBuf;
use std::process::Command;

#[test]
fn pinned_sdk_media_and_i5_inputs_match_provenance() {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let script = manifest_dir.join("tests/verify_provenance.py");
    let output = Command::new("python3")
        .arg(&script)
        .output()
        .expect("execute verify_provenance.py with python3");
    assert!(
        output.status.success(),
        "provenance check failed\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("provenance ok"), "{stdout}");
}
