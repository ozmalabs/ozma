use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use ozma_j12_timeline::{analyze_texts, percentile_r7, sanitize_text};
use serde_json::{json, Value};

fn default_path() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../sustained/results/sustained_default.json")
}

fn default_text() -> String {
    fs::read_to_string(default_path()).expect("completed sustained_default.json must be readable")
}

fn default_value() -> Value {
    serde_json::from_str(&default_text()).expect("default report must be JSON")
}

fn analyze(value: &Value, label: &str) -> Value {
    let doc = analyze_texts(&[(label.to_string(), value.to_string())]);
    assert_eq!(doc["reports"].as_array().unwrap().len(), 1);
    doc["reports"][0].clone()
}

fn analyze_pair(base: &Value, other: &Value) -> Value {
    analyze_texts(&[
        ("sustained_default.json".to_string(), base.to_string()),
        ("synthetic_variant.json".to_string(), other.to_string()),
    ])
}

type MutationCase<'a> = (&'a str, Box<dyn Fn(&mut Value)>);

fn assert_forbidden_absent(text: &str) {
    for pattern in [
        "/tmp/",
        "/home/",
        "/applications/",
        "Bearer ",
        "bearer ",
        "HOME=",
        "GH_TOKEN=",
        "ghp_",
    ] {
        assert!(
            !text.contains(pattern),
            "sanitized output contains forbidden pattern {pattern:?}"
        );
    }
}

#[test]
fn legacy_total_is_optional_but_must_agree_when_present() {
    let mut report = default_value();
    let legacy = "legacy_lumped_event_count";
    report["compaction"].as_object_mut().unwrap().remove(legacy);
    assert_eq!(analyze(&report, "current")["status"], "valid");
    report["compaction"][legacy] = json!(514);
    assert_eq!(analyze(&report, "conflict")["status"], "invalid");
    report["compaction"][legacy] = json!(515);
    report["compaction"]
        .as_object_mut()
        .unwrap()
        .remove("all_event_count");
    assert_eq!(analyze(&report, "legacy_only")["status"], "incomplete");
}

