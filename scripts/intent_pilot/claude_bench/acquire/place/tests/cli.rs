use std::io::Write;
use std::process::{Command, Stdio};

use pack_place::{evaluate, evaluate_json, CandidateInput, Request};

fn run(json: &str) -> (bool, String, String) {
    let mut child = Command::new(env!("CARGO_BIN_EXE_pack-place"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn pack-place");
    child
        .stdin
        .take()
        .expect("stdin")
        .write_all(json.as_bytes())
        .expect("write stdin");
    let output = child.wait_with_output().expect("wait");
    (
        output.status.success(),
        String::from_utf8(output.stdout).expect("utf8 stdout"),
        String::from_utf8(output.stderr).expect("utf8 stderr"),
    )
}

fn decision(json: &str) -> serde_json::Value {
    let (ok, stdout, stderr) = run(json);
    assert!(ok, "expected success, stderr: {stderr}");
    serde_json::from_str(&stdout).expect("decision json")
}

fn candidate(name: &str, wall: &[f64], acquire: f64, bridge: f64) -> CandidateInput {
    CandidateInput {
        name: name.to_string(),
        qualified: true,
        wall_ms: wall.to_vec(),
        acquire_ms: acquire,
        bridge_ms: bridge,
    }
}

#[test]
fn selects_qualified_candidate_with_paired_advantage() {
    let output = decision(
        r#"{
          "sessions": 1,
          "candidates": [
            {"name":"original","qualified":true,"wall_ms":[100,102,101],"acquire_ms":0,"bridge_ms":0},
            {"name":"fast","qualified":true,"wall_ms":[90,91,92],"acquire_ms":0,"bridge_ms":0}
          ]
        }"#,
    );
    assert_eq!(output["selected"], "fast");
    assert_eq!(output["baseline"], "original");
    assert_eq!(output["advisory_only"], true);
    assert!(output.get("authorized").is_none());
    assert_eq!(output["candidates"][1]["eligible"], true);
    assert_eq!(output["candidates"][1]["conservative_pair_saving_ms"], 9.0);
}

#[test]
fn retains_original_when_any_pair_loses() {
    let output = decision(
        r#"{
          "sessions": 1,
          "candidates": [
            {"name":"original","qualified":true,"wall_ms":[100,100,100],"acquire_ms":0,"bridge_ms":0},
            {"name":"noisy","qualified":true,"wall_ms":[90,101,90],"acquire_ms":0,"bridge_ms":0}
          ]
        }"#,
    );
    assert_eq!(output["selected"], "original");
    assert_eq!(output["candidates"][1]["eligible"], false);
    assert_eq!(
        output["candidates"][1]["reason"],
        "no conservative paired advantage"
    );
}

#[test]
fn ignores_unqualified_candidate() {
    let output = decision(
        r#"{
          "sessions": 1,
          "candidates": [
            {"name":"original","qualified":true,"wall_ms":[100,100],"acquire_ms":0,"bridge_ms":0},
            {"name":"fast","qualified":false,"wall_ms":[10,10],"acquire_ms":0,"bridge_ms":0}
          ]
        }"#,
    );
    assert_eq!(output["selected"], "original");
    assert_eq!(output["candidates"][1]["eligible"], false);
    assert_eq!(output["candidates"][1]["reason"], "not qualified");
}

#[test]
fn acquisition_is_amortized_over_sessions() {
    let template = |sessions: u64| {
        format!(
            r#"{{
              "sessions": {sessions},
              "candidates": [
                {{"name":"original","qualified":true,"wall_ms":[100,100,100],"acquire_ms":0,"bridge_ms":0}},
                {{"name":"bundled","qualified":true,"wall_ms":[80,80,80],"acquire_ms":60,"bridge_ms":0}}
              ]
            }}"#
        )
    };
    assert_eq!(decision(&template(1))["selected"], "original");
    assert_eq!(decision(&template(2))["selected"], "original");
    let break_even = decision(&template(3));
    assert_eq!(break_even["selected"], "original");
    assert_eq!(break_even["candidates"][1]["amortized_acquire_ms"], 20.0);
    assert_eq!(
        break_even["candidates"][1]["conservative_pair_saving_ms"],
        0.0
    );
    let positive = decision(&template(4));
    assert_eq!(positive["selected"], "bundled");
    assert_eq!(
        positive["candidates"][1]["conservative_pair_saving_ms"],
        5.0
    );
}

