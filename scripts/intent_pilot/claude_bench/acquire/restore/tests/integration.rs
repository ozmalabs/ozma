use restore_session::{
    atomic_write, canonical_value_sha256, decode_snapshot, encode_snapshot, read_plain_state,
    restore_transform, sha256_hex, validate_state, Session, SessionState, SNAPSHOT_FORMAT,
};
use serde_json::{json, Value};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};

static COUNTER: AtomicU64 = AtomicU64::new(0);

fn temp_dir(label: &str) -> PathBuf {
    let id = COUNTER.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "restore-session-test-{}-{}-{}",
        label,
        std::process::id(),
        id
    ));
    fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

fn run_cli(args: &[&str], stdin: Option<&str>) -> (i32, String, String) {
    let mut child = Command::new(env!("CARGO_BIN_EXE_restore-session"))
        .args(args)
        .stdin(if stdin.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn restore-session");
    if let Some(input) = stdin {
        child
            .stdin
            .as_mut()
            .expect("stdin")
            .write_all(input.as_bytes())
            .expect("write stdin");
    }
    let output = child.wait_with_output().expect("wait child");
    (
        output.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&output.stdout).into_owned(),
        String::from_utf8_lossy(&output.stderr).into_owned(),
    )
}

fn sample_state() -> SessionState {
    let mut session = Session::new();
    let _ = session.handle(
        &json!({"op": "grant_permission", "key": "fs.write", "decision": "allow", "epoch": 0}),
    );
    let _ = session.handle(&json!({"op": "prepare", "request_id": "r1", "idempotency_id": "i1", "tool": "write", "request": {"path": "/x"}}));
    let _ = session.handle(&json!({"op": "authorize", "request_id": "r1", "explicit": true}));
    let _ = session.handle(&json!({"op": "send", "request_id": "r1"}));
    let _ = session.handle(&json!({"op": "prepare", "request_id": "r2", "idempotency_id": "i2", "tool": "write", "request": {"path": "/y"}}));
    let _ = session.handle(&json!({"op": "authorize", "request_id": "r2", "explicit": true}));
    let _ = session.handle(&json!({"op": "send", "request_id": "r2"}));
    let _ = session.handle(&json!({"op": "complete", "request_id": "r2", "result": {"ok": true}}));
    let mut state = session.state;
    state.generation = 7;
    state.transcript.push(restore_session::TranscriptRecord {
        id: "t1".into(),
        role: "user".into(),
        content: "hello".into(),
    });
    state
}

#[test]
fn snapshot_roundtrip_and_rejection_categories() {
    let state = sample_state();
    validate_state(&state).expect("sample state valid");
    let (bytes, sha) = encode_snapshot(&state);
    let decoded = decode_snapshot(&bytes).expect("valid snapshot");
    assert_eq!(decoded.generation, 7);
    assert_eq!(decoded.sha256, sha);
    assert_eq!(decoded.state, state);

    assert_eq!(decode_snapshot(b"").unwrap_err(), "truncated_or_partial");
    assert_eq!(
        decode_snapshot(b"  \n").unwrap_err(),
        "truncated_or_partial"
    );
    assert_eq!(
        decode_snapshot(&bytes[..bytes.len() - 1]).unwrap_err(),
        "truncated_or_partial"
    );
    assert_eq!(decode_snapshot(b"[]").unwrap_err(), "corrupt_envelope");
    assert_eq!(decode_snapshot(b"{not json").unwrap_err(), "corrupt_json");
    let mut trailing = bytes.clone();
    trailing.extend_from_slice(b"garbage");
    assert_eq!(decode_snapshot(&trailing).unwrap_err(), "corrupt_json");

    let mut envelope: Value = serde_json::from_slice(&bytes).expect("envelope json");
    envelope["version"] = json!(2);
    assert_eq!(
        decode_snapshot(&serde_json::to_vec(&envelope).unwrap()).unwrap_err(),
        "unknown_schema"
    );
    envelope["version"] = json!(1);
    envelope["format"] = json!("other");
    assert_eq!(
        decode_snapshot(&serde_json::to_vec(&envelope).unwrap()).unwrap_err(),
        "unknown_schema"
    );
    envelope["format"] = json!(SNAPSHOT_FORMAT);
    envelope["sha256"] = json!("0".repeat(64));
    assert_eq!(
        decode_snapshot(&serde_json::to_vec(&envelope).unwrap()).unwrap_err(),
        "checksum_mismatch"
    );

    // Recompute checksum after corrupting state semantics: must reject as state corruption.
    envelope["state"]["operations"][0]["state"] = json!("weird");
    envelope["sha256"] = json!(canonical_value_sha256(&envelope["state"]));
    assert_eq!(
        decode_snapshot(&serde_json::to_vec(&envelope).unwrap()).unwrap_err(),
        "corrupt_state"
    );

    // Generation mismatch with valid checksum.
    let mut state2 = sample_state();
    state2.generation = 9;
    let (bytes2, _) = encode_snapshot(&state2);
    let mut env2: Value = serde_json::from_slice(&bytes2).unwrap();
    env2["generation"] = json!(10);
    assert_eq!(
        decode_snapshot(&serde_json::to_vec(&env2).unwrap()).unwrap_err(),
        "corrupt_envelope"
    );
}

