#![recursion_limit = "512"]

use std::fs;
use std::path::PathBuf;

use ozma_j12_audit::audit_reports;
use serde_json::{json, Map, Value};

fn row_fields() -> Value {
    json!([
        "turn",
        "request_marker",
        "request_marker_in_body",
        "new_requests",
        "extra_requests_this_turn",
        "request_bytes",
        "response_marker",
        "response_bytes",
        "server_response_count",
        "visible_marker",
        "visible_ok",
        "pss_kib",
        "pss_anon_kib",
        "pss_file_kib",
        "rss_kib",
        "processes"
    ])
}

fn make_report(
    arm: &str,
    n: usize,
    compaction_from_turn: Option<usize>,
    anon_values: &[u64],
    elapsed_s: f64,
) -> Value {
    assert!(n > 0);
    assert_eq!(anon_values.len(), n);
    let node_options = if arm == "loader_default" {
        json!([])
    } else {
        json!(["--optimize-for-size"])
    };
    let mut rows = Vec::new();
    let mut cumulative = 0u64;
    let mut extra_turns = Vec::new();
    let mut extra_total = 0u64;
    let mut drop_events = Vec::new();
    let mut request_bytes_series = Vec::new();

    for (turn, &anon) in anon_values.iter().enumerate() {
        let request_bytes = match compaction_from_turn {
            Some(from_turn) if turn > from_turn => (100u64) * (turn - from_turn) as u64,
            _ => 100u64 * (turn as u64 + 1),
        };
        request_bytes_series.push(request_bytes);
        let extra = if compaction_from_turn == Some(turn) {
            1u64
        } else {
            0u64
        };
        let new_requests = 1 + extra;
        cumulative += new_requests;
        let request_marker = format!("CTXMARK_{turn:04}");
        let response_marker = format!("ENDREPLY{turn:04}");
        if extra > 0 {
            extra_total += extra;
            extra_turns.push(json!({
                "turn": turn,
                "extra_count": extra,
                "requests": [{
                    "last_turn": turn,
                    "request_marker": request_marker,
                    "request_bytes": request_bytes + 7,
                    "response_bytes": 2000,
                    "response_marker": response_marker,
                }],
            }));
        }
        let file = 100u64;
        let pss = anon + file;
        let rss = pss + 50;
        rows.push(json!([
            turn,
            request_marker,
            true,
            new_requests,
            extra,
            request_bytes,
            response_marker,
            2000,
            cumulative,
            response_marker,
            true,
            pss,
            anon,
            file,
            rss,
            2
        ]));
    }
    if let Some(from_turn) = compaction_from_turn {
        let turn = from_turn + 1;
        if turn < n {
            let from_bytes = request_bytes_series[from_turn];
            let to_bytes = request_bytes_series[turn];
            drop_events.push(json!({
                "turn": turn,
                "from_turn": from_turn,
                "from_bytes": from_bytes,
                "to_bytes": to_bytes,
                "drop_bytes": from_bytes - to_bytes,
            }));
        }
    }

    let peak_pss = rows
        .iter()
        .map(|row| row[11].as_u64().unwrap())
        .max()
        .unwrap();
    let peak_rss = rows
        .iter()
        .map(|row| row[14].as_u64().unwrap())
        .max()
        .unwrap();
    let last_pss = rows.last().unwrap()[11].as_u64().unwrap();
    let last_request_bytes = rows.last().unwrap()[5].as_u64().unwrap();
    let last_response_bytes = rows.last().unwrap()[7].as_u64().unwrap();
    let compaction_observed = compaction_from_turn.is_some();
    let events = if compaction_observed { 2 } else { 0 };
    let start_count = if compaction_observed { 1 } else { 0 };
    let complete_count = if compaction_observed { 1 } else { 0 };
    let event_counts = if compaction_observed {
        json!({
            "session.compaction_complete": complete_count,
            "session.compaction_start": start_count,
        })
    } else {
        json!({})
    };
    let event_types = if compaction_observed {
        json!(["session.compaction_complete", "session.compaction_start"])
    } else {
        json!([])
    };
    let max_drop = drop_events
        .iter()
        .map(|event| event["drop_bytes"].as_u64().unwrap())
        .max()
        .unwrap_or(0);
    let checkpoint = json!({
        "turn": n - 1,
        "turns_completed": n,
        "request_total": cumulative,
        "response_total": cumulative,
        "elapsed_s": elapsed_s - 0.1,
        "pss_kib": last_pss,
        "rss_kib": rows.last().unwrap()[14],
        "processes": 2,
        "last_request_bytes": last_request_bytes,
    });
    json!({
        "arm": arm,
        "host": "embedded ozma-js Node24",
        "engine_runtime_version": "v24.22.1",
        "entry": "original npm-loader.js (falls back to official index.js)",
        "copilot_version": "1.0.63",
        "node_options": node_options,
        "model": "claude-sonnet-4.6",
        "provider": "documented BYOK anthropic loopback",
        "max_prompt_tokens_env": 1_000_000,
        "max_output_tokens_env": 32_000,
        "turns_requested": n,
        "lines_per_response": 1000,
        "settle_s": 0.02,
        "arm_limit_seconds": 720,
        "completed": true,
        "timed_out": false,
        "failure": null,
        "turns_completed": n,
        "visible_markers_checked": n,
        "observed_output_markers": n,
        "all_visible_markers_seen": true,
        "missing_markers": [],
        "missing_marker_count": 0,
        "missing_markers_after_compaction": [],
        "counts_distinct": {
            "expected_turn_completion_request_count": n,
            "turn_completion_request_count": n,
            "provider_request_count": cumulative,
            "expected_server_response_count": n,
            "server_response_count": cumulative,
            "extra_provider_request_count": extra_total,
            "provider_requests_without_completed_output": 0,
            "expected_completion_response_count": n,
            "matched_completion_response_count": n,
            "expected_output_marker_count": n,
            "observed_output_marker_count": n,
            "request_count_ok": true,
            "response_count_ok": true,
            "output_marker_count_ok": true,
        },
        "request_markers_in_provider_bodies": true,
        "response_markers_in_server_responses": true,
        "visible_marker_checks_ok": true,
        "provider_request_paths": ["/v1/messages"],
        "provider_request_fields": {
            "stream_requested": true,
            "auth_headers": [],
        },
        "request_response_evidence": {
            "provider_requests": cumulative,
            "server_responses_generated": cumulative,
            "turn_completion_requests": n,
            "matched_completion_responses": n,
            "extra_provider_requests": extra_total,
            "visible_output_markers": n,
            "requests_have_current_prompt_marker": true,
            "responses_have_current_end_marker": true,
            "last_request_bytes": last_request_bytes,
            "last_response_bytes": last_response_bytes,
        },
        "extra_provider_request_turns": extra_turns,
        "pending_incomplete_request": null,
        "partial_preserved": false,
        "completion_checks": {"ok": true, "errors": []},
        "elapsed_s": elapsed_s,
        "peak_pss_kib": peak_pss,
        "last_turn_pss_kib": last_pss,
        "peak_rss_kib": peak_rss,
        "baseline_memory": {
            "processes": 2,
            "pss_kib": 600,
            "pss_anon_kib": 500,
            "pss_file_kib": 100,
            "rss_kib": 650,
        },
        "close": {
            "method": "/exit",
            "clean": true,
            "eof_seen": true,
            "exit_status": 0,
            "signal": null,
        },
        "compaction": {
            "max_prompt_tokens_env": 1_000_000,
            "detected_events": compaction_observed,
            "detected_by_request_bytes_drop": compaction_observed,
            "observed": compaction_observed,
            "events": events,
            "event_types": event_types,
            "event_counts": event_counts,
            "log_non_threshold_lines": if compaction_observed { 2 } else { 0 },
            "log_warning_lines": if compaction_observed { 1 } else { 0 },
            "log_lines_total": if compaction_observed { 2 } else { 0 },
            "session_event_lines_scanned": if compaction_observed { 5 } else { 0 },
            "first_request_bytes": request_bytes_series[0],
            "last_request_bytes": last_request_bytes,
            "max_request_bytes_drop": max_drop,
            "request_bytes_drop_events": drop_events,
            "request_bytes_monotonic_non_decreasing": !compaction_observed,
        },
        "workspace": {
            "empty_at_start": true,
            "session_only_folder_confirmation": true,
            "workdir_unchanged": true,
            "trusted_folder_persisted": false,
            "home_files_created": 9,
            "disposable_cleaned": true,
        },
        "credentials": {
            "github_token_env": false,
            "provider_api_key_env": false,
            "provider_bearer_token_env": false,
        },
        "tool_grants": [],
        "network": {
            "method": "unshare --user --net network namespace; only loopback up",
            "interfaces": ["lo"],
            "default_route_present": false,
            "loopback_connect": "allowed",
            "external_connect": "denied",
            "external_probe_errno": "ENETUNREACH",
            "proxies": "loopback-closed 127.0.0.1:1 with loopback NO_PROXY",
            "credentials_in_child_env": false,
            "ambient_env_forwarded": false,
        },
        "row_fields": row_fields(),
        "rows": rows,
        "checkpoints": [checkpoint],
    })
}

