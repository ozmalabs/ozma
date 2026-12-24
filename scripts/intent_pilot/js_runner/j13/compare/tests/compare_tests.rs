use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use ozma_j13_compare::{analyze_directory, report_schema_errors, sanitize_text};
use serde_json::{json, Value};

const TURNS: usize = 650;
const REQUESTS: usize = 651;
const ROW_FIELDS: [&str; 22] = [
    "turn",
    "sample_timestamp_utc",
    "turn_elapsed_s",
    "elapsed_s",
    "request_marker",
    "request_marker_in_body",
    "new_requests",
    "aux_requests_this_turn",
    "extra_requests_this_turn",
    "request_bytes",
    "request_timestamp_utc",
    "response_marker",
    "response_bytes",
    "response_timestamp_utc",
    "server_response_count",
    "visible_marker",
    "visible_ok",
    "pss_kib",
    "pss_anon_kib",
    "pss_file_kib",
    "rss_kib",
    "processes",
];

fn turn_for_index(index: usize) -> u64 {
    if index <= 61 {
        index as u64
    } else if index <= 63 {
        62
    } else {
        (index - 1) as u64
    }
}

fn completion_index_for_turn(turn: usize) -> usize {
    if turn <= 61 {
        turn
    } else {
        turn + 1
    }
}

fn base_bytes() -> Vec<u64> {
    let mut bytes = vec![1000u64; REQUESTS];
    for value in bytes.iter_mut().skip(102).take(98) {
        *value = 300;
    }
    for value in bytes.iter_mut().skip(200) {
        *value = 100;
    }
    bytes
}

fn b1_bytes() -> Vec<u64> {
    let mut bytes = vec![1000u64; REQUESTS];
    for value in bytes.iter_mut().skip(100).take(100) {
        *value = 300;
    }
    for value in bytes.iter_mut().skip(200) {
        *value = 100;
    }
    bytes
}

fn bytes_for_kind(kind: &str) -> Vec<u64> {
    if kind == "b1" {
        b1_bytes()
    } else {
        base_bytes()
    }
}

fn base_messages(index: usize) -> Vec<Value> {
    let turn = turn_for_index(index);
    vec![
        json!({"role": "user", "prompt_ids": [turn], "reply_ids": []}),
        json!({"role": "assistant", "prompt_ids": [], "reply_ids": [turn]}),
    ]
}

fn messages_for_kind(kind: &str, index: usize) -> Vec<Value> {
    let base = base_messages(index);
    match kind {
        "b1" => match index {
            10 => base.into_iter().rev().collect(),
            20 => {
                let mut messages = base;
                messages[1]["reply_ids"] = json!([19]);
                messages
            }
            30 => {
                let mut messages = base;
                messages[0]["role"] = json!("other");
                messages
            }
            40 => {
                let turn = turn_for_index(index);
                vec![
                    json!({"role": "user", "prompt_ids": [turn, turn], "reply_ids": []}),
                    json!({"role": "assistant", "prompt_ids": [], "reply_ids": [turn, turn]}),
                ]
            }
            _ => base,
        },
        "b2" => {
            if (50..=60).contains(&index) {
                base.into_iter().take(1).collect()
            } else {
                base
            }
        }
        _ => base,
    }
}