#[test]
fn default_report_validates_and_metrics_are_recomputed() {
    let doc = analyze_texts(&[("sustained_default.json".to_string(), default_text())]);
    assert_eq!(doc["status"], "valid");
    assert_eq!(doc["complete"], true);
    assert_eq!(doc["valid"], true);
    assert_eq!(doc["wins_claimed"], false);
    assert!(doc["winner"].is_null());

    let report = &doc["reports"][0];
    assert_eq!(report["status"], "valid");
    assert_eq!(report["complete"], true);
    assert_eq!(report["valid"], true);
    assert!(report["missing_checks"].as_array().unwrap().is_empty());
    assert!(report["mismatches"].as_array().unwrap().is_empty());

    let checks = &report["checks"];
    for name in [
        "source_identity",
        "workload",
        "rows_and_turns",
        "markers",
        "timeline_delivery",
        "compaction_and_truncations",
        "counts_and_accounting",
        "exit_and_integrity",
        "memory_samples",
        "per_100_turn_segments",
        "pss_sampled_integral",
        "memory_growth_after_turn_200",
    ] {
        assert_eq!(checks[name]["ok"], true, "check group {name} should pass");
    }

    let metrics = &report["metrics"];
    assert_eq!(metrics["elapsed_s"], 1079.143);
    assert_eq!(metrics["peak_pss_kib"], 2781648);
    assert_eq!(metrics["peak_rss_kib"], 2888056);
    assert_eq!(metrics["last_turn_pss_kib"], 2778654);
    assert_eq!(metrics["baseline_pss_kib"], 266165);
    assert_eq!(metrics["visible_markers_observed"], 650);
    assert_eq!(metrics["timeline_entry_count"], 651);
    assert_eq!(metrics["extra_provider_request_turns"], json!([62]));
    assert_eq!(metrics["extra_provider_request_indices"], json!([[62, 63]]));

    // Memory growth after 0-based turn 200 (row index 200 -> final turn 649).
    let growth = &metrics["memory_growth_after_turn_200"];
    assert_eq!(growth["from_turn"], 200);
    assert_eq!(growth["to_turn"], 649);
    assert_eq!(growth["anchor_pss_kib"], 1203248);
    assert_eq!(growth["last_pss_kib"], 2778654);
    assert_eq!(growth["pss_growth_kib"], 1575406);
    assert_eq!(growth["peak_pss_after_turn_200_kib"], 2781648);
    assert_eq!(growth["peak_pss_growth_kib"], 1578400);

    // 7 per-100-turn segments: 0-99 ... 600-649 (last has 50 turns).
    let segments = metrics["segments"].as_array().unwrap();
    assert_eq!(segments.len(), 7);
    assert_eq!(segments[0]["from_turn"], 0);
    assert_eq!(segments[0]["to_turn"], 99);
    assert_eq!(segments[0]["wall_s"], 94.304);
    assert_eq!(segments[6]["from_turn"], 600);
    assert_eq!(segments[6]["to_turn"], 649);
    assert_eq!(segments[6]["turns"], 50);
    let wall_sum: f64 = segments
        .iter()
        .map(|segment| segment["wall_s"].as_f64().unwrap())
        .sum();
    assert!((wall_sum - 1077.977).abs() < 0.002);
    for segment in segments {
        assert!(segment["p50_turn_latency_s"].as_f64().unwrap() > 0.0);
        assert!(segment["p95_turn_latency_s"].as_f64().unwrap() > 0.0);
        assert!(
            segment["p95_turn_latency_s"].as_f64().unwrap()
                >= segment["p50_turn_latency_s"].as_f64().unwrap()
        );
        assert_eq!(
            segment["turns"],
            100.min(650 - segment["from_turn"].as_u64().unwrap() as usize)
        );
    }

    // PSS sampled integral independently recomputed from rows.
    let raw = default_value();
    let rows = raw["rows"].as_array().unwrap();
    let mut manual_integral = 0.0f64;
    for index in 1..rows.len() {
        let dt = rows[index][3].as_f64().unwrap() - rows[index - 1][3].as_f64().unwrap();
        let avg = (rows[index][17].as_f64().unwrap() + rows[index - 1][17].as_f64().unwrap()) / 2.0;
        manual_integral += avg * dt;
    }
    let integral = metrics["pss_sampled_integral_kib_s"].as_f64().unwrap();
    assert!((integral - 1_993_755_583.043).abs() < 0.01);
    assert!((integral - manual_integral).abs() < 0.01);
    assert_eq!(metrics["pss_sampled_integral_duration_s"], 1074.12);
    assert_eq!(metrics["pss_sampled_integral_mean_pss_kib"], 1_856_175.83);

    // Timeline delivery and compaction/truncation separation.
    let timeline = &checks["timeline_delivery"];
    assert_eq!(timeline["entry_count"], 651);
    assert_eq!(timeline["messages_count"], 651);
    assert_eq!(timeline["delivered_count"], 651);
    assert_eq!(timeline["generated_count"], 651);
    assert_eq!(timeline["all_entries_delivered"], true);
    assert_eq!(timeline["completion_requests"], 650);
    assert_eq!(timeline["extra_requests"], 1);
    assert_eq!(timeline["matched_completion_rows"], 650);

    let compaction = &checks["compaction_and_truncations"];
    assert_eq!(compaction["recomputed_compaction_session_events"], 2);
    assert_eq!(compaction["recomputed_truncation_events"], 513);
    assert_eq!(compaction["recomputed_all_session_events"], 515);
    assert_eq!(compaction["recomputed_extra_provider_requests"], 1);
    assert_eq!(compaction["recomputed_associated_extra_requests"], 1);
    assert_eq!(compaction["recomputed_unaccounted_extra_requests"], 0);
    assert_eq!(compaction["request_byte_drop_count"], 6);
    assert_eq!(
        compaction["recomputed_event_counts"],
        json!({
            "session.compaction_complete": 1,
            "session.compaction_start": 1,
            "session.truncation": 513,
        })
    );
    assert_eq!(checks["exit_and_integrity"]["exit_method"], "/exit");
    assert_eq!(checks["exit_and_integrity"]["exit_status"], 0);
    assert_eq!(checks["exit_and_integrity"]["close_clean"], true);
    assert_eq!(checks["markers"]["observed_visible_markers"], 650);
}

