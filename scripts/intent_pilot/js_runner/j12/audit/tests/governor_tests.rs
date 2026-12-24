use std::fs;
use std::path::PathBuf;

use ozma_j12_audit::{
    audit_governor_reports, audit_governor_reports_with_runtime_dir, audit_reports,
};
use serde_json::Value;

fn governor_results_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../governor/results")
}

fn load_text(name: &str) -> String {
    fs::read_to_string(governor_results_dir().join(name))
        .unwrap_or_else(|error| panic!("missing governor evidence {name}: {error}"))
}

fn load_values() -> (Value, Value, Value, String, String, String) {
    let default_text = load_text("governor_default.json");
    let adaptive_text = load_text("governor_adaptive.json");
    let summary_text = load_text("governor_summary.json");
    let default = serde_json::from_str(&default_text).unwrap();
    let adaptive = serde_json::from_str(&adaptive_text).unwrap();
    let summary = serde_json::from_str(&summary_text).unwrap();
    (
        default,
        adaptive,
        summary,
        default_text,
        adaptive_text,
        summary_text,
    )
}

fn audit_values(default: &Value, adaptive: &Value, summary: &Value) -> Value {
    audit_governor_reports(
        &serde_json::to_string(default).unwrap(),
        &serde_json::to_string(adaptive).unwrap(),
        &serde_json::to_string(summary).unwrap(),
    )
}

fn audit_with_actual_runtime_dir(default: &Value, adaptive: &Value, summary: &Value) -> Value {
    let runtime_dir = governor_results_dir().join("adaptive_runtime");
    audit_governor_reports_with_runtime_dir(
        &serde_json::to_string(default).unwrap(),
        &serde_json::to_string(adaptive).unwrap(),
        &serde_json::to_string(summary).unwrap(),
        "governor_default.json",
        "governor_adaptive.json",
        "governor_summary.json",
        Some(&runtime_dir),
    )
}