fn build_report(bytes: &[u64], directory_arm: &str) -> Value {
    assert_eq!(bytes.len(), REQUESTS);
    let (report_arm, node_options) = if directory_arm.starts_with('B') {
        (
            "hgp50_mss8",
            json!(["--heap-growing-percent=50", "--max-semi-space-size=8"]),
        )
    } else {
        ("default", json!([]))
    };
    let mut timeline = Vec::new();
    for (index, request_bytes) in bytes.iter().enumerate() {
        let turn = turn_for_index(index);
        timeline.push(json!({
            "request_index": index + 1,
            "timestamp_utc": "2026-01-01T00:00:00.000Z",
            "kind": "messages",
            "path": "/v1/messages",
            "request_marker": format!("CTXMARK_{turn:04}"),
            "last_turn": turn,
            "request_bytes": request_bytes,
            "response_bytes": 100,
            "response_marker": format!("ENDREPLY{turn:04}"),
            "response_generated": true,
            "response_delivered": true,
            "response_finished_utc": "2026-01-01T00:00:01.000Z",
            "response_duration_s": 0.001,
            "error": null,
        }));
    }
    let mut rows = Vec::new();
    for turn in 0..TURNS {
        let completion_index = completion_index_for_turn(turn);
        let extra = if turn == 62 { 1u64 } else { 0u64 };
        let server_count = if turn <= 61 { turn + 1 } else { turn + 2 } as u64;
        rows.push(json!([
            turn,
            "2026-01-01T00:00:00.000Z",
            1.0,
            (turn + 1) as f64,
            format!("CTXMARK_{turn:04}"),
            true,
            1 + extra,
            0,
            extra,
            bytes[completion_index],
            "2026-01-01T00:00:00.000Z",
            format!("ENDREPLY{turn:04}"),
            100,
            "2026-01-01T00:00:01.000Z",
            server_count,
            format!("ENDREPLY{turn:04}"),
            true,
            1000,
            900,
            100,
            1100,
            1
        ]));
    }
    json!({
        "arm": report_arm,
        "node_options": node_options,
        "completed": true,
        "turns_requested": TURNS,
        "turns_completed": TURNS,
        "timed_out": false,
        "partial_preserved": false,
        "failure": null,
        "failure_detail": null,
        "pending_incomplete_request": null,
        "close": {
            "method": "/exit",
            "clean": true,
            "eof_seen": true,
            "exit_status": 0,
            "signal": null,
        },
        "completion_checks": {"ok": true, "errors": []},
        "row_fields": ROW_FIELDS,
        "rows": rows,
        "provider_request_timeline": timeline,
        "extra_provider_request_count": 1,
        "compaction_extra_request_count": 1,
        "unaccounted_extra_provider_request_count": 0,
        "compaction": {
            "compaction_extra_requests": 1,
            "unaccounted_extra_requests": 0,
            "event_counts": {
                "session.compaction_start": 1,
                "session.compaction_complete": 1,
                "session.truncation": 513,
            },
        },
        "extra_provider_request_turns": [{
            "turn": 62,
            "extra_count": 1,
            "requests": [{
                "request_index": 63,
                "last_turn": 62,
                "request_bytes": bytes[62],
            }],
        }],
    })
}

fn build_context(arm: &str, kind: &str, bytes: &[u64]) -> Value {
    assert_eq!(bytes.len(), REQUESTS);
    let requests: Vec<Value> = bytes
        .iter()
        .enumerate()
        .map(|(index, request_bytes)| {
            json!({
                "index": index,
                "turn": turn_for_index(index),
                "request_bytes": request_bytes,
                "input_tokens": (request_bytes / 4).max(1),
                "messages": messages_for_kind(kind, index),
                "ok": true,
            })
        })
        .collect();
    json!({
        "schema": 1,
        "arm": arm,
        "requests": requests,
    })
}

fn temp_root(name: &str) -> PathBuf {
    let root = Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join("j13_compare")
        .join(name);
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(&root).expect("create test fixture root");
    root
}

fn write_arm(root: &Path, arm: &str, report: &Value, context: &Value) {
    let dir = root.join(arm);
    fs::create_dir_all(&dir).expect("create arm directory");
    fs::write(
        dir.join("report.json"),
        serde_json::to_string(report).expect("serialize report"),
    )
    .expect("write report");
    fs::write(
        dir.join("context.json"),
        serde_json::to_string(context).expect("serialize context"),
    )
    .expect("write context");
}

fn write_standard_fixture(name: &str) -> PathBuf {
    let root = temp_root(name);
    for (arm, kind) in [("A1", "base"), ("B1", "b1"), ("B2", "b2"), ("A2", "base")] {
        let bytes = bytes_for_kind(kind);
        write_arm(
            &root,
            arm,
            &build_report(&bytes, arm),
            &build_context(arm, kind, &bytes),
        );
    }
    root
}

fn write_fixed_fixture(name: &str, report_overrides: &[(&str, Value)]) -> PathBuf {
    let root = temp_root(name);
    for arm in ["A1", "B1", "B2", "A2"] {
        let bytes = base_bytes();
        write_arm(
            &root,
            arm,
            &build_report(&bytes, arm),
            &build_context(arm, "base", &bytes),
        );
    }
    for (arm, report) in report_overrides {
        let bytes = base_bytes();
        write_arm(&root, arm, report, &build_context(arm, "base", &bytes));
    }
    root
}

fn assert_forbidden_absent(text: &str) {
    for pattern in [
        "/tmp/",
        "/home/",
        "/applications/",
        "Bearer ",
        "bearer ",
        "HOME=",
        "TOKEN=",
        "ghp_",
    ] {
        assert!(
            !text.contains(pattern),
            "output contains forbidden pattern {pattern:?}"
        );
    }
}

#[test]
fn j12_confirmation_reports_are_valid_schema_controls() {
    let base = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../j12/confirmation/results");
    for name in ["confirmation_default.json", "confirmation_hgp50_mss8.json"] {
        let text = fs::read_to_string(base.join(name)).expect("read J12 schema control");
        let value: Value = serde_json::from_str(&text).expect("parse J12 schema control");
        let errors = report_schema_errors(&value);
        assert!(errors.is_empty(), "{name} schema errors: {errors:?}");
    }

    let mut bad = json!({"completed": true});
    bad.as_object_mut().unwrap().remove("completed");
    assert!(!report_schema_errors(&bad).is_empty());
}