#[test]
fn self_comparison_is_zero_delta_and_claims_no_winner() {
    let text = default_text();
    let doc = analyze_texts(&[
        ("sustained_default.json".to_string(), text.clone()),
        ("sustained_default.json".to_string(), text),
    ]);
    assert_eq!(doc["status"], "valid");
    assert_eq!(doc["complete"], true);
    assert_eq!(doc["wins_claimed"], false);
    assert!(doc["winner"].is_null());
    assert_eq!(doc["reports"][0]["label"], "sustained_default.json");
    assert_eq!(doc["reports"][1]["label"], "sustained_default.json#2");

    let comparison = &doc["comparisons"][0];
    assert_eq!(comparison["matched"]["ok"], true);
    assert_eq!(comparison["paired_deltas"]["ok"], true);
    assert_eq!(comparison["wins_claimed"], false);
    assert!(comparison["winner"].is_null());
    assert_eq!(
        comparison["matched"]["details"]["same_turn_matches_650"],
        true
    );
    assert_eq!(
        comparison["matched"]["details"]["timeline_entries_equal"],
        true
    );
    assert_eq!(
        comparison["matched"]["details"]["compaction_and_truncation_equal"],
        true
    );
    let metrics = &comparison["paired_deltas"]["details"]["metrics"];
    assert_eq!(metrics["elapsed_s"]["delta"], 0.0);
    assert_eq!(metrics["peak_pss_kib"]["delta"], 0.0);
    assert_eq!(metrics["pss_sampled_integral_kib_s"]["delta"], 0.0);
    assert_eq!(
        metrics["memory_growth_after_turn_200_pss_growth_kib"]["delta"],
        0.0
    );
    assert_eq!(metrics["segments"].as_array().unwrap().len(), 7);
    assert_eq!(metrics["segments"][0]["wall_s"]["delta"], 0.0);
    assert_eq!(metrics["segments"][0]["p50_turn_latency_s"]["delta"], 0.0);
}

#[test]
fn valid_latency_variant_produces_paired_segment_deltas() {
    let base = default_value();
    let mut variant = base.clone();
    // Reduce the first 100 turn latencies by 10%; still within the allowed
    // interval since each sample and keeps every derived field valid.
    for index in 0..100 {
        let original = variant["rows"][index][2].as_f64().unwrap();
        variant["rows"][index][2] = json!(original * 0.9);
    }
    let doc = analyze_pair(&base, &variant);
    assert_eq!(doc["status"], "valid");
    assert_eq!(doc["reports"][1]["status"], "valid");
    let comparison = &doc["comparisons"][0];
    assert_eq!(comparison["matched"]["ok"], true);
    let segments = comparison["paired_deltas"]["details"]["metrics"]["segments"]
        .as_array()
        .unwrap();
    let p50_delta = segments[0]["p50_turn_latency_s"]["delta"].as_f64().unwrap();
    let p95_delta = segments[0]["p95_turn_latency_s"]["delta"].as_f64().unwrap();
    assert!(p50_delta < 0.0, "expected lower p50 delta, got {p50_delta}");
    assert!(p95_delta < 0.0, "expected lower p95 delta, got {p95_delta}");
    assert_eq!(segments[0]["wall_s"]["delta"], 0.0);
    assert_eq!(segments[1]["p50_turn_latency_s"]["delta"], 0.0);
}