fn assert_governor_rejected(label: &str, default: &Value, adaptive: &Value, summary: &Value) {
    let report = audit_values(default, adaptive, summary);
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

fn assert_governor_rejected_mutation(
    label: &str,
    mutate: impl FnOnce(&mut Value, &mut Value, &mut Value),
) {
    let (mut default, mut adaptive, mut summary, _, _, _) = load_values();
    mutate(&mut default, &mut adaptive, &mut summary);
    assert_governor_rejected(label, &default, &adaptive, &summary);
}

#[test]
fn actual_governor_pair_passes_recomputed_full_gate() {
    let (default, adaptive, summary, default_text, adaptive_text, summary_text) = load_values();
    let report = audit_with_actual_runtime_dir(&default, &adaptive, &summary);

    assert_eq!(report["mode"], "governor");
    assert_eq!(report["valid"], true, "{report}");
    assert_eq!(report["data_complete"], true, "{report}");
    assert_eq!(
        report["validation_errors"],
        serde_json::json!([]),
        "{report}"
    );
    assert_eq!(report["missing_data"], serde_json::json!([]));
    assert_eq!(report["decision"]["status"], "pass", "{report}");
    assert_eq!(report["decision"]["passed"], true);
    assert_eq!(report["decision"]["exploratory"], true);
    assert_eq!(report["decision"]["confirmed"], false);
    assert_eq!(report["decision"]["governor_gate_passed"], true);
    assert_eq!(report["decision"]["workload_turns"], 100);
    assert_eq!(
        report["decision"]["performance_gates"]["peak_pss_reduction_pct"],
        serde_json::json!(26.8387)
    );
    assert_eq!(
        report["decision"]["performance_gates"]["elapsed_overhead_pct"],
        serde_json::json!(5.6926)
    );
    assert_eq!(
        report["metrics"]["peaks_kib"]["default"]["recomputed_from_rows"]["pss_kib"],
        874_818
    );
    assert_eq!(
        report["metrics"]["peaks_kib"]["optimize"]["recomputed_from_rows"]["pss_kib"],
        640_028
    );

    let governor = &report["governor"];
    assert_eq!(governor["summary_input"], "governor_summary.json");
    assert_eq!(governor["summary_snapshot_matches_reports"], true);
    assert_eq!(governor["summary_comparison"]["matches_summary"], true);
    assert_eq!(
        governor["summary_comparison"]["recomputed"]["peak_pss_kib_delta"],
        -234_790
    );
    assert_eq!(
        governor["summary_comparison"]["recomputed"]["elapsed_s_delta"],
        serde_json::json!(5.857)
    );
    assert_eq!(
        governor["summary_comparison"]["recomputed"]["peak_pss_percent_change"],
        serde_json::json!(-26.839)
    );
    assert_eq!(governor["identity"]["matches_expected"], true);
    assert_eq!(governor["frozen_settings"]["matches_expected"], true);
    assert_eq!(governor["frozen_settings"]["high_bytes"], 587_202_560);
    assert_eq!(governor["frozen_settings"]["low_bytes"], 482_344_960);
    assert_eq!(governor["frozen_settings"]["max_duty_ms"], 4_000);
    assert_eq!(governor["frozen_settings"]["cooldown_ms"], 15_000);
    assert_eq!(governor["frozen_settings"]["interval_ms"], 250);
    assert_eq!(governor["gates_match_summary"], true);
    assert_eq!(governor["all_gates_passed"], true);
    assert_eq!(governor["summary_gates_consistent"], true);
    assert_eq!(governor["governor_gate_passed"], true);
    assert_eq!(governor["full_gate_passed"], true);
    for key in [
        "visible_marker_rows_equal",
        "request_response_rows_equal",
        "compaction_observed_equal",
        "both_clean_exit",
        "both_completed",
        "peak_pss_reduction_at_least_25pct",
        "elapsed_increase_at_most_15pct",
        "adaptive_child_coverage",
        "child_high_triggers_positive",
        "all_stats_numeric",
    ] {
        assert_eq!(governor["gates"][key], true, "gate {key}");
    }
    let runtime = &governor["runtime_stats"];
    assert_eq!(runtime["all_values_numeric"], true);
    assert_eq!(runtime["runtime_files_checked"], true);
    assert_eq!(runtime["runtime_files_match"], true);
    assert_eq!(runtime["child_triggers_positive"], true);
    assert_eq!(runtime["no_errors"], true);
    assert_eq!(runtime["exits_inactive"], true);
    assert_eq!(runtime["coverage_recomputed"]["processes_with_stats"], 2);
    assert_eq!(runtime["coverage_recomputed"]["parent_child_pairs"], 1);
    assert_eq!(runtime["coverage_recomputed"]["child_coverage"], 1);
    assert_eq!(runtime["coverage_recomputed"]["child_high_triggers"], 3);
    assert_eq!(runtime["coverage_recomputed"]["child_low_restores"], 3);
    assert_eq!(runtime["coverage_recomputed"]["child_samples"], 399);
    assert_eq!(runtime["coverage_recomputed"]["parent_samples"], 433);
    let processes = runtime["processes"].as_array().unwrap();
    assert_eq!(processes.len(), 2);
    assert_eq!(processes[0]["role"], "loader_parent");
    assert_eq!(processes[1]["role"], "active_app_child");
    for process in processes {
        assert_eq!(process["addon_loaded"], 1);
        assert_eq!(process["mode"], 0);
        assert_eq!(process["enabled"], 0);
        assert_eq!(process["state"], 0);
        assert_eq!(process["sample_errors"], 0);
        assert_eq!(process["apply_failures"], 0);
        assert_eq!(process["load_error"], 0);
        assert_eq!(process["init_error"], 0);
        assert_eq!(process["unsupported_engine"], 0);
        assert_eq!(process["main_thread"], 1);
        assert_eq!(process["worker_thread"], 0);
    }

    // The original strict control path is not weakened or reused for governor reports.
    let control_report = audit_reports(&default_text, &adaptive_text);
    assert_eq!(control_report["mode"], "control");
    assert_eq!(control_report["valid"], false, "{control_report}");
    assert_eq!(control_report["decision"]["status"], "rejected");

    // Governor mode likewise rejects a control report pair.
    let control_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../session/newer/results");
    let control_default =
        fs::read_to_string(control_dir.join("engine24_loader_default.json")).unwrap();
    let control_optimize =
        fs::read_to_string(control_dir.join("engine24_loader_optimize.json")).unwrap();
    let mismatched = audit_governor_reports(&control_default, &control_optimize, &summary_text);
    assert_eq!(mismatched["mode"], "governor");
    assert_eq!(mismatched["valid"], false);
    assert_eq!(mismatched["decision"]["passed"], false);

    let text = serde_json::to_string(&report).unwrap();
    for pattern in ["/tmp/", "/home/", "/applications/", "Bearer ", "HOME="] {
        assert!(
            !text.contains(pattern),
            "sanitized output contained pattern"
        );
    }
}

#[test]
fn governor_stale_or_forged_summary_pairing_is_rejected() {
    assert_governor_rejected_mutation("default snapshot peak stale", |_, _, s| {
        s["default"]["peak_pss_kib"] = serde_json::json!(1);
    });
    assert_governor_rejected_mutation("adaptive snapshot elapsed stale", |_, _, s| {
        s["adaptive"]["elapsed_s"] = serde_json::json!(1.0);
    });
    assert_governor_rejected_mutation("default snapshot counts stale", |_, _, s| {
        s["default"]["counts_distinct"]["provider_request_count"] = serde_json::json!(1);
    });
    assert_governor_rejected_mutation("adaptive snapshot compaction stale", |_, _, s| {
        s["adaptive"]["compaction"]["events"] = serde_json::json!(0);
    });
    assert_governor_rejected_mutation("snapshots swapped", |_, _, s| {
        let default = s["default"].clone();
        let adaptive = s["adaptive"].clone();
        s["default"] = adaptive;
        s["adaptive"] = default;
    });
    assert_governor_rejected_mutation("missing default snapshot", |_, _, s| {
        s.as_object_mut().unwrap().remove("default");
    });
    assert_governor_rejected_mutation("pty exit code nonzero", |_, _, s| {
        s["adaptive"]["pty_engine24_exit_code"] = serde_json::json!(1);
    });
    assert_governor_rejected_mutation("comparison forged", |_, _, s| {
        s["comparison"]["peak_pss_percent_change"] = serde_json::json!(-30.0);
    });
    assert_governor_rejected_mutation("comparison elapsed forged", |_, _, s| {
        s["comparison"]["elapsed_s_delta"] = serde_json::json!(0.0);
    });
    assert_governor_rejected_mutation("report adaptive arm swapped to optimize", |_, a, _| {
        a["arm"] = serde_json::json!("loader_optimize");
    });
    assert_governor_rejected_mutation("report default arm wrong", |d, _, _| {
        d["arm"] = serde_json::json!("loader_optimize");
    });
    assert_governor_rejected_mutation("report adaptive marker tamper", |_, a, _| {
        a["rows"][0][1] = serde_json::json!("CTXMARK_9999");
    });
}

#[test]
fn governor_identity_and_frozen_setting_tampering_is_rejected() {
    assert_governor_rejected_mutation("research mismatch", |_, _, s| {
        s["research"] = serde_json::json!("other research");
    });
    assert_governor_rejected_mutation("sequential order mismatch", |_, _, s| {
        s["sequential_order"] = serde_json::json!(["adaptive", "default"]);
    });
    assert_governor_rejected_mutation("turns frozen mismatch", |_, _, s| {
        s["turns_requested"] = serde_json::json!(60);
    });
    assert_governor_rejected_mutation("lines frozen mismatch", |_, _, s| {
        s["lines_per_response"] = serde_json::json!(3);
    });
    assert_governor_rejected_mutation("prompt tokens frozen mismatch", |_, _, s| {
        s["max_prompt_tokens_env"] = serde_json::json!(999999);
    });
    assert_governor_rejected_mutation("engine version mismatch", |_, _, s| {
        s["engine_runtime_version"] = serde_json::json!("v22.0.0");
    });
    for key in [
        "engine_real_sha256",
        "preload_sha256",
        "wrapper_sha256",
        "addon_sha256",
    ] {
        assert_governor_rejected_mutation("artifact sha mismatch", |_, _, s| {
            s[key] = serde_json::json!(
                "0000000000000000000000000000000000000000000000000000000000000000"
            );
        });
    }
    assert_governor_rejected_mutation("session read only flag", |_, _, s| {
        s["session_newer_pty_engine24_read_only"] = serde_json::json!(0);
    });
    assert_governor_rejected_mutation("child high bytes setting", |_, _, s| {
        s["runtime_stats_adaptive_processes"][1]["high_bytes"] = serde_json::json!(1);
    });
    assert_governor_rejected_mutation("parent low bytes setting", |_, _, s| {
        s["runtime_stats_adaptive_processes"][0]["low_bytes"] = serde_json::json!(1);
    });
    assert_governor_rejected_mutation("child duty setting", |_, _, s| {
        s["runtime_stats_adaptive_processes"][1]["max_duty_ms"] = serde_json::json!(999);
    });
    assert_governor_rejected_mutation("parent cooldown setting", |_, _, s| {
        s["runtime_stats_adaptive_processes"][0]["cooldown_ms"] = serde_json::json!(1);
    });
    assert_governor_rejected_mutation("child interval setting", |_, _, s| {
        s["runtime_stats_adaptive_processes"][1]["interval_ms"] = serde_json::json!(1000);
    });
}

#[test]
fn governor_runtime_errors_and_inactive_exit_semantics_are_rejected() {
    assert_governor_rejected_mutation("child sample errors", |_, _, s| {
        s["runtime_stats_adaptive_processes"][1]["sample_errors"] = serde_json::json!(1);
    });
    assert_governor_rejected_mutation("child apply failures", |_, _, s| {
        s["runtime_stats_adaptive_processes"][1]["apply_failures"] = serde_json::json!(1);
    });
    assert_governor_rejected_mutation("child load error", |_, _, s| {
        s["runtime_stats_adaptive_processes"][1]["load_error"] = serde_json::json!(1);
    });
    assert_governor_rejected_mutation("child init error", |_, _, s| {
        s["runtime_stats_adaptive_processes"][1]["init_error"] = serde_json::json!(1);
    });
    assert_governor_rejected_mutation("child unsupported", |_, _, s| {
        s["runtime_stats_adaptive_processes"][1]["unsupported_engine"] = serde_json::json!(1);
    });
    assert_governor_rejected_mutation("child addon not loaded", |_, _, s| {
        s["runtime_stats_adaptive_processes"][1]["addon_loaded"] = serde_json::json!(0);
    });
    assert_governor_rejected_mutation("child init status bad", |_, _, s| {
        s["runtime_stats_adaptive_processes"][1]["init_status"] = serde_json::json!(0);
    });
    assert_governor_rejected_mutation("child timer refed", |_, _, s| {
        s["runtime_stats_adaptive_processes"][1]["timer_unref"] = serde_json::json!(0);
    });
    assert_governor_rejected_mutation("child worker flag", |_, _, s| {
        s["runtime_stats_adaptive_processes"][1]["worker_thread"] = serde_json::json!(1);
    });
    assert_governor_rejected_mutation("child not main thread", |_, _, s| {
        s["runtime_stats_adaptive_processes"][1]["main_thread"] = serde_json::json!(0);
    });
    assert_governor_rejected_mutation("child manual restore", |_, _, s| {
        s["runtime_stats_adaptive_processes"][1]["manual_restores"] = serde_json::json!(1);
    });
    assert_governor_rejected_mutation("child enabled at exit", |_, _, s| {
        s["runtime_stats_adaptive_processes"][1]["enabled"] = serde_json::json!(1);
    });
    assert_governor_rejected_mutation("child mode active at exit", |_, _, s| {
        s["runtime_stats_adaptive_processes"][1]["mode"] = serde_json::json!(1);
    });
    assert_governor_rejected_mutation("child state active at exit", |_, _, s| {
        s["runtime_stats_adaptive_processes"][1]["state"] = serde_json::json!(1);
    });
    assert_governor_rejected_mutation("parent active at exit", |_, _, s| {
        s["runtime_stats_adaptive_processes"][0]["mode"] = serde_json::json!(1);
    });
    assert_governor_rejected_mutation("child high trigger zero", |_, _, s| {
        s["runtime_stats_adaptive_processes"][1]["high_triggers"] = serde_json::json!(0);
        s["runtime_stats_adaptive_processes"][1]["apply_on_ok"] = serde_json::json!(0);
    });
    assert_governor_rejected_mutation("child low restore accounting", |_, _, s| {
        s["runtime_stats_adaptive_processes"][1]["low_restores"] = serde_json::json!(2);
    });
    assert_governor_rejected_mutation("child apply off accounting", |_, _, s| {
        s["runtime_stats_adaptive_processes"][1]["apply_off_ok"] = serde_json::json!(2);
    });
    assert_governor_rejected_mutation("child last pressure formula", |_, _, s| {
        s["runtime_stats_adaptive_processes"][1]["last_pressure_bytes"] = serde_json::json!(1);
    });
    assert_governor_rejected_mutation("child peak below last", |_, _, s| {
        s["runtime_stats_adaptive_processes"][1]["peak_anon_bytes"] = serde_json::json!(1);
    });
    assert_governor_rejected_mutation("child non numeric extra", |_, _, s| {
        s["runtime_stats_adaptive_processes"][1]["extra"] = serde_json::json!("text");
    });
    assert_governor_rejected_mutation("child sample counter string", |_, _, s| {
        s["runtime_stats_adaptive_processes"][1]["samples"] = serde_json::json!("399");
    });
    assert_governor_rejected_mutation("extra process record", |_, _, s| {
        let clone = s["runtime_stats_adaptive_processes"][0].clone();
        s["runtime_stats_adaptive_processes"]
            .as_array_mut()
            .unwrap()
            .push(clone);
    });
    assert_governor_rejected_mutation("broken parent child ppid", |_, _, s| {
        s["runtime_stats_adaptive_processes"][1]["ppid"] = serde_json::json!(123);
    });
}

#[test]
fn governor_claimed_coverage_gates_and_counters_must_match_recomputation() {
    assert_governor_rejected_mutation("claimed child triggers stale", |_, _, s| {
        s["child_coverage"]["child_high_triggers"] = serde_json::json!(99);
    });
    assert_governor_rejected_mutation("claimed child coverage missing field", |_, _, s| {
        s["child_coverage"]
            .as_object_mut()
            .unwrap()
            .remove("child_samples");
    });
    assert_governor_rejected_mutation("claimed parent samples stale", |_, _, s| {
        s["child_coverage"]["parent_samples"] = serde_json::json!(1);
    });
    assert_governor_rejected_mutation(
        "claimed all numeric false while records numeric",
        |_, _, s| {
            s["child_coverage"]["all_values_numeric"] = serde_json::json!(0);
        },
    );
    assert_governor_rejected_mutation("claimed child mode stale", |_, _, s| {
        s["child_coverage"]["child_mode_at_exit"] = serde_json::json!(1);
    });
    assert_governor_rejected_mutation("gate value forged", |_, _, s| {
        s["gates"]["peak_pss_reduction_at_least_25pct"] = serde_json::json!(0);
    });
    assert_governor_rejected_mutation("gate key missing", |_, _, s| {
        s["gates"]
            .as_object_mut()
            .unwrap()
            .remove("all_stats_numeric");
    });
    assert_governor_rejected_mutation("gate extra key", |_, _, s| {
        s["gates"]["unexpected"] = serde_json::json!(1);
    });
    assert_governor_rejected_mutation("all gates forged true while gate false", |_, _, s| {
        s["gates"]["child_high_triggers_positive"] = serde_json::json!(0);
        s["all_gates_passed"] = serde_json::json!(true);
    });
    assert_governor_rejected_mutation("all gates forged false while gates true", |_, _, s| {
        s["all_gates_passed"] = serde_json::json!(false);
    });
    assert_governor_rejected_mutation("child coverage flag zero in summary", |_, _, s| {
        s["child_coverage"]["child_coverage"] = serde_json::json!(0);
    });
}

#[test]
fn governor_runtime_files_must_match_embedded_counters_when_present() {
    let (default, adaptive, mut summary, _, _, _) = load_values();
    // Consistently forge both the embedded counter and claimed coverage; the
    // sibling adaptive_runtime files still prove the stale/forged pairing.
    summary["runtime_stats_adaptive_processes"][1]["samples"] = serde_json::json!(400);
    summary["child_coverage"]["child_samples"] = serde_json::json!(400);
    let report = audit_with_actual_runtime_dir(&default, &adaptive, &summary);
    assert_eq!(report["valid"], false, "{report}");
    assert_eq!(report["decision"]["passed"], false);
    assert_eq!(report["decision"]["status"], "rejected");
    assert!(report["validation_errors"]
        .as_array()
        .unwrap()
        .iter()
        .any(|item| item.as_str().unwrap() == "governor:runtime_stats_files_mismatch"));
    assert_eq!(
        report["governor"]["runtime_stats"]["runtime_files_checked"],
        true
    );
    assert_eq!(
        report["governor"]["runtime_stats"]["runtime_files_match"],
        false
    );
}

#[test]
fn governor_malformed_summary_and_reports_are_rejected_without_panicking() {
    let report = audit_governor_reports("{", "{}", "[");
    assert_eq!(report["mode"], "governor");
    assert_eq!(report["valid"], false);
    assert_eq!(report["decision"]["status"], "rejected");
    assert_eq!(report["decision"]["passed"], false);

    let (default, adaptive, summary, _, _, _) = load_values();
    let mut missing_summary = summary.clone();
    missing_summary.as_object_mut().unwrap().remove("gates");
    let report = audit_values(&default, &adaptive, &missing_summary);
    assert_eq!(report["valid"], false);
    assert_eq!(report["decision"]["status"], "rejected");

    let mut missing_report = default.clone();
    missing_report.as_object_mut().unwrap().remove("rows");
    let report = audit_values(&missing_report, &adaptive, &summary);
    assert_eq!(report["valid"], false);
    assert_eq!(report["decision"]["passed"], false);
}

#[test]
fn governor_mode_requires_explicit_flag_and_control_path_still_reports_control_mode() {
    let results = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../session/newer/results");
    let default_text = fs::read_to_string(results.join("engine24_loader_default.json")).unwrap();
    let optimize_text = fs::read_to_string(results.join("engine24_loader_optimize.json")).unwrap();
    let report = audit_reports(&default_text, &optimize_text);
    assert_eq!(report["mode"], "control");
    assert_eq!(report["valid"], true, "{report}");
    assert_eq!(report["decision"]["status"], "fail");
    assert_eq!(
        report["decision"]["governor_gate_passed"],
        serde_json::json!(null)
    );
    assert_eq!(report["governor"], serde_json::json!(null));
}
