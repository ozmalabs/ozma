// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
use std::io::Write;
use std::process::{Command, Stdio};

#[test]
fn cli_emits_partial_non_executable_report_from_stdin() {
    let mut child = Command::new(env!("CARGO_BIN_EXE_ozma-device-import-dbc"))
        .arg("-")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(b"BO_ 1 Frame: 1 ECU\n SG_ Value : 0|8@1+ (1,0) [0|255] \"\" ECU;\n")
        .unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["source"]["format"], "DBC");
    assert_eq!(report["completeness"]["executable"], false);
    assert!(report["completeness"]["required_for_execution"]
        .as_array()
        .unwrap()
        .iter()
        .any(|item| item.as_str().unwrap().contains("CAN")));
}
