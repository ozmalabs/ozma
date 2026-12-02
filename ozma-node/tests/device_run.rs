// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException

use ozma_device_ir::{compile, DeviceSpec};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT: AtomicU64 = AtomicU64::new(0);

fn artifact_path(name: &str, i2c: bool) -> PathBuf {
    let suffix = NEXT.fetch_add(1, Ordering::Relaxed);
    let path = std::env::temp_dir().join(format!(
        "ozma-device-run-{name}-{}-{suffix}.json",
        std::process::id()
    ));
    let bus = if i2c {
        r#"[{"id":"sensor","kind":"i2c","address":64,"ten_bit":false}]"#
    } else {
        "[]"
    };
    let spec = format!(
        r#"{{
          "ir_version":1,
          "id":"runner-test",
          "name":"runner test",
          "provenance":{{"source":"test"}},
          "buses":{bus},
          "program":{{
            "init":[],
            "sample":[],
            "controls":{{
              "set":[{{"op":"emit","output":"state","value":{{"fn":"bool","value":true}}}}],
              "set_level":{{"parameters":{{"level":{{"type":"integer","required":true,"min":0,"max":100}}}},"steps":[{{"op":"emit","output":"level","value":{{"fn":"var","name":"level"}}}}]}}
            }}
          }},
          "outputs":[
            {{"id":"state","kind":"digital_output","unit":"state","provenance":{{"source":"test","references":[{{"locator":"test output","confidence":"inferred"}}]}}}},
            {{"id":"level","kind":"sensor","unit":"count","provenance":{{"source":"test","references":[{{"locator":"test level","confidence":"inferred"}}]}}}}
          ]
        }}"#
    );
    let spec: DeviceSpec = serde_json::from_str(&spec).expect("valid test spec");
    std::fs::write(&path, compile(&spec).expect("valid test artifact")).expect("write artifact");
    path
}

fn run(args: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_ozma-device-run"))
        .args(args)
        .output()
        .expect("run ozma-device-run")
}

fn cleanup(path: &Path) {
    let _ = std::fs::remove_file(path);
}

#[test]
fn runs_bus_free_control_only_artifact_and_prints_typed_output() {
    let path = artifact_path("control", false);
    let path_string = path.to_string_lossy().into_owned();
    let output = run(&["--artifact", &path_string, "--phase", "set"]);
    cleanup(&path);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let json: serde_json::Value = serde_json::from_slice(&output.stdout).expect("JSON output");
    assert_eq!(json["device_id"], "runner-test");
    assert_eq!(json["phase"], "control:set");
    assert_eq!(json["outputs"]["state"]["type"], "boolean");
    assert_eq!(json["outputs"]["state"]["value"], true);
}

#[test]
fn runs_parameterized_control_from_json_arguments() {
    let path = artifact_path("parameter", false);
    let path_string = path.to_string_lossy().into_owned();
    let output = run(&[
        "--artifact",
        &path_string,
        "--phase",
        "set_level",
        "--control-params",
        r#"{"level":37}"#,
    ]);
    cleanup(&path);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let json: serde_json::Value = serde_json::from_slice(&output.stdout).expect("JSON output");
    assert_eq!(json["outputs"]["level"]["type"], "integer");
    assert_eq!(json["outputs"]["level"]["value"], 37);
}

#[test]
fn reports_missing_artifact() {
    let path = std::env::temp_dir().join(format!("ozma-device-run-missing-{}", std::process::id()));
    let path_string = path.to_string_lossy().into_owned();
    let output = run(&["--artifact", &path_string]);
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("open device IR artifact"));
}

#[test]
fn reports_missing_logical_i2c_map_before_execution() {
    let path = artifact_path("i2c-map", true);
    let path_string = path.to_string_lossy().into_owned();
    let output = run(&["--artifact", &path_string]);
    cleanup(&path);
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("missing I²C map"));
}

#[test]
fn reports_missing_control_phase() {
    let path = artifact_path("phase", false);
    let path_string = path.to_string_lossy().into_owned();
    let output = run(&["--artifact", &path_string, "--phase", "does-not-exist"]);
    cleanup(&path);
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("is not declared"));
}