#[test]
fn source_identity_mutations_are_identified() {
    let cases: Vec<MutationCase> = vec![
        (
            "pins.engine.sha256",
            Box::new(|v| v["pins"]["engine"]["sha256"] = json!("0".repeat(64))),
        ),
        (
            "pins.package.loader_sha256",
            Box::new(|v| {
                v["pins"]["package"]["loader_sha256"] = json!("1".repeat(64));
            }),
        ),
        (
            "pins.package.app_sha256",
            Box::new(|v| {
                v["pins"]["package"]["app_sha256"] = json!("2".repeat(64));
            }),
        ),
        (
            "integrity_after.package_unchanged",
            Box::new(|v| v["integrity_after"]["package_unchanged"] = json!(false)),
        ),
        ("entry", Box::new(|v| v["entry"] = json!("modified loader"))),
        (
            "engine_runtime_version",
            Box::new(|v| v["engine_runtime_version"] = json!("v99.0.0")),
        ),
    ];
    for (needle, mutate) in cases {
        let mut value = default_value();
        mutate(&mut value);
        let report = analyze(&value, "synthetic.json");
        assert_eq!(report["status"], "invalid", "case {needle}");
        assert_eq!(report["complete"], true, "case {needle}");
        assert_eq!(
            report["checks"]["source_identity"]["ok"], false,
            "case {needle}"
        );
        let mismatch_text = report["mismatches"].to_string();
        assert!(
            mismatch_text.contains(needle),
            "case {needle}: mismatch should name field, got {mismatch_text}"
        );
    }

    let mut missing = default_value();
    missing.as_object_mut().unwrap().remove("pins");
    let report = analyze(&missing, "synthetic.json");
    assert_eq!(report["status"], "incomplete");
    assert_eq!(report["complete"], false);
    assert!(report["missing_checks"].to_string().contains("pins"));
}

#[test]
fn marker_and_count_mutations_are_identified() {
    let mut value = default_value();
    value["rows"][123][15] = json!("ENDREPLY9999");
    let report = analyze(&value, "synthetic.json");
    assert_eq!(report["status"], "invalid");
    assert_eq!(report["checks"]["markers"]["ok"], false);
    let mismatch_text = report["mismatches"].to_string();
    assert!(mismatch_text.contains("markers: row 123 visible_marker"));
    assert!(mismatch_text.contains("counts_distinct.observed_output_marker_count"));

    let mut flag = default_value();
    flag["rows"][7][16] = json!(false);
    let report = analyze(&flag, "synthetic.json");
    assert_eq!(report["status"], "invalid");
    assert_eq!(report["checks"]["markers"]["ok"], false);
    assert!(report["mismatches"]
        .to_string()
        .contains("row 7 visible_ok"));

    let mut missing_marker = default_value();
    missing_marker["missing_markers"] = json!(["ENDREPLY0649"]);
    missing_marker["missing_marker_count"] = json!(1);
    let report = analyze(&missing_marker, "synthetic.json");
    assert_eq!(report["status"], "invalid");
    assert!(report["mismatches"].to_string().contains("missing_markers"));
}

#[test]
fn timeline_delivery_mutations_are_identified() {
    let mut value = default_value();
    value["provider_request_timeline"][100]["response_delivered"] = json!(false);
    let report = analyze(&value, "synthetic.json");
    assert_eq!(report["status"], "invalid");
    let timeline = &report["checks"]["timeline_delivery"];
    assert_eq!(timeline["ok"], false);
    assert_eq!(timeline["all_entries_delivered"], false);
    assert_eq!(timeline["undelivered_request_indices"], json!([101]));
    let mismatch_text = report["mismatches"].to_string();
    assert!(mismatch_text.contains("response_delivered: expected true, got false"));
    assert!(mismatch_text.contains("counts_distinct.response_count_ok"));

    let mut generated = default_value();
    generated["provider_request_timeline"][5]["response_generated"] = json!(false);
    let report = analyze(&generated, "synthetic.json");
    assert_eq!(report["status"], "invalid");
    assert!(report["mismatches"]
        .to_string()
        .contains("provider_request_timeline[5].response_generated"));

    let mut error = default_value();
    error["provider_request_timeline"][10]["error"] = json!("disconnect");
    let report = analyze(&error, "synthetic.json");
    assert_eq!(report["status"], "invalid");
    assert!(report["mismatches"]
        .to_string()
        .contains("error: expected null"));
}