#[test]
fn restore_model_transitions_are_safe() {
    let state = sample_state();
    let (bytes, _) = encode_snapshot(&state);
    let snapshot = decode_snapshot(&bytes).unwrap();
    let outcome = restore_transform(snapshot, Some(3)).expect("restore accepted");
    assert!(outcome.report["epoch_changed"].as_bool().unwrap());
    assert_eq!(
        outcome.report["sent_requiring_reconciliation"],
        json!(["r1"])
    );
    assert_eq!(outcome.report["replayed"], json!(0));
    let mut session = Session::from_state(outcome.state);
    // Sent operation cannot complete/abort/retry before reconciliation.
    let resp = session.handle(&json!({"op": "complete", "request_id": "r1", "result": {"x": 1}}));
    assert_eq!(resp["error"], "reconciliation_required");
    let resp = session
        .handle(&json!({"op": "retry", "request_id": "r1", "request_sha256": "0".repeat(64)}));
    assert_eq!(resp["error"], "reconciliation_required");
    // Probe absent -> aborted, then retry is permitted and attempts carry over.
    let resp = session
        .handle(&json!({"op": "reconcile", "request_id": "r1", "probe": {"status": "absent"}}));
    assert_eq!(resp["state"], "aborted");
    let resp = session
        .handle(&json!({"op": "retry", "request_id": "r1", "request_sha256": "0".repeat(64)}));
    assert_eq!(resp["state"], "prepared");
    assert_eq!(resp["attempts"], 1);
    // Old epoch permission is stale after epoch change.
    let resp = session.handle(&json!({"op": "check_permission", "key": "fs.write"}));
    assert_eq!(resp["allowed"], false);
    assert_eq!(resp["requires_reapproval"], true);
    // Committed result deduplicates exact retry.
    let sha_r2 = canonical_value_sha256(&json!({"path": "/y"}));
    let resp =
        session.handle(&json!({"op": "retry", "request_id": "r2", "request_sha256": sha_r2}));
    assert_eq!(resp["deduplicated"], true);
    assert_eq!(resp["result"], json!({"ok": true}));
    assert_eq!(resp["attempts"], 1);
    // Epoch regression is rejected atomically.
    let mut regress_state = sample_state();
    regress_state.permission_epoch = 3;
    let (regress_bytes, _) = encode_snapshot(&regress_state);
    let snapshot = decode_snapshot(&regress_bytes).unwrap();
    assert_eq!(
        restore_transform(snapshot, Some(2)).unwrap_err(),
        "epoch_regression"
    );
}