#[test]
fn standard_fixture_compares_all_six_pairs_without_causal_claims() {
    let root = write_standard_fixture("standard");
    let doc = analyze_directory(&root);
    assert_eq!(doc["schema"], "ozma.j13.context-compare.v1");
    assert_eq!(doc["status"], "valid");
    assert_eq!(doc["evidence_valid"], true);
    assert_eq!(doc["no_causal_claims"], true);
    assert_eq!(doc["causal_claims"], false);
    assert_eq!(doc["wins_claimed"], false);
    assert!(doc["winner"].is_null());
    assert_eq!(doc["arms_order"], json!(["A1", "B1", "B2", "A2"]));
    assert_eq!(
        doc["pairs_order"],
        json!(["A1-B1", "A1-B2", "A1-A2", "B1-B2", "B1-A2", "B2-A2"])
    );
    assert_eq!(doc["within_policy_pairs"], json!(["A1-A2", "B1-B2"]));
    assert_eq!(
        doc["across_policy_pairs"],
        json!(["A1-B1", "A1-B2", "B1-A2", "B2-A2"])
    );
    for arm in ["A1", "B1", "B2", "A2"] {
        assert_eq!(doc["arms"][arm]["status"], "valid", "arm {arm}");
        assert_eq!(doc["arms"][arm]["request_count"], REQUESTS);
        assert_eq!(doc["arms"][arm]["token_formula_ok"], true);
        assert_eq!(doc["arms"][arm]["complete_650_plus_compaction"], true);
        assert_eq!(doc["arms"][arm]["extra_compaction_request"]["index"], 62);
        assert_eq!(doc["arms"][arm]["extra_compaction_request"]["turn"], 62);
    }
    assert_eq!(doc["arms"]["A1"]["drop_count"], 2);
    assert_eq!(doc["arms"]["B1"]["drop_count"], 2);

    let comparisons = doc["comparisons"].as_array().unwrap();
    assert_eq!(comparisons.len(), 6);
    for comparison in comparisons {
        assert_eq!(comparison["status"], "valid");
        assert_eq!(comparison["causal_claim"], false);
        assert_eq!(comparison["causal_claims"], false);
        let pair = comparison["pair"].as_str().unwrap();
        let expected_relation = if pair == "A1-A2" || pair == "B1-B2" {
            "within_policy"
        } else {
            "across_policy"
        };
        assert_eq!(
            comparison["policy_relation"], expected_relation,
            "pair {pair}"
        );
    }
}

#[test]
fn within_policy_identical_pair_is_identical_and_claims_no_causation() {
    let root = write_standard_fixture("within_identical");
    let doc = analyze_directory(&root);
    let pair = doc["comparisons"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["pair"] == "A1-A2")
        .unwrap();
    assert_eq!(pair["policy_relation"], "within_policy");
    assert_eq!(pair["identical"], true);
    assert!(pair["first_divergence"].is_null());
    assert!(pair["divergence_ranges"].as_array().unwrap().is_empty());
    assert_eq!(pair["messages"]["identical"], true);
    assert_eq!(pair["drop_timing"]["drop_events_equal"], true);
    assert_eq!(pair["reconvergence"]["final_requests_equal"], true);
    assert_eq!(doc["wins_claimed"], false);
    assert_eq!(pair["causal_claim"], false);
}