#[test]
fn compaction_extra_request_and_truncations_are_distinct_and_validated() {
    let report = analyze(&default_value(), "sustained_default.json");
    let compaction = &report["checks"]["compaction_and_truncations"];
    assert_eq!(compaction["recomputed_extra_provider_requests"], 1);
    assert_eq!(compaction["recomputed_compaction_session_events"], 2);
    assert_eq!(compaction["recomputed_truncation_events"], 513);
    assert_eq!(compaction["recomputed_all_session_events"], 515);
    assert_eq!(compaction["recomputed_extra_request_indices"], json!([63]));

    let mut truncated = default_value();
    truncated["compaction"]["event_counts"]["session.truncation"] = json!(512);
    let report = analyze(&truncated, "synthetic.json");
    assert_eq!(report["status"], "invalid");
    let mismatch_text = report["mismatches"].to_string();
    assert!(mismatch_text.contains("event_counts.session.truncation: expected 513, got 512"));
    assert!(mismatch_text.contains("all_event_count: expected 514, got 515"));

    let mut extra_count = default_value();
    extra_count["extra_provider_request_count"] = json!(2);
    let report = analyze(&extra_count, "synthetic.json");
    assert_eq!(report["status"], "invalid");
    assert!(report["mismatches"]
        .to_string()
        .contains("extra_provider_request_count: expected 1, got 2"));

    let mut drop_claim = default_value();
    drop_claim["compaction"]["compaction_associated_request_bytes_drops"][0]["drop_bytes"] =
        json!(0);
    let report = analyze(&drop_claim, "synthetic.json");
    assert_eq!(report["status"], "invalid");
    assert!(report["mismatches"]
        .to_string()
        .contains("compaction_associated_request_bytes_drops[0]"));

    let mut extra_accounting = default_value();
    extra_accounting["extra_provider_request_accounting"][0]["compaction_associated"] =
        json!(false);
    let report = analyze(&extra_accounting, "synthetic.json");
    assert_eq!(report["status"], "invalid");
    assert!(report["mismatches"]
        .to_string()
        .contains("extra_provider_request_accounting[0]"));
}

#[test]
fn exit_workspace_and_fixture_mutations_are_identified() {
    let cases: Vec<MutationCase> = vec![
        (
            "report.close.exit_status: expected 0, got 1",
            Box::new(|v| v["close"]["exit_status"] = json!(1)),
        ),
        (
            "report.close.clean: expected true, got false",
            Box::new(|v| v["close"]["clean"] = json!(false)),
        ),
        (
            "report.close.method",
            Box::new(|v| v["close"]["method"] = json!("ctrl_c_twice")),
        ),
        (
            "report.completed: expected true, got false",
            Box::new(|v| v["completed"] = json!(false)),
        ),
        (
            "report.timed_out: expected false, got true",
            Box::new(|v| v["timed_out"] = json!(true)),
        ),
        (
            "report.partial_preserved: expected false, got true",
            Box::new(|v| v["partial_preserved"] = json!(true)),
        ),
        (
            "report.workspace.trusted_folder_persisted: expected false, got true",
            Box::new(|v| v["workspace"]["trusted_folder_persisted"] = json!(true)),
        ),
        (
            "report.fixture.issue_count: expected 0, got 1",
            Box::new(|v| v["fixture"]["issue_count"] = json!(1)),
        ),
        (
            "report.credentials.github_token_env: expected false, got true",
            Box::new(|v| v["credentials"]["github_token_env"] = json!(true)),
        ),
        (
            "report.network.default_route_present: expected false, got true",
            Box::new(|v| v["network"]["default_route_present"] = json!(true)),
        ),
        (
            "report.tool_grants: expected empty",
            Box::new(|v| v["tool_grants"] = json!(["shell"])),
        ),
    ];
    for (needle, mutate) in cases {
        let mut value = default_value();
        mutate(&mut value);
        let report = analyze(&value, "synthetic.json");
        assert_eq!(report["status"], "invalid", "case {needle}");
        let mismatch_text = report["mismatches"].to_string();
        assert!(
            mismatch_text.contains(needle),
            "case {needle}: got {mismatch_text}"
        );
    }
}