fn passing_pair() -> (Value, Value) {
    let n = 6;
    let default_anon = vec![1000, 1100, 1200, 700, 750, 800];
    let optimize_anon = vec![600, 660, 720, 420, 450, 480];
    (
        make_report("loader_default", n, Some(2), &default_anon, 10.0),
        make_report("loader_optimize", n, Some(2), &optimize_anon, 10.9),
    )
}

fn audit_values(default: &Value, optimize: &Value) -> Value {
    audit_reports(
        &serde_json::to_string(default).unwrap(),
        &serde_json::to_string(optimize).unwrap(),
    )
}

fn assert_rejected(label: &str, default: &Value, optimize: &Value) {
    let report = audit_values(default, optimize);
    assert_eq!(
        report["valid"], false,
        "{label}: expected invalid: {report}"
    );
    assert_eq!(report["decision"]["passed"], false, "{label}");
    assert_eq!(report["decision"]["status"], "rejected", "{label}");
    assert!(
        !report["validation_errors"].as_array().unwrap().is_empty(),
        "{label}: expected validation errors"
    );
}

fn assert_rejected_mutation(label: &str, mutate: impl FnOnce(&mut Value, &mut Value)) {
    let (mut default, mut optimize) = passing_pair();
    mutate(&mut default, &mut optimize);
    assert_rejected(label, &default, &optimize);
}