#[test]
fn pair_summarizes_order_absence_roles_ambiguity_drops_and_reconvergence() {
    let root = write_standard_fixture("divergent");
    let doc = analyze_directory(&root);
    let pair = doc["comparisons"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["pair"] == "A1-B1")
        .unwrap();
    assert_eq!(pair["status"], "valid");
    assert_eq!(pair["identical"], false);

    // First divergence is the message-order change at request index 10.
    assert_eq!(pair["first_divergence"]["request_index"], 10);
    assert_eq!(pair["first_divergence"]["turn"], 10);
    assert_eq!(pair["first_marker_divergence"]["request_index"], 10);
    assert_eq!(pair["first_divergence"]["message_diff"]["order_only"], true);
    assert_eq!(
        pair["first_divergence"]["message_diff"]["marker_membership_equal"],
        true
    );

    // Length divergence occurs at request index 100, earlier B1 drop.
    let first_length = &pair["first_length_divergence"];
    assert_eq!(first_length["index"], 100);
    assert_eq!(first_length["left_request_bytes"], 1000);
    assert_eq!(first_length["right_request_bytes"], 300);
    assert_eq!(first_length["delta"], -700);

    // Divergence ranges and reconvergence.
    let ranges = pair["divergence_ranges"].as_array().unwrap();
    let summary: Vec<(u64, u64)> = ranges
        .iter()
        .map(|range| {
            (
                range["start_index"].as_u64().unwrap(),
                range["end_index"].as_u64().unwrap(),
            )
        })
        .collect();
    assert_eq!(
        summary,
        vec![(10, 10), (20, 20), (30, 30), (40, 40), (100, 101)]
    );
    let length_range = ranges.iter().find(|r| r["start_index"] == 100).unwrap();
    assert_eq!(length_range["request_count"], 2);
    assert_eq!(length_range["reconverged_at_next_index"], 102);
    assert_eq!(
        pair["reconvergence"]["first_full_reconvergence"]["request_index"],
        11
    );
    assert_eq!(
        pair["reconvergence"]["first_message_reconvergence"]["request_index"],
        11
    );
    assert_eq!(
        pair["reconvergence"]["first_length_reconvergence"]["request_index"],
        102
    );
    assert_eq!(
        pair["reconvergence"]["last_divergence"]["request_index"],
        101
    );
    assert_eq!(pair["reconvergence"]["final_requests_equal"], true);
    assert_eq!(pair["reconvergence"]["final_messages_equal"], true);
    assert_eq!(pair["reconvergence"]["final_request_bytes_equal"], true);

    // Differing ids, roles, order and repeated-id ambiguity.
    let messages = &pair["messages"];
    assert_eq!(messages["identical"], false);
    assert_eq!(messages["first_differing_request_index"], 10);
    let aggregate = &messages["aggregate"];
    let only_left = aggregate["only_in_left"].as_array().unwrap();
    assert!(only_left
        .iter()
        .any(|item| item["kind"] == "reply" && item["id"] == 20));
    let only_right = aggregate["only_in_right"].as_array().unwrap();
    assert!(only_right
        .iter()
        .any(|item| item["kind"] == "reply" && item["id"] == 19));
    let count_diffs = aggregate["count_differences"].as_array().unwrap();
    assert!(count_diffs
        .iter()
        .any(|item| item["kind"] == "prompt" && item["id"] == 40));
    assert!(count_diffs
        .iter()
        .any(|item| item["kind"] == "reply" && item["id"] == 40));
    let ambiguous = aggregate["ambiguous_repeated"].as_array().unwrap();
    assert!(ambiguous.iter().any(|item| item["id"] == 40));
    assert!(aggregate["role_difference_requests"].as_u64().unwrap() >= 1);
    assert_eq!(aggregate["first_role_difference"]["request_index"], 10);
    assert!(aggregate["order_difference_requests"].as_u64().unwrap() >= 1);
    assert!(aggregate["message_order_only_requests"].as_u64().unwrap() >= 1);
    assert_eq!(aggregate["first_order_difference"]["request_index"], 10);

    // Drop timing: same drop size and from/to bytes, shifted two requests.
    let drops = &pair["drop_timing"];
    assert_eq!(drops["drop_counts_equal"], true);
    assert_eq!(drops["drop_events_equal"], false);
    assert_eq!(drops["left_drop_turns"], json!([101, 199]));
    assert_eq!(drops["right_drop_turns"], json!([99, 199]));
    let shifted = drops["timing_shifted_drops"].as_array().unwrap();
    assert_eq!(shifted.len(), 1);
    assert_eq!(shifted[0]["ordinal"], 0);
    assert_eq!(shifted[0]["drop_bytes"], 700);
    assert_eq!(shifted[0]["left"]["index"], 102);
    assert_eq!(shifted[0]["right"]["index"], 100);
    assert_eq!(shifted[0]["right_minus_left_index"], -2);
    assert_eq!(shifted[0]["baseline_bytes_equal"], true);
    assert_eq!(drops["ordinal_comparisons"][0]["kind"], "timing_shift");
    assert_eq!(drops["ordinal_comparisons"][1]["kind"], "equal");
    assert_eq!(drops["first_difference"]["ordinal"], 0);
}