#[test]
fn recomputed_sampled_peaks_and_rs_values_detect_mismatches() {
    let mut peak_pss = default_value();
    peak_pss["peak_pss_kib"] = json!(1);
    let report = analyze(&peak_pss, "synthetic.json");
    assert_eq!(report["status"], "invalid");
    assert!(report["mismatches"]
        .to_string()
        .contains("report.peak_pss_kib (recomputed from rows): expected 2781648, got 1"));
    // The recomputed metric remains the row-derived value.
    assert_eq!(report["metrics"]["peak_pss_kib"], 2781648);

    let mut peak_rss = default_value();
    peak_rss["peak_rss_kib"] = json!(2);
    let report = analyze(&peak_rss, "synthetic.json");
    assert_eq!(report["status"], "invalid");
    assert!(report["mismatches"]
        .to_string()
        .contains("report.peak_rss_kib (recomputed from rows): expected 2888056, got 2"));
    assert_eq!(report["metrics"]["peak_rss_kib"], 2888056);

    let mut last_pss = default_value();
    last_pss["last_turn_pss_kib"] = json!(3);
    let report = analyze(&last_pss, "synthetic.json");
    assert_eq!(report["status"], "invalid");
    assert!(report["mismatches"]
        .to_string()
        .contains("last_turn_pss_kib (recomputed from rows)"));

    // Mutating a row PSS without matching anon/file and reported peak creates
    // a row split mismatch and a peak recomputation mismatch when anon is kept.
    let mut row_pss = default_value();
    row_pss["rows"][300][17] = json!(1_500_000);
    let report = analyze(&row_pss, "synthetic.json");
    assert_eq!(report["status"], "invalid");
    assert!(report["mismatches"]
        .to_string()
        .contains("report.rows[300]: pss_kib 1500000 !="));

    let mut checkpoint = default_value();
    checkpoint["checkpoints"][3]["pss_kib"] = json!(1);
    let report = analyze(&checkpoint, "synthetic.json");
    assert_eq!(report["status"], "invalid");
    assert!(report["mismatches"]
        .to_string()
        .contains("report.checkpoints[3].pss_kib: expected 644511, got 1"));

    let mut drop_anchor = default_value();
    drop_anchor["baseline_memory"]["pss_kib"] = json!(1);
    let report = analyze(&drop_anchor, "synthetic.json");
    assert_eq!(report["status"], "invalid");
    assert!(report["mismatches"]
        .to_string()
        .contains("report.baseline_memory"));
}

#[test]
fn absent_requested_checks_report_incomplete_not_silent_pass() {
    let cases: Vec<MutationCase> = vec![
        (
            "rows",
            Box::new(|v| {
                v.as_object_mut().unwrap().remove("rows");
            }),
        ),
        (
            "provider_request_timeline",
            Box::new(|v| {
                v.as_object_mut()
                    .unwrap()
                    .remove("provider_request_timeline");
            }),
        ),
        (
            "pins",
            Box::new(|v| {
                v.as_object_mut().unwrap().remove("pins");
            }),
        ),
        (
            "peak_pss_kib",
            Box::new(|v| {
                v.as_object_mut().unwrap().remove("peak_pss_kib");
            }),
        ),
        (
            "checkpoints",
            Box::new(|v| {
                v.as_object_mut().unwrap().remove("checkpoints");
            }),
        ),
        (
            "close",
            Box::new(|v| {
                v.as_object_mut().unwrap().remove("close");
            }),
        ),
        (
            "compaction",
            Box::new(|v| {
                v.as_object_mut().unwrap().remove("compaction");
            }),
        ),
        (
            "baseline_memory",
            Box::new(|v| {
                v.as_object_mut().unwrap().remove("baseline_memory");
            }),
        ),
    ];
    for (needle, mutate) in cases {
        let mut value = default_value();
        mutate(&mut value);
        let report = analyze(&value, "synthetic.json");
        assert_eq!(report["status"], "incomplete", "case {needle}");
        assert_eq!(report["complete"], false, "case {needle}");
        assert_eq!(report["valid"], false, "case {needle}");
        assert!(
            report["mismatches"].as_array().unwrap().is_empty(),
            "case {needle}: unexpected mismatches {}",
            report["mismatches"]
        );
        let missing = report["missing_checks"].to_string();
        assert!(
            missing.contains(needle),
            "case {needle}: missing_checks did not identify absent field: {missing}"
        );
        // A single missing field must not be silently reported as valid.
    }
}