#[test]
fn existing_100_turn_evidence_is_valid_complete_and_fails_elapsed_gate() {
    let results = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../session/newer/results");
    let default_text = fs::read_to_string(results.join("engine24_loader_default.json"))
        .expect("existing default evidence present");
    let optimize_text = fs::read_to_string(results.join("engine24_loader_optimize.json"))
        .expect("existing optimize evidence present");
    let report = audit_reports(&default_text, &optimize_text);

    assert_eq!(report["valid"], true, "{report}");
    assert_eq!(report["data_complete"], true, "{report}");
    assert_eq!(report["validation_errors"], json!([]));
    assert_eq!(report["missing_data"], json!([]));
    assert_eq!(report["decision"]["status"], "fail");
    assert_eq!(report["decision"]["passed"], false);
    assert_eq!(report["decision"]["exploratory"], true);
    assert_eq!(report["decision"]["confirmed"], false);
    assert_eq!(report["decision"]["workload_turns"], 100);
    assert_eq!(report["decision"]["spec_100_turn_workload"], true);
    assert_eq!(
        report["decision"]["performance_gates"]["peak_pss_reduction_pct"],
        json!(51.7478)
    );
    assert_eq!(
        report["decision"]["performance_gates"]["elapsed_overhead_pct"],
        json!(96.1994)
    );
    assert_eq!(
        report["decision"]["performance_gates"]["peak_pss_reduction_met"],
        true
    );
    assert_eq!(
        report["decision"]["performance_gates"]["elapsed_overhead_met"],
        false
    );
    let metrics = &report["metrics"];
    assert_eq!(
        metrics["peaks_kib"]["default"]["recomputed_from_rows"]["pss_kib"],
        980_309
    );
    assert_eq!(
        metrics["peaks_kib"]["optimize"]["recomputed_from_rows"]["pss_kib"],
        473_021
    );
    assert_eq!(
        metrics["peaks_kib"]["default"]["recomputed_from_rows"]["pss_anon_kib"],
        891_680
    );
    assert_eq!(
        metrics["peaks_kib"]["optimize"]["recomputed_from_rows"]["pss_anon_kib"],
        387_476
    );
    assert_eq!(
        metrics["paired_same_turn_ratios"]["rows"]
            .as_array()
            .unwrap()
            .len(),
        100
    );
    assert_eq!(
        metrics["paired_same_turn_ratios"]["summary"]["request_bytes"]["median"],
        1.0
    );
    assert_eq!(
        metrics["compaction_retention"]["default"]["compaction_count"],
        1
    );
    assert_eq!(
        metrics["compaction_retention"]["optimize"]["compaction_count"],
        1
    );
    assert_eq!(
        metrics["compaction_retention"]["paired_after_compaction"]["default_post_min_pss_anon_kib"],
        701_752
    );
    assert_eq!(
        metrics["compaction_retention"]["paired_after_compaction"]
            ["optimize_post_min_pss_anon_kib"],
        338_620
    );
    let text = serde_json::to_string(&report).unwrap();
    for pattern in ["/tmp/", "/home/", "/applications/", "Bearer ", "HOME="] {
        assert!(
            !text.contains(pattern),
            "sanitized output contained pattern"
        );
    }
}

