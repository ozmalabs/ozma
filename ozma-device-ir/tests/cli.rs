// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
use ozma_device_ir::decode_artifact;
use std::fs;
use std::process::Command;

const SPEC: &str = include_str!("../../examples/device/si7021.device.json");

fn temp_path(label: &str) -> std::path::PathBuf {
    std::env::temp_dir().join(format!(
        "ozma-device-ir-{label}-{}-{}.json",
        std::process::id(),
        std::thread::current().name().unwrap_or("test")
    ))
}

#[test]
fn cli_compiles_valid_spec_to_loadable_deterministic_artifact() {
    let input = temp_path("spec");
    let output_a = temp_path("artifact-a");
    let output_b = temp_path("artifact-b");
    fs::write(&input, SPEC).unwrap();

    let binary = env!("CARGO_BIN_EXE_ozma-device-compile");
    for output in [&output_a, &output_b] {
        let result = Command::new(binary)
            .arg(&input)
            .arg("--output")
            .arg(output)
            .output()
            .unwrap();
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
    }

    let artifact_a = fs::read(&output_a).unwrap();
    let artifact_b = fs::read(&output_b).unwrap();
    assert_eq!(artifact_a, artifact_b);
    assert_eq!(decode_artifact(&artifact_a).unwrap().device_id, "si7021");

    let _ = fs::remove_file(input);
    let _ = fs::remove_file(output_a);
    let _ = fs::remove_file(output_b);
}

#[test]
fn cli_rejects_invalid_spec_without_writing_artifact() {
    let input = temp_path("invalid");
    let output = temp_path("invalid-output");
    let mut spec: serde_json::Value = serde_json::from_str(SPEC).unwrap();
    spec["id"] = serde_json::Value::String(String::new());
    fs::write(&input, serde_json::to_vec(&spec).unwrap()).unwrap();

    let result = Command::new(env!("CARGO_BIN_EXE_ozma-device-compile"))
        .arg(&input)
        .arg("-o")
        .arg(&output)
        .output()
        .unwrap();
    assert!(!result.status.success());
    assert!(!output.exists());
    assert!(String::from_utf8_lossy(&result.stderr).contains("device specification is invalid"));

    let _ = fs::remove_file(input);
}
