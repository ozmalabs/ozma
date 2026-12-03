// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
use std::process::Command;

#[test]
fn cli_emits_partial_report_from_stdin() {
    let output = Command::new(env!("CARGO_BIN_EXE_ozma-device-import-ddsl"))
        .arg("-")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let mut child = output;
    use std::io::Write;
    child
        .stdin
        .as_mut()
        .unwrap()
        .write_all(br#"{"name":"x","registers":[{"name":"R"}]}"#)
        .unwrap();
    let result = child.wait_with_output().unwrap();
    assert!(result.status.success());
    let report: serde_json::Value = serde_json::from_slice(&result.stdout).unwrap();
    assert_eq!(report["completeness"]["executable"], false);
}