#[test]
fn valid_synthetic_pair_can_pass_as_single_pair_exploratory() {
    let (default, optimize) = passing_pair();
    let report = audit_values(&default, &optimize);
    assert_eq!(report["valid"], true, "{report}");
    assert_eq!(report["data_complete"], true, "{report}");
    assert_eq!(report["decision"]["status"], "pass", "{report}");
    assert_eq!(report["decision"]["passed"], true);
    assert_eq!(report["decision"]["exploratory"], true);
    assert_eq!(report["decision"]["confirmed"], false);
    assert_eq!(report["decision"]["workload_turns"], 6);
    assert_eq!(report["decision"]["spec_100_turn_workload"], false);
    assert_eq!(
        report["decision"]["performance_gates"]["peak_pss_reduction_met"],
        true
    );
    assert_eq!(
        report["decision"]["performance_gates"]["elapsed_overhead_met"],
        true
    );
    assert_eq!(
        report["metrics"]["paired_same_turn_ratios"]["lengths_matched"],
        true
    );
    assert_eq!(
        report["metrics"]["paired_same_turn_ratios"]["rows"]
            .as_array()
            .unwrap()
            .len(),
        6
    );
    assert_eq!(
        report["metrics"]["compaction_retention"]["default"]["compaction_count"],
        1
    );
    assert!(
        report["metrics"]["compaction_retention"]["default"]["compactions"][0]["retention_pct"]
            ["pss_anon_min_over_pre_peak"]
            .as_f64()
            .is_some()
    );
}