#[test]
fn bridge_cost_is_charged_per_session() {
    let output = decision(
        r#"{
          "sessions": 10,
          "candidates": [
            {"name":"original","qualified":true,"wall_ms":[100,100],"acquire_ms":0,"bridge_ms":0},
            {"name":"bridged","qualified":true,"wall_ms":[80,80],"acquire_ms":0,"bridge_ms":25}
          ]
        }"#,
    );
    assert_eq!(output["selected"], "original");
    assert_eq!(output["candidates"][1]["candidate_median_ms"], 105.0);
}

#[test]
fn selects_largest_conservative_worst_pair_saving() {
    let output = decision(
        r#"{
          "sessions": 1,
          "candidates": [
            {"name":"original","qualified":true,"wall_ms":[100,100,100],"acquire_ms":0,"bridge_ms":0},
            {"name":"spiky","qualified":true,"wall_ms":[70,70,89],"acquire_ms":0,"bridge_ms":0},
            {"name":"steady","qualified":true,"wall_ms":[80,80,80],"acquire_ms":0,"bridge_ms":0}
          ]
        }"#,
    );
    assert_eq!(output["selected"], "steady");
    assert_eq!(output["candidates"][1]["conservative_pair_saving_ms"], 11.0);
    assert_eq!(output["candidates"][2]["conservative_pair_saving_ms"], 20.0);
}

#[test]
fn single_pair_cannot_authorize_candidate() {
    let output = decision(
        r#"{
          "sessions": 1,
          "candidates": [
            {"name":"original","qualified":true,"wall_ms":[100],"acquire_ms":0,"bridge_ms":0},
            {"name":"fast","qualified":true,"wall_ms":[10],"acquire_ms":0,"bridge_ms":0}
          ]
        }"#,
    );
    assert_eq!(output["selected"], "original");
    assert_eq!(
        output["candidates"][1]["reason"],
        "insufficient paired samples"
    );
}

#[test]
fn requires_original_candidate() {
    let json = r#"{
      "sessions": 1,
      "candidates": [
        {"name":"fast","qualified":true,"wall_ms":[10,10],"acquire_ms":0,"bridge_ms":0}
      ]
    }"#;
    let (ok, stdout, stderr) = run(json);
    assert!(!ok);
    assert!(stdout.is_empty());
    assert!(stderr.contains("missing required original"));
}

#[test]
fn requires_original_qualified() {
    let json = r#"{
      "sessions": 1,
      "candidates": [
        {"name":"original","qualified":false,"wall_ms":[10,10],"acquire_ms":0,"bridge_ms":0}
      ]
    }"#;
    assert!(evaluate_json(json.as_bytes())
        .unwrap_err()
        .contains("original candidate must be qualified"));
}