#[test]
fn paired_comparison_identifies_same_turn_mismatches() {
    let base = default_value();
    let mut other = base.clone();
    other["rows"][5][9] = json!(other["rows"][5][9].as_u64().unwrap() + 1);
    other["rows"][5][12] = json!(other["rows"][5][12].as_u64().unwrap() + 1);
    let doc = analyze_pair(&base, &other);
    assert_eq!(doc["status"], "invalid");
    assert_eq!(doc["complete"], true);
    assert_eq!(doc["valid"], false);
    assert_eq!(doc["reports"][1]["status"], "invalid");
    let comparison = &doc["comparisons"][0];
    assert_eq!(comparison["matched"]["ok"], false);
    let matched = &comparison["matched"];
    assert_eq!(
        matched["details"]["same_turn_markers_and_bytes_equal"],
        false
    );
    assert_eq!(
        matched["details"]["request_bytes_mismatch_turns"],
        json!([5])
    );
    assert_eq!(
        matched["details"]["response_bytes_mismatch_turns"],
        json!([5])
    );
    let mismatch_text = matched["mismatches"].to_string();
    assert!(mismatch_text.contains("turn 5 request_bytes"));
    assert!(mismatch_text.contains("turn 5 response_bytes"));
    // Paired deltas are still emitted with a descriptive note and no winner.
    assert_eq!(comparison["paired_deltas"]["ok"], true);
    assert_eq!(comparison["wins_claimed"], false);
    assert!(comparison["winner"].is_null());
    assert!(comparison["paired_deltas"]["note"]
        .as_str()
        .unwrap()
        .contains("no win"));
}

#[test]
fn missing_baseline_metrics_make_comparison_incomplete() {
    let base = default_value();
    let mut missing = base.clone();
    missing.as_object_mut().unwrap().remove("rows");
    let doc = analyze_pair(&base, &missing);
    assert_eq!(doc["status"], "incomplete");
    assert_eq!(doc["complete"], false);
    let comparison = &doc["comparisons"][0];
    assert_eq!(comparison["matched"]["ok"], false);
    assert!(!comparison["matched"]["missing"]
        .as_array()
        .unwrap()
        .is_empty());
    assert_eq!(comparison["paired_deltas"]["ok"], false);
    assert!(!comparison["paired_deltas"]["missing"]
        .as_array()
        .unwrap()
        .is_empty());
}

#[test]
fn percentile_and_timestamp_math_is_stable() {
    assert_eq!(percentile_r7(&[], 0.5), None);
    assert_eq!(percentile_r7(&[5.0], 0.95), Some(5.0));
    assert_eq!(percentile_r7(&[1.0, 2.0, 3.0, 4.0], 0.5), Some(2.5));
    let p95 = percentile_r7(&[1.0, 2.0, 3.0, 4.0], 0.95).unwrap();
    assert!((p95 - 3.85).abs() < 1e-9);
}

#[test]
fn sanitization_redacts_paths_tokens_and_env_assignments() {
    let raw = "trace /tmp/opencode/secret /home/user/file /applications/data/x \
               Authorization: Bearer abc.def-123 GH_TOKEN=ghp_xxx HOME=/root/foo \
               unicode café";
    let cleaned = sanitize_text(raw);
    assert_forbidden_absent(&cleaned);
    assert!(!cleaned.contains("abc.def-123"));
    assert!(!cleaned.contains("ghp_xxx"));
    assert!(!cleaned.contains("/root/foo"));
    assert!(cleaned.contains("<path>"));
    assert!(cleaned.contains("<redacted>"));
    assert!(cleaned.contains("<redacted>"));
    assert!(cleaned.contains("café"));

    let mut value = default_value();
    value["failure"] =
        json!("phase /tmp/opencode/private Bearer secret-token HOME=/home/fixture GH_TOKEN=ghp_leak");
    value["arm"] = json!("synthetic /tmp/opencode/arm Bearer tok");
    let report = analyze(&value, "/tmp/opencode/private_report.json");
    let text = serde_json::to_string(&report).unwrap();
    assert_forbidden_absent(&text);
    assert_eq!(report["status"], "invalid");
    assert!(!text.contains("secret-token"));
    assert!(!text.contains("ghp_leak"));
}