#[test]
fn short_run_without_compaction_is_incomplete_not_pass() {
    let n = 3;
    let default = make_report("loader_default", n, None, &[1000, 1100, 1200], 10.0);
    let optimize = make_report("loader_optimize", n, None, &[600, 660, 720], 10.9);
    let report = audit_values(&default, &optimize);
    assert_eq!(report["valid"], true, "{report}");
    assert_eq!(report["data_complete"], false, "{report}");
    assert_eq!(report["decision"]["status"], "incomplete", "{report}");
    assert_eq!(report["decision"]["passed"], false);
    assert_eq!(
        report["metrics"]["compaction_retention"]["default"],
        Value::Null
    );
    let missing = report["missing_data"].as_array().unwrap();
    assert!(missing
        .iter()
        .any(|item| item.as_str().unwrap().contains("compaction_not_observed")));
}

#[test]
fn tampered_markers_lengths_and_sequence_are_rejected() {
    assert_rejected_mutation("request marker tamper", |d, _| {
        d["rows"][1][1] = json!("CTXMARK_9999");
    });
    assert_rejected_mutation("response marker tamper", |d, _| {
        d["rows"][2][6] = json!("ENDREPLY9999");
    });
    assert_rejected_mutation("visible marker tamper", |_, o| {
        o["rows"][1][9] = json!("ENDREPLY1111");
    });
    assert_rejected_mutation("row length tamper", |d, _| {
        d["rows"][1].as_array_mut().unwrap().pop();
    });
    assert_rejected_mutation("row count mismatch", |d, _| {
        d["rows"].as_array_mut().unwrap().pop();
    });
    assert_rejected_mutation("turns count mismatch", |d, _| {
        d["turns_completed"] = json!(5);
    });
    assert_rejected_mutation("sequence gap", |d, _| {
        d["rows"][2][0] = json!(5);
    });
    assert_rejected_mutation("row_fields mismatch", |d, _| {
        d["row_fields"][0] = json!("not_turn");
    });
}

#[test]
fn tampered_exit_timeouts_and_incomplete_status_are_rejected() {
    assert_rejected_mutation("unclean close", |d, _| {
        d["close"]["clean"] = json!(false);
    });
    assert_rejected_mutation("eof not seen", |d, _| {
        d["close"]["eof_seen"] = json!(false);
    });
    assert_rejected_mutation("nonzero exit", |d, _| {
        d["close"]["exit_status"] = json!(1);
    });
    assert_rejected_mutation("signal present", |d, _| {
        d["close"]["signal"] = json!("SIGTERM");
    });
    assert_rejected_mutation("non-exit method", |d, _| {
        d["close"]["method"] = json!("ctrl_c_twice");
    });
    assert_rejected_mutation("timed out", |d, _| {
        d["timed_out"] = json!(true);
    });
    assert_rejected_mutation("not completed", |d, _| {
        d["completed"] = json!(false);
    });
    assert_rejected_mutation("failure recorded", |d, _| {
        d["failure"] = json!("marker_timeout");
    });
    assert_rejected_mutation("partial preserved", |d, _| {
        d["partial_preserved"] = json!(true);
    });
    assert_rejected_mutation("pending request", |d, _| {
        d["pending_incomplete_request"] = json!({"turn": 3});
    });
    assert_rejected_mutation("missing markers", |d, _| {
        d["missing_markers"] = json!(["ENDREPLY0003"]);
        d["missing_marker_count"] = json!(1);
    });
    assert_rejected_mutation("completion checks error", |d, _| {
        d["completion_checks"]["ok"] = json!(false);
        d["completion_checks"]["errors"] = json!(["boom"]);
    });
}