#[test]
fn rejects_bad_inputs() {
    let cases = [
        (
            r#"{"sessions":0,"candidates":[{"name":"original","qualified":true,"wall_ms":[1],"acquire_ms":0,"bridge_ms":0}]}"#,
            "sessions must be at least 1",
        ),
        (
            r#"{"sessions":1,"candidates":[]}"#,
            "candidates must not be empty",
        ),
        (
            r#"{"sessions":1,"candidates":[
                {"name":"original","qualified":true,"wall_ms":[1],"acquire_ms":0,"bridge_ms":0},
                {"name":"original","qualified":true,"wall_ms":[1],"acquire_ms":0,"bridge_ms":0}
            ]}"#,
            "duplicate candidate name",
        ),
        (
            r#"{"sessions":1,"candidates":[
                {"name":"original","qualified":true,"wall_ms":[],"acquire_ms":0,"bridge_ms":0}
            ]}"#,
            "wall_ms must not be empty",
        ),
        (
            r#"{"sessions":1,"candidates":[
                {"name":"original","qualified":true,"wall_ms":[1],"acquire_ms":-1,"bridge_ms":0}
            ]}"#,
            "must be nonnegative",
        ),
        (
            r#"{"sessions":1,"candidates":[
                {"name":"original","qualified":true,"wall_ms":[1],"acquire_ms":0,"bridge_ms":-0.1}
            ]}"#,
            "must be nonnegative",
        ),
        (
            r#"{"sessions":1,"candidates":[
                {"name":"original","qualified":true,"wall_ms":[-1],"acquire_ms":0,"bridge_ms":0}
            ]}"#,
            "must be nonnegative",
        ),
        (
            r#"{"sessions":1,"candidates":[
                {"name":"original","qualified":true,"wall_ms":[1],"acquire_ms":0,"bridge_ms":0},
                {"name":"x","qualified":true,"wall_ms":[1,2],"acquire_ms":0,"bridge_ms":0}
            ]}"#,
            "wall_ms has 2 samples, original has 1",
        ),
        (
            r#"{"sessions":1,"candidates":[
                {"name":"original","qualified":true,"wall_ms":[1e400],"acquire_ms":0,"bridge_ms":0}
            ]}"#,
            "invalid JSON",
        ),
        (
            r#"{"sessions":1,"candidates":[
                {"name":"original","qualified":true,"wall_ms":[1e308],"acquire_ms":1e308,"bridge_ms":0}
            ]}"#,
            "effective cost overflow",
        ),
        (
            r#"{"sessions":1,"candidates":[
                {"name":"original","qualified":true,"wall_ms":[NaN],"acquire_ms":0,"bridge_ms":0}
            ]}"#,
            "invalid JSON",
        ),
        (
            r#"{"sessions":1,"unknown":true,"candidates":[
                {"name":"original","qualified":true,"wall_ms":[1],"acquire_ms":0,"bridge_ms":0}
            ]}"#,
            "unknown field",
        ),
    ];
    for (json, expected) in cases {
        let error = evaluate_json(json.as_bytes()).expect_err(json);
        assert!(
            error.contains(expected),
            "{error} did not contain {expected}"
        );
        let (ok, stdout, _) = run(json);
        assert!(!ok, "CLI accepted invalid input: {json}");
        assert!(stdout.is_empty());
    }
}

#[test]
fn rejects_nonfinite_values_in_library_api() {
    for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        let request = Request {
            sessions: 1,
            candidates: vec![candidate("original", &[1.0], bad, 0.0)],
        };
        assert!(evaluate(&request).unwrap_err().contains("must be finite"));

        let request = Request {
            sessions: 1,
            candidates: vec![candidate("original", &[bad], 0.0, 0.0)],
        };
        assert!(evaluate(&request).unwrap_err().contains("must be finite"));

        let request = Request {
            sessions: 1,
            candidates: vec![candidate("original", &[1.0], 0.0, bad)],
        };
        assert!(evaluate(&request).unwrap_err().contains("must be finite"));
    }
}

#[test]
fn tie_retains_original() {
    let output = decision(
        r#"{
          "sessions": 1,
          "candidates": [
            {"name":"original","qualified":true,"wall_ms":[100,100],"acquire_ms":0,"bridge_ms":0},
            {"name":"same","qualified":true,"wall_ms":[100,100],"acquire_ms":0,"bridge_ms":0}
          ]
        }"#,
    );
    assert_eq!(output["selected"], "original");
    assert_eq!(output["candidates"][1]["eligible"], false);
}

#[test]
fn rejects_arguments_and_prints_help() {
    let output = Command::new(env!("CARGO_BIN_EXE_pack-place"))
        .arg("--help")
        .output()
        .expect("run help");
    assert!(output.status.success());
    assert!(String::from_utf8_lossy(&output.stdout).contains("advisory"));
    let output = Command::new(env!("CARGO_BIN_EXE_pack-place"))
        .arg("extra")
        .output()
        .expect("run bad arg");
    assert!(!output.status.success());
}