#[test]
fn message_only_range_and_reconvergence_are_summarized() {
    let root = write_standard_fixture("message_range");
    let doc = analyze_directory(&root);
    let pair = doc["comparisons"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["pair"] == "A1-B2")
        .unwrap();
    assert_eq!(pair["status"], "valid");
    assert_eq!(pair["first_divergence"]["request_index"], 50);
    assert_eq!(pair["first_divergence"]["turn"], 50);
    assert!(pair["first_length_divergence"].is_null());
    assert_eq!(pair["request_lengths"]["request_bytes_identical"], true);
    assert_eq!(pair["request_lengths"]["differing_request_count"], 0);
    assert!(pair["first_marker_divergence"].is_object());
    let ranges = pair["divergence_ranges"].as_array().unwrap();
    assert_eq!(ranges.len(), 1);
    assert_eq!(ranges[0]["start_index"], 50);
    assert_eq!(ranges[0]["end_index"], 60);
    assert_eq!(ranges[0]["request_count"], 11);
    assert_eq!(ranges[0]["messages_differing_requests"], 11);
    assert_eq!(ranges[0]["reconverged_at_next_index"], 61);
    assert_eq!(
        pair["reconvergence"]["first_full_reconvergence"]["request_index"],
        61
    );
    assert_eq!(pair["drop_timing"]["drop_events_equal"], true);
    let messages = &pair["messages"];
    assert_eq!(messages["identical"], false);
    assert_eq!(messages["differing_request_count"], 11);
    assert!(messages["aggregate"]["only_in_left"]
        .as_array()
        .unwrap()
        .iter()
        .any(|item| item["kind"] == "reply" && item["id"] == 50));
}

#[test]
fn missing_and_malformed_evidence_is_rejected_without_panicking() {
    let root = write_standard_fixture("missing_evidence");
    fs::remove_file(root.join("A1/context.json")).unwrap();
    let doc = analyze_directory(&root);
    assert_eq!(doc["status"], "invalid");
    assert_eq!(doc["evidence_valid"], false);
    assert_eq!(doc["arms"]["A1"]["status"], "invalid");
    assert!(doc["arms"]["A1"]["errors"]
        .to_string()
        .contains("context.json: missing or unreadable"));
    assert_eq!(doc["comparisons"].as_array().unwrap().len(), 6);
    let pair = doc["comparisons"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["pair"] == "A1-B1")
        .unwrap();
    assert_eq!(pair["status"], "invalid");
    assert_eq!(pair["evidence_valid"], false);

    let root = write_standard_fixture("malformed_report");
    fs::write(root.join("B1/report.json"), "{not json").unwrap();
    let doc = analyze_directory(&root);
    assert_eq!(doc["status"], "invalid");
    assert!(doc["arms"]["B1"]["errors"]
        .to_string()
        .contains("report.json: invalid JSON"));

    let root = write_standard_fixture("missing_arm");
    fs::remove_dir_all(root.join("B2")).unwrap();
    let doc = analyze_directory(&root);
    assert_eq!(doc["status"], "invalid");
    assert_eq!(doc["arms"]["B2"]["status"], "invalid");
    assert!(doc["arms"]["B2"]["errors"]
        .to_string()
        .contains("report.json: missing or unreadable"));
}

fn assert_a1_context_rejected(name: &str, mutate: impl FnOnce(&mut Value), needle: &str) {
    let root = write_standard_fixture(name);
    let bytes = base_bytes();
    let mut context = build_context("A1", "base", &bytes);
    mutate(&mut context);
    fs::write(
        root.join("A1/context.json"),
        serde_json::to_string(&context).unwrap(),
    )
    .unwrap();
    let doc = analyze_directory(&root);
    assert_eq!(doc["status"], "invalid", "case {needle}");
    assert_eq!(doc["arms"]["A1"]["status"], "invalid", "case {needle}");
    let errors = doc["arms"]["A1"]["errors"].to_string();
    assert!(
        errors.contains(needle),
        "case {needle}: expected error fragment, got {errors}"
    );
    assert_eq!(doc["comparisons"].as_array().unwrap().len(), 6);
}