#[test]
fn tampered_contamination_namespace_and_tool_grants_are_rejected() {
    assert_rejected_mutation("github token env", |d, _| {
        d["credentials"]["github_token_env"] = json!(true);
    });
    assert_rejected_mutation("provider api key env", |d, _| {
        d["credentials"]["provider_api_key_env"] = json!(true);
    });
    assert_rejected_mutation("provider bearer env", |_, o| {
        o["credentials"]["provider_bearer_token_env"] = json!(true);
    });
    assert_rejected_mutation("ambient env forwarded", |d, _| {
        d["network"]["ambient_env_forwarded"] = json!(true);
    });
    assert_rejected_mutation("credentials in child env", |d, _| {
        d["network"]["credentials_in_child_env"] = json!(true);
    });
    assert_rejected_mutation("default route present", |d, _| {
        d["network"]["default_route_present"] = json!(true);
    });
    assert_rejected_mutation("external connect allowed", |d, _| {
        d["network"]["external_connect"] = json!("allowed");
    });
    assert_rejected_mutation("extra interface", |d, _| {
        d["network"]["interfaces"] = json!(["lo", "eth0"]);
    });
    assert_rejected_mutation("loopback denied", |d, _| {
        d["network"]["loopback_connect"] = json!("denied");
    });
    assert_rejected_mutation("namespace method missing", |d, _| {
        d["network"]["method"] = json!("no isolation");
    });
    assert_rejected_mutation("tool grant present", |d, _| {
        d["tool_grants"] = json!(["shell"]);
    });
    assert_rejected_mutation("trusted folder persisted", |d, _| {
        d["workspace"]["trusted_folder_persisted"] = json!(true);
    });
    assert_rejected_mutation("workspace not cleaned", |d, _| {
        d["workspace"]["disposable_cleaned"] = json!(false);
    });
    assert_rejected_mutation("workspace modified", |d, _| {
        d["workspace"]["workdir_unchanged"] = json!(false);
    });
    assert_rejected_mutation("session folder confirmation missing", |d, _| {
        d["workspace"]["session_only_folder_confirmation"] = json!(false);
    });
    assert_rejected_mutation("auth headers present", |d, _| {
        d["provider_request_fields"]["auth_headers"] = json!(["Authorization"]);
    });
    assert_rejected_mutation("sensitive path injected", |d, _| {
        d["provider"] = json!("loopback BYOK /tmp/leak");
    });
}

#[test]
fn tampered_request_and_compaction_accounting_is_rejected() {
    assert_rejected_mutation("provider count tamper", |d, _| {
        d["counts_distinct"]["provider_request_count"] = json!(999);
    });
    assert_rejected_mutation("extra count tamper", |d, _| {
        d["counts_distinct"]["extra_provider_request_count"] = json!(0);
    });
    assert_rejected_mutation("request ok flag tamper", |d, _| {
        d["counts_distinct"]["request_count_ok"] = json!(false);
    });
    assert_rejected_mutation("server response count tamper", |d, _| {
        d["counts_distinct"]["server_response_count"] = json!(6);
    });
    assert_rejected_mutation("matched completion tamper", |d, _| {
        d["counts_distinct"]["matched_completion_response_count"] = json!(5);
    });
    assert_rejected_mutation("evidence count tamper", |d, _| {
        d["request_response_evidence"]["provider_requests"] = json!(99);
    });
    assert_rejected_mutation("evidence marker flag tamper", |d, _| {
        d["request_response_evidence"]["requests_have_current_prompt_marker"] = json!(false);
    });
    assert_rejected_mutation("extra turns removed", |d, _| {
        d["extra_provider_request_turns"] = json!([]);
    });
    assert_rejected_mutation("extra turns request length tamper", |d, _| {
        d["extra_provider_request_turns"][0]["requests"] = json!([]);
    });
    assert_rejected_mutation("compaction event count removed", |d, _| {
        d["compaction"]["event_counts"]
            .as_object_mut()
            .unwrap()
            .remove("session.compaction_complete");
    });
    assert_rejected_mutation("compaction events sum tamper", |d, _| {
        d["compaction"]["events"] = json!(1);
    });
    assert_rejected_mutation("compaction drop events removed", |d, _| {
        d["compaction"]["request_bytes_drop_events"] = json!([]);
    });
    assert_rejected_mutation("compaction observed tamper", |d, _| {
        d["compaction"]["observed"] = json!(false);
    });
    assert_rejected_mutation("compaction max drop tamper", |d, _| {
        d["compaction"]["max_request_bytes_drop"] = json!(1);
    });
    assert_rejected_mutation("compaction first bytes tamper", |d, _| {
        d["compaction"]["first_request_bytes"] = json!(1);
    });
    assert_rejected_mutation("server response sequence tamper", |d, _| {
        d["rows"][3][8] = json!(99);
    });
    assert_rejected_mutation("new requests tamper", |d, _| {
        d["rows"][2][3] = json!(3);
    });
    assert_rejected_mutation("cross arm request bytes mismatch", |_, o| {
        o["rows"][3][5] = json!(12345);
    });
}