#[test]
fn atomic_write_replaces_and_leaves_no_temp() {
    let dir = temp_dir("atomic");
    let path = dir.join("state.snap");
    atomic_write(&path, b"first").expect("first write");
    atomic_write(&path, b"second").expect("second write");
    assert_eq!(fs::read(&path).unwrap(), b"second");
    let names: Vec<String> = fs::read_dir(&dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(names, vec!["state.snap".to_string()]);
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn cli_restore_out_is_atomic_on_rejection() {
    let dir = temp_dir("cli-restore");
    let snap = dir.join("good.snap");
    let bad = dir.join("bad.snap");
    let out = dir.join("out.json");
    let mut session = Session::new();
    let resp = session.handle(&json!({"op": "checkpoint", "path": snap.to_string_lossy()}));
    assert_eq!(resp["ok"], true);
    let valid_bytes = fs::read(&snap).unwrap();
    fs::write(&bad, &valid_bytes[..valid_bytes.len() / 2]).unwrap();
    fs::write(&out, b"sentinel").unwrap();
    let bad_str = bad.to_string_lossy().into_owned();
    let out_str = out.to_string_lossy().into_owned();
    let (code, stdout, _stderr) = run_cli(
        &[
            "restore",
            "--snapshot",
            &bad_str,
            "--epoch",
            "0",
            "--out",
            &out_str,
        ],
        None,
    );
    assert_eq!(code, 2);
    let report: Value = serde_json::from_str(stdout.trim()).unwrap();
    assert_eq!(report["accepted"], false);
    assert_eq!(report["error"], "truncated_or_partial");
    assert_eq!(fs::read(&out).unwrap(), b"sentinel");

    let good_str = snap.to_string_lossy().into_owned();
    let (code, stdout, _stderr) = run_cli(
        &[
            "restore",
            "--snapshot",
            &good_str,
            "--epoch",
            "1",
            "--out",
            &out_str,
        ],
        None,
    );
    assert_eq!(code, 0, "stdout: {stdout}");
    let report: Value = serde_json::from_str(stdout.trim()).unwrap();
    assert_eq!(report["accepted"], true);
    assert_eq!(report["permission_epoch"], 1);
    let state = read_plain_state(Path::new(&out)).expect("restored plain state is valid");
    assert_eq!(state.permission_epoch, 1);
    assert_eq!(state.generation, 1);
    // checkpoint subcommand consumes the plain state and produces a verifiable snapshot.
    let snap2 = dir.join("next.snap");
    let snap2_str = snap2.to_string_lossy().into_owned();
    let (code, stdout, _stderr) = run_cli(
        &["checkpoint", "--state", &out_str, "--snapshot", &snap2_str],
        None,
    );
    assert_eq!(code, 0, "stdout: {stdout}");
    let decoded = decode_snapshot(&fs::read(&snap2).unwrap()).expect("second snapshot valid");
    assert_eq!(decoded.generation, 2);
    assert_eq!(decoded.state.permission_epoch, 1);
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn cli_serve_audit_log_never_contains_pending_secrets() {
    let dir = temp_dir("serve-log");
    let log = dir.join("audit.log");
    let log_str = log.to_string_lossy().into_owned();
    let secret = "S3CR3T-CLI-LOG-42";
    let config_value = "cfg-value-hidden-77";
    let requests = [
        json!({"op": "set_pending_credential", "name": "token", "value": secret}),
        json!({"op": "set_pending_config", "key": "endpoint", "value": config_value}),
        json!({"op": "transcript_append", "id": "t1", "role": "user", "content": format!("use {secret} at {config_value}")}),
        json!({"op": "transcript_list"}),
        json!({"op": "status"}),
        json!({"op": "checkpoint", "path": dir.join("s.snap").to_string_lossy()}),
    ]
    .iter()
    .map(|req| req.to_string())
    .collect::<Vec<_>>()
    .join("\n");
    let (code, stdout, stderr) = run_cli(&["serve", "--log", &log_str], Some(&(requests + "\n")));
    assert_eq!(code, 0, "stderr: {stderr}");
    let log_text = fs::read_to_string(&log).unwrap();
    for output in [&stdout, &stderr, &log_text] {
        assert!(!output.contains(secret), "secret leaked: {output}");
        assert!(
            !output.contains(config_value),
            "pending config leaked: {output}"
        );
    }
    let lines: Vec<&str> = stdout.lines().collect();
    assert_eq!(lines.len(), 6);
    let append: Value = serde_json::from_str(lines[2]).unwrap();
    assert_eq!(append["redacted"], true);
    assert_eq!(append["content"], "use [REDACTED] at [REDACTED]");
    for line in log_text.lines() {
        let entry: Value = serde_json::from_str(line).unwrap();
        let keys: Vec<&String> = entry.as_object().unwrap().keys().collect();
        assert_eq!(keys.len(), 4);
        for key in keys {
            assert!(matches!(key.as_str(), "seq" | "op" | "ok" | "error"));
        }
    }
    // Stored snapshot transcript is redacted even though pending tables hold values.
    let snap = decode_snapshot(&fs::read(dir.join("s.snap")).unwrap()).unwrap();
    assert_eq!(
        snap.state.transcript[0].content,
        "use [REDACTED] at [REDACTED]"
    );
    assert_eq!(
        snap.state
            .pending_credentials
            .get("token")
            .map(String::as_str),
        Some(secret)
    );
    assert_eq!(sha256_hex(b"abc").len(), 64);
    fs::remove_dir_all(dir).unwrap();
}