#[test]
fn context_cross_checks_reject_schema_arm_order_token_and_observation_errors() {
    assert_a1_context_rejected(
        "bad_schema",
        |context| context["schema"] = json!(2),
        "context.schema",
    );
    assert_a1_context_rejected(
        "bad_arm",
        |context| context["arm"] = json!("A2"),
        "context.arm",
    );
    assert_a1_context_rejected(
        "short_requests",
        |context| {
            context["requests"].as_array_mut().unwrap().pop();
        },
        "context.requests: expected",
    );
    assert_a1_context_rejected(
        "bad_index",
        |context| context["requests"][0]["index"] = json!(1),
        "context.requests[0].index",
    );
    assert_a1_context_rejected(
        "bad_turn",
        |context| context["requests"][0]["turn"] = json!(5),
        "context.requests[0].turn",
    );
    assert_a1_context_rejected(
        "bad_bytes_vs_timeline",
        |context| context["requests"][0]["request_bytes"] = json!(9999),
        "context.requests[0].request_bytes: does not match report timeline",
    );
    assert_a1_context_rejected(
        "bad_token_formula",
        |context| {
            let tokens = context["requests"][0]["input_tokens"].as_u64().unwrap();
            context["requests"][0]["input_tokens"] = json!(tokens + 1);
        },
        "context.requests[0].input_tokens: expected max(1, request_bytes // 4)",
    );
    assert_a1_context_rejected(
        "bad_ok",
        |context| context["requests"][0]["ok"] = json!(false),
        "context.requests[0].ok: false",
    );
    assert_a1_context_rejected(
        "bad_role",
        |context| context["requests"][0]["messages"][0]["role"] = json!("system"),
        "context.requests[0].messages[0].role",
    );
    assert_a1_context_rejected(
        "bad_id_type",
        |context| context["requests"][0]["messages"][0]["prompt_ids"] = json!([-1]),
        "context.requests[0].messages[0].prompt_ids[0]",
    );
    assert_a1_context_rejected(
        "bad_id_range",
        |context| context["requests"][0]["messages"][0]["prompt_ids"] = json!([9999]),
        "outside 0..649",
    );
    assert_a1_context_rejected(
        "missing_messages",
        |context| {
            context["requests"][0]
                .as_object_mut()
                .unwrap()
                .remove("messages");
        },
        "context.requests[0].messages: missing",
    );
    assert_a1_context_rejected(
        "empty_messages",
        |context| context["requests"][0]["messages"] = json!([]),
        "context.requests[0].messages: expected nonempty message array",
    );
    assert_a1_context_rejected(
        "future_prompt_id",
        |context| {
            context["requests"][0]["messages"][0]["prompt_ids"] = json!([0, 1]);
        },
        "marker id 1 exceeds request turn 0",
    );
    assert_a1_context_rejected(
        "future_reply_id",
        |context| {
            context["requests"][1]["messages"][1]["reply_ids"] = json!([1, 2]);
        },
        "marker id 2 exceeds request turn 1",
    );
    assert_a1_context_rejected(
        "missing_current_prompt",
        |context| {
            context["requests"][5]["messages"] = json!([
                {"role": "assistant", "prompt_ids": [], "reply_ids": [5]}
            ]);
        },
        "context.requests[5].messages: current prompt ID 5 missing on ordinary call",
    );
}

#[test]
fn incomplete_or_mismatched_reports_are_rejected() {
    let bytes = base_bytes();
    let mut report = build_report(&bytes, "A1");
    report["completed"] = json!(false);
    let root = write_fixed_fixture("bad_completed", &[("A1", report)]);
    let doc = analyze_directory(&root);
    assert_eq!(doc["status"], "invalid");
    assert!(doc["arms"]["A1"]["errors"]
        .to_string()
        .contains("report.completed: expected true"));

    let mut report = build_report(&bytes, "B1");
    report["rows"].as_array_mut().unwrap().pop();
    let root = write_fixed_fixture("bad_rows", &[("B1", report)]);
    let doc = analyze_directory(&root);
    assert_eq!(doc["status"], "invalid");
    assert!(doc["arms"]["B1"]["errors"]
        .to_string()
        .contains("report.rows: expected 650 rows"));

    let mut report = build_report(&bytes, "B2");
    report["provider_request_timeline"]
        .as_array_mut()
        .unwrap()
        .pop();
    let root = write_fixed_fixture("bad_timeline_len", &[("B2", report)]);
    let doc = analyze_directory(&root);
    assert_eq!(doc["status"], "invalid");
    assert!(doc["arms"]["B2"]["errors"]
        .to_string()
        .contains("provider_request_timeline: expected 651 requests"));

    let mut report = build_report(&bytes, "A2");
    report
        .as_object_mut()
        .unwrap()
        .remove("compaction_extra_request_count");
    let root = write_fixed_fixture("missing_compaction_count", &[("A2", report)]);
    let doc = analyze_directory(&root);
    assert_eq!(doc["status"], "invalid");
    assert!(doc["arms"]["A2"]["errors"]
        .to_string()
        .contains("report.compaction_extra_request_count: missing"));
}

#[test]
fn extra_fields_are_allowed_and_output_is_sanitized() {
    let root = write_standard_fixture("extra_fields_sanitized");
    let bytes = base_bytes();
    let mut report = build_report(&bytes, "A1");
    report["extra_note"] = json!("Bearer secret-token /tmp/private HOME=/home/x");
    fs::write(
        root.join("A1/report.json"),
        serde_json::to_string(&report).unwrap(),
    )
    .unwrap();
    let mut context = build_context("A1", "base", &bytes);
    context["extra_root"] = json!("/tmp/opencode/private Bearer abc HOME=xyz");
    context["requests"][0]["extra_request"] = json!("GH_TOKEN=ghp_secret");
    context["requests"][0]["messages"][0]["extra_message"] =
        json!("/applications/data/private Bearer xyz");
    fs::write(
        root.join("A1/context.json"),
        serde_json::to_string(&context).unwrap(),
    )
    .unwrap();
    let doc = analyze_directory(&root);
    assert_eq!(doc["status"], "valid");
    let text = serde_json::to_string(&doc).unwrap();
    assert_forbidden_absent(&text);
    assert!(!text.contains("secret-token"));
    assert!(!text.contains("ghp_secret"));
    assert!(!text.contains("extra_root"));
    assert!(!text.contains("extra_message"));
}

