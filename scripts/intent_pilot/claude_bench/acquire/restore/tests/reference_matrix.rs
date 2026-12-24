use serde_json::Value;
use std::path::PathBuf;
use std::process::Command;

#[test]
fn matches_independent_reference_model_over_crash_matrix() {
    let manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let script = manifest.join("tests").join("matrix.py");
    let report =
        std::env::temp_dir().join(format!("restore-matrix-report-{}.json", std::process::id()));
    let output = Command::new("python3")
        .arg(&script)
        .arg("--bin")
        .arg(env!("CARGO_BIN_EXE_restore-session"))
        .arg("--report")
        .arg(&report)
        .output()
        .expect("run reference matrix");
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success(),
        "matrix failed\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );
    let parsed: Value = serde_json::from_str(&std::fs::read_to_string(&report).expect("report"))
        .expect("report json");
    assert_eq!(parsed["all_passed"], true);
    assert_eq!(parsed["fail_count"], 0);
    assert!(parsed["pass_count"].as_u64().unwrap() >= 119);
    assert_eq!(parsed["categories"]["crash_point_matrix"]["scenarios"], 51);
    assert!(
        parsed["categories"]["adversarial_snapshot"]["scenarios"]
            .as_u64()
            .unwrap()
            >= 50
    );
    assert_eq!(parsed["categories"]["adversarial_snapshot"]["fail"], 0);
    let _ = std::fs::remove_file(report);
}
