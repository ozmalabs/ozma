// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
use std::process::{Command, Stdio};

#[test]
fn cli_emits_partial_non_executable_report_from_stdin() {
    let source = include_str!("fixtures/devicetree/sensor-board.dts");
    let mut child = Command::new(env!("CARGO_BIN_EXE_ozma-device-import-devicetree"))
        .arg("-")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    std::io::Write::write_all(child.stdin.as_mut().unwrap(), source.as_bytes()).unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["source"]["format"], "DTS");
    assert_eq!(report["completeness"]["executable"], false);
    assert!(report["device"]["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .any(|node| {
            node["compatible"]
                .as_array()
                .unwrap()
                .iter()
                .any(|value| value == "sensirion,sht31")
        }));
}