#[test]
fn tampered_reported_peaks_and_row_memory_are_rejected_or_incomplete() {
    assert_rejected_mutation("reported pss peak tamper", |d, _| {
        d["peak_pss_kib"] = json!(100);
    });
    assert_rejected_mutation("reported rss peak tamper", |_, o| {
        o["peak_rss_kib"] = json!(100);
    });
    assert_rejected_mutation("reported last pss tamper", |d, _| {
        d["last_turn_pss_kib"] = json!(1);
    });
    assert_rejected_mutation("row pss components tamper", |d, _| {
        d["rows"][1][11] = json!(777777);
        d["peak_pss_kib"] = json!(777777);
    });
    assert_rejected_mutation("row rss below pss", |d, _| {
        d["rows"][1][14] = json!(1);
        d["peak_rss_kib"] = json!(1);
    });

    let (mut default, optimize) = passing_pair();
    default.as_object_mut().unwrap().remove("peak_pss_kib");
    let report = audit_values(&default, &optimize);
    assert_eq!(report["valid"], true, "{report}");
    assert_eq!(report["data_complete"], false, "{report}");
    assert_eq!(report["decision"]["status"], "incomplete");
    assert_eq!(report["decision"]["passed"], false);
    assert!(report["missing_data"]
        .as_array()
        .unwrap()
        .iter()
        .any(|item| item
            .as_str()
            .unwrap()
            .contains("reported_peak_pss_kib_missing")));
}

#[test]
fn malformed_and_missing_required_data_are_rejected_without_panicking() {
    let report = audit_reports("{", "{}");
    assert_eq!(report["valid"], false);
    assert_eq!(report["decision"]["status"], "rejected");
    assert_eq!(report["decision"]["passed"], false);

    let report = audit_reports("[]", "null");
    assert_eq!(report["valid"], false);
    assert_eq!(report["decision"]["passed"], false);

    let (mut default, optimize) = passing_pair();
    default.as_object_mut().unwrap().remove("rows");
    let report = audit_values(&default, &optimize);
    assert_eq!(report["valid"], false);
    assert_eq!(report["decision"]["status"], "rejected");

    let (default, mut optimize) = passing_pair();
    optimize.as_object_mut().unwrap().remove("close");
    let report = audit_values(&default, &optimize);
    assert_eq!(report["valid"], false);
    assert_eq!(report["decision"]["status"], "rejected");

    let (default, optimize) = passing_pair();
    let swapped = audit_values(&optimize, &default);
    assert_eq!(swapped["valid"], false);
    assert_eq!(swapped["decision"]["status"], "rejected");
}

#[test]
fn missing_checkpoint_and_baseline_are_flagged_as_missing_not_false_pass() {
    let (mut default, optimize) = passing_pair();
    default.as_object_mut().unwrap().remove("checkpoints");
    let report = audit_values(&default, &optimize);
    assert_eq!(report["valid"], true);
    assert_eq!(report["data_complete"], false);
    assert_eq!(report["decision"]["passed"], false);
    assert_eq!(report["decision"]["status"], "incomplete");

    let (mut default, optimize) = passing_pair();
    default.as_object_mut().unwrap().remove("baseline_memory");
    let report = audit_values(&default, &optimize);
    assert_eq!(report["valid"], true);
    assert_eq!(report["data_complete"], false);
    assert_eq!(report["decision"]["passed"], false);
    assert_eq!(report["decision"]["status"], "incomplete");
}