#[test]
fn capture_identity_requires_consistent_label_policy_order_and_flags() {
    let mut report = build_report(&base_bytes(), "B1");
    report["arm"] = json!("B1");
    report["j13_arm"] = json!("B1");
    report["j13_policy"] = json!("fixed");
    report["j13_arm_order"] = json!(["A1", "B1", "B2", "A2"]);
    let root = write_fixed_fixture("capture_identity", &[("B1", report.clone())]);
    assert_eq!(analyze_directory(&root)["status"], "valid");
    for (field, value) in [
        ("arm", json!("B2")),
        ("j13_arm", json!("B2")),
        ("j13_policy", json!("default")),
        ("j13_arm_order", json!([])),
        ("node_options", json!([])),
    ] {
        let mut bad = report.clone();
        bad[field] = value;
        let path = write_fixed_fixture(field, &[("B1", bad)]);
        assert_eq!(analyze_directory(&path)["status"], "invalid", "{field}");
        fs::remove_dir_all(path).unwrap();
    }
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn report_arm_and_node_options_must_match_directory_policy() {
    let bytes = base_bytes();

    let mut report = build_report(&bytes, "A1");
    report["arm"] = json!("hgp50_mss8");
    report["node_options"] = json!(["--heap-growing-percent=50", "--max-semi-space-size=8"]);
    let root = write_fixed_fixture("mislabeled_a1", &[("A1", report)]);
    let doc = analyze_directory(&root);
    assert_eq!(doc["status"], "invalid");
    let errors = doc["arms"]["A1"]["errors"].to_string();
    assert!(errors.contains("report.arm: expected default for directory policy A1"));
    assert!(errors.contains("does not match directory policy A1"));

    let mut report = build_report(&bytes, "B1");
    report["arm"] = json!("default");
    report["node_options"] = json!([]);
    let root = write_fixed_fixture("mislabeled_b1", &[("B1", report)]);
    let doc = analyze_directory(&root);
    assert_eq!(doc["status"], "invalid");
    assert!(doc["arms"]["B1"]["errors"]
        .to_string()
        .contains("report.arm: expected hgp50_mss8 for directory policy B1"));

    let mut report = build_report(&bytes, "A2");
    report["node_options"] = json!(["--optimize-for-size"]);
    let root = write_fixed_fixture("bad_a2_options", &[("A2", report)]);
    let doc = analyze_directory(&root);
    assert_eq!(doc["status"], "invalid");
    assert!(doc["arms"]["A2"]["errors"]
        .to_string()
        .contains("report.node_options: expected [] for report.arm default"));

    let mut report = build_report(&bytes, "B2");
    report["node_options"] = json!([]);
    let root = write_fixed_fixture("bad_b2_options", &[("B2", report)]);
    let doc = analyze_directory(&root);
    assert_eq!(doc["status"], "invalid");
    assert!(doc["arms"]["B2"]["errors"]
        .to_string()
        .contains("does not match directory policy B2"));
}

#[test]
fn identical_blank_observations_for_all_arms_are_rejected_not_equal() {
    // Empty messages on every request in every arm.
    let root = write_standard_fixture("blank_empty");
    let bytes = base_bytes();
    for arm in ["A1", "B1", "B2", "A2"] {
        let mut context = build_context(arm, "base", &bytes);
        for request in context["requests"].as_array_mut().unwrap() {
            request["messages"] = json!([]);
        }
        fs::write(
            root.join(arm).join("context.json"),
            serde_json::to_string(&context).unwrap(),
        )
        .unwrap();
    }
    let doc = analyze_directory(&root);
    assert_eq!(doc["status"], "invalid");
    assert_eq!(doc["evidence_valid"], false);
    assert_eq!(doc["evidence_errors"].as_array().unwrap().len(), 4);
    for arm in ["A1", "B1", "B2", "A2"] {
        assert_eq!(doc["arms"][arm]["status"], "invalid", "arm {arm}");
        assert!(doc["arms"][arm]["errors"]
            .to_string()
            .contains("messages: expected nonempty message array"));
    }
    for comparison in doc["comparisons"].as_array().unwrap() {
        assert_eq!(comparison["status"], "invalid");
        assert_eq!(comparison["evidence_valid"], false);
        assert_ne!(comparison["identical"], json!(true));
    }

    // Nonempty messages but no marker IDs anywhere in any arm: entirely
    // markerless timelines must not compare as valid equality.
    let root = write_standard_fixture("blank_markerless");
    for arm in ["A1", "B1", "B2", "A2"] {
        let mut context = build_context(arm, "base", &bytes);
        for request in context["requests"].as_array_mut().unwrap() {
            request["messages"] = json!([
                {"role": "user", "prompt_ids": [], "reply_ids": []},
                {"role": "assistant", "prompt_ids": [], "reply_ids": []}
            ]);
        }
        fs::write(
            root.join(arm).join("context.json"),
            serde_json::to_string(&context).unwrap(),
        )
        .unwrap();
    }
    let doc = analyze_directory(&root);
    assert_eq!(doc["status"], "invalid");
    assert_eq!(doc["evidence_valid"], false);
    for arm in ["A1", "B1", "B2", "A2"] {
        assert_eq!(doc["arms"][arm]["status"], "invalid", "arm {arm}");
        assert!(doc["arms"][arm]["errors"]
            .to_string()
            .contains("entirely markerless timeline"));
    }
    for comparison in doc["comparisons"].as_array().unwrap() {
        assert_eq!(comparison["status"], "invalid");
        assert_ne!(comparison["identical"], json!(true));
    }
}

#[test]
fn extra_compaction_call_is_handled_separately_and_divergence_is_preserved() {
    let root = write_standard_fixture("extra_separate");
    let bytes = base_bytes();
    let mut context = build_context("A1", "base", &bytes);
    // Index 62 is the extra compaction request (turn 62); its ordinary
    // completion is index 63. Removing the current prompt ID from the extra
    // call is allowed, while all ordinary calls still carry their current
    // prompt ID.
    context["requests"][62]["messages"] = json!([
        {"role": "assistant", "prompt_ids": [], "reply_ids": [62]}
    ]);
    fs::write(
        root.join("A1/context.json"),
        serde_json::to_string(&context).unwrap(),
    )
    .unwrap();
    let doc = analyze_directory(&root);
    assert_eq!(doc["status"], "valid");
    assert_eq!(doc["arms"]["A1"]["status"], "valid");
    let pair = doc["comparisons"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["pair"] == "A1-A2")
        .unwrap();
    assert_eq!(pair["status"], "valid");
    assert_eq!(pair["identical"], false);
    assert_eq!(pair["first_divergence"]["request_index"], 62);
    assert_eq!(pair["first_divergence"]["turn"], 62);
    assert_eq!(
        pair["first_divergence"]["reasons"],
        json!(["messages", "roles", "marker_ids", "marker_order"])
    );
}

#[test]
fn sanitizer_removes_paths_tokens_and_environment_assignments() {
    let raw = "x /tmp/private /home/u/file Bearer abc.def GH_TOKEN=ghp_x HOME=/root/y café";
    let cleaned = sanitize_text(raw);
    assert_forbidden_absent(&cleaned);
    assert!(!cleaned.contains("abc.def"));
    assert!(!cleaned.contains("ghp_x"));
    assert!(!cleaned.contains("/root/y"));
    assert!(cleaned.contains("<path>"));
    assert!(cleaned.contains("<redacted>"));
    assert!(cleaned.contains("café"));
}

#[test]
fn cli_emits_sanitized_deterministic_json_and_exit_codes() {
    let exe = env!("CARGO_BIN_EXE_ozma-j13-compare");
    let root = write_standard_fixture("cli");
    let output = Command::new(exe).arg(&root).output().unwrap();
    assert_eq!(output.status.code(), Some(0));
    let text = String::from_utf8(output.stdout).unwrap();
    assert_forbidden_absent(&text);
    let doc: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(doc["status"], "valid");
    assert_eq!(doc["comparisons"].as_array().unwrap().len(), 6);
    let second = Command::new(exe).arg(&root).output().unwrap();
    assert_eq!(second.status.code(), Some(0));
    assert_eq!(text, String::from_utf8(second.stdout).unwrap());

    let missing_root = temp_root("cli_missing");
    let output = Command::new(exe).arg(&missing_root).output().unwrap();
    assert_eq!(output.status.code(), Some(1));
    let text = String::from_utf8(output.stdout).unwrap();
    assert_forbidden_absent(&text);
    let doc: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(doc["status"], "invalid");
    assert_eq!(doc["comparisons"].as_array().unwrap().len(), 6);

    let output = Command::new(exe).output().unwrap();
    assert_eq!(output.status.code(), Some(2));
    assert!(String::from_utf8(output.stderr).unwrap().contains("usage:"));
    let help = Command::new(exe).arg("--help").output().unwrap();
    assert_eq!(help.status.code(), Some(0));
    assert!(String::from_utf8(help.stdout).unwrap().contains("usage:"));
}