#[test]
fn cli_emits_sanitized_json_with_documented_exit_codes() {
    let exe = env!("CARGO_BIN_EXE_ozma-j12-timeline");
    let tmp = Path::new(env!("CARGO_TARGET_TMPDIR"));
    fs::create_dir_all(tmp).unwrap();
    let base_path = tmp.join("base_default.json");
    let bad_path = tmp.join("bad_marker.json");
    let broken_path = tmp.join("broken.json");
    let base_text = default_text();
    fs::write(&base_path, &base_text).unwrap();
    let mut bad = default_value();
    bad["rows"][10][15] = json!("ENDREPLY9999");
    fs::write(&bad_path, serde_json::to_string(&bad).unwrap()).unwrap();
    fs::write(&broken_path, "{ not json").unwrap();

    // Valid base + self comparison: exit 0, sanitized JSON stdout.
    let output = Command::new(exe)
        .arg(&base_path)
        .arg(&base_path)
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(0));
    let text = String::from_utf8(output.stdout).unwrap();
    assert_forbidden_absent(&text);
    let doc: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(doc["status"], "valid");
    assert_eq!(doc["reports"][0]["label"], "base_default.json");
    assert_eq!(doc["reports"][1]["label"], "base_default.json#2");

    // Valid baseline + mismatched comparison: exit 1, mismatch identified.
    let output = Command::new(exe)
        .arg(&base_path)
        .arg(&bad_path)
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
    let text = String::from_utf8(output.stdout).unwrap();
    assert_forbidden_absent(&text);
    let doc: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(doc["status"], "invalid");
    assert_eq!(doc["reports"][1]["status"], "invalid");
    assert!(doc["reports"][1]["mismatches"]
        .to_string()
        .contains("markers: row 10 visible_marker"));
    assert_eq!(doc["comparisons"][0]["matched"]["ok"], false);
    assert_eq!(
        doc["comparisons"][0]["matched"]["details"]["marker_mismatch_turns"],
        json!([10])
    );

    // Malformed JSON: still emits sanitized JSON, exit 2.
    let output = Command::new(exe).arg(&broken_path).output().unwrap();
    assert_eq!(output.status.code(), Some(2));
    let doc: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(doc["status"], "invalid");
    assert!(doc["reports"][0]["mismatches"]
        .to_string()
        .contains("invalid JSON"));

    // Read error: sanitized JSON, exit 2, no host path echoed.
    let missing = tmp.join("does_not_exist.json");
    let output = Command::new(exe).arg(&missing).output().unwrap();
    assert_eq!(output.status.code(), Some(2));
    let text = String::from_utf8(output.stdout).unwrap();
    assert_forbidden_absent(&text);
    let doc: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(doc["status"], "invalid");
    assert!(doc["reports"][0]["mismatches"]
        .to_string()
        .contains("unable to read file"));

    // Usage error without arguments exits 2.
    let output = Command::new(exe).output().unwrap();
    assert_eq!(output.status.code(), Some(2));
    assert!(String::from_utf8(output.stderr).unwrap().contains("usage:"));
}

#[test]
fn analyze_value_rejects_non_object_without_panicking() {
    let report = analyze(&json!([1, 2, 3]), "synthetic.json");
    assert_eq!(report["status"], "invalid");
    assert_eq!(report["complete"], true);
    assert!(report["mismatches"]
        .to_string()
        .contains("expected JSON object"));
}