#[test]
fn thresholds_are_frozen_in_output() {
    let (default, optimize) = passing_pair();
    let report = audit_values(&default, &optimize);
    let thresholds = &report["decision"]["thresholds"];
    assert_eq!(thresholds["min_peak_pss_reduction_pct"], 25.0);
    assert_eq!(thresholds["max_added_elapsed_time_pct"], 15.0);
    assert_eq!(thresholds["require_identical_visible_markers"], true);
    assert_eq!(
        thresholds["require_identical_request_compaction_accounting"],
        true
    );
    assert_eq!(thresholds["require_clean_exit"], true);
    assert_eq!(thresholds["one_pair_is_exploratory"], true);
    assert!(thresholds["source"]
        .as_str()
        .unwrap()
        .contains("ozma-js-residency-j12.md"));
}

#[test]
fn slowing_optimize_past_threshold_fails_without_false_pass() {
    let n = 6;
    let default = make_report(
        "loader_default",
        n,
        Some(2),
        &[1000, 1100, 1200, 700, 750, 800],
        10.0,
    );
    let optimize = make_report(
        "loader_optimize",
        n,
        Some(2),
        &[600, 660, 720, 420, 450, 480],
        11.6,
    );
    let report = audit_values(&default, &optimize);
    assert_eq!(report["valid"], true, "{report}");
    assert_eq!(report["data_complete"], true, "{report}");
    assert_eq!(report["decision"]["status"], "fail");
    assert_eq!(report["decision"]["passed"], false);
    assert_eq!(
        report["decision"]["performance_gates"]["elapsed_overhead_met"],
        false
    );
}

#[test]
fn insufficient_pss_reduction_fails_without_false_pass() {
    let n = 6;
    let default = make_report(
        "loader_default",
        n,
        Some(2),
        &[1000, 1100, 1200, 700, 750, 800],
        10.0,
    );
    let optimize = make_report(
        "loader_optimize",
        n,
        Some(2),
        &[900, 1000, 1100, 650, 700, 730],
        10.5,
    );
    let report = audit_values(&default, &optimize);
    assert_eq!(report["valid"], true, "{report}");
    assert_eq!(report["data_complete"], true, "{report}");
    assert_eq!(report["decision"]["status"], "fail");
    assert_eq!(report["decision"]["passed"], false);
    assert_eq!(
        report["decision"]["performance_gates"]["peak_pss_reduction_met"],
        false
    );
}

#[test]
fn many_turns_are_supported_and_reported() {
    let n = 23;
    let default_anon: Vec<u64> = (0..n).map(|i| 1000 + (i as u64 % 5) * 30).collect();
    let optimize_anon: Vec<u64> = default_anon.iter().map(|value| value * 6 / 10).collect();
    let default = make_report("loader_default", n, Some(10), &default_anon, 30.0);
    let optimize = make_report("loader_optimize", n, Some(10), &optimize_anon, 33.0);
    let report = audit_values(&default, &optimize);
    assert_eq!(report["valid"], true, "{report}");
    assert_eq!(report["data_complete"], true, "{report}");
    assert_eq!(report["decision"]["workload_turns"], 23);
    assert_eq!(report["decision"]["passed"], true, "{report}");
    assert_eq!(
        report["metrics"]["paired_same_turn_ratios"]["rows"]
            .as_array()
            .unwrap()
            .len(),
        23
    );
}

#[test]
fn map_helpers_compile_against_object_mutation() {
    // Guard against accidental non-object test fixtures losing type safety.
    let (default, optimize) = passing_pair();
    let _: &Map<String, Value> = default.as_object().unwrap();
    let _: &Map<String, Value> = optimize.as_object().unwrap();
}
