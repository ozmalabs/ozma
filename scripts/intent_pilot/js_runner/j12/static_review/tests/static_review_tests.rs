use std::fs;
use std::path::PathBuf;

use ozma_j12_static_review::{validate_reports, validate_reports_named};
use serde_json::{json, Value};

const FILES: [&str; 4] = [
    "alternate_pair1_default.json",
    "alternate_pair1_selected.json",
    "alternate_pair2_default.json",
    "alternate_pair2_selected.json",
];

fn results_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../policy/alternate/results")
}

fn load_texts() -> Vec<String> {
    FILES
        .iter()
        .map(|name| {
            fs::read_to_string(results_dir().join(name))
                .unwrap_or_else(|error| panic!("missing evidence {name}: {error}"))
        })
        .collect()
}

fn load_values() -> Vec<Value> {
    load_texts()
        .iter()
        .map(|text| serde_json::from_str(text).unwrap())
        .collect()
}

fn audit_values(values: &[Value]) -> Value {
    let texts: Vec<String> = values
        .iter()
        .map(|value| serde_json::to_string(value).unwrap())
        .collect();
    validate_reports(&texts)
}

fn audit_named(values: &[Value]) -> Value {
    let inputs: Vec<(String, String)> = FILES
        .iter()
        .zip(values.iter())
        .map(|(name, value)| (name.to_string(), serde_json::to_string(value).unwrap()))
        .collect();
    validate_reports_named(&inputs)
}

fn run_mut<'a>(values: &'a mut [Value], pair: &str, role: &str) -> &'a mut Value {
    let index = values
        .iter()
        .position(|value| value["pair_id"] == pair && value["role"] == role)
        .expect("run present");
    &mut values[index]
}

fn assert_rejected_mutation(label: &str, mutate: impl FnOnce(&mut Vec<Value>)) {
    let mut values = load_values();
    mutate(&mut values);
    let report = audit_values(&values);
    assert_eq!(
        report["valid"], false,
        "{label}: expected invalid: {report}"
    );
    assert_eq!(report["decision"]["status"], "rejected", "{label}");
    assert_eq!(report["decision"]["passed"], false, "{label}");
    assert!(
        !report["validation_errors"].as_array().unwrap().is_empty(),
        "{label}: expected validation errors"
    );
}

fn assert_unavailable_mutation(
    label: &str,
    mutate: impl FnOnce(&mut Vec<Value>),
    expected_code_substring: &str,
) {
    let mut values = load_values();
    mutate(&mut values);
    let report = audit_values(&values);
    assert_eq!(
        report["valid"], true,
        "{label}: unavailable should not be structural error: {report}"
    );
    assert_eq!(report["data_complete"], false, "{label}");
    assert_eq!(report["decision"]["status"], "incomplete", "{label}");
    assert_eq!(report["decision"]["passed"], false, "{label}");
    assert_eq!(report["validation_errors"], json!([]), "{label}");
    let unavailable = report["unavailable_evidence"].as_array().unwrap();
    assert!(
        unavailable
            .iter()
            .any(|item| item.as_str().unwrap().contains(expected_code_substring)),
        "{label}: missing expected unavailable code, got {unavailable:?}"
    );
}

fn assert_observed_absence_mutation(
    label: &str,
    mutate: impl FnOnce(&mut Vec<Value>),
    expected_code_substring: &str,
) {
    let mut values = load_values();
    mutate(&mut values);
    let report = audit_values(&values);
    assert_eq!(report["valid"], false, "{label}: {report}");
    assert_eq!(report["decision"]["status"], "rejected", "{label}");
    assert_eq!(report["decision"]["passed"], false);
    let absent = report["observed_absence"].as_array().unwrap();
    assert!(
        absent
            .iter()
            .any(|item| item.as_str().unwrap().contains(expected_code_substring)),
        "{label}: missing observed absence code, got {absent:?}"
    );
}

#[test]
fn actual_alternate_evidence_passes_median_targets_with_pair1_latency_exception() {
    let values = load_values();
    let report = audit_named(&values);
    assert_eq!(report["mode"], "static_review");
    assert_eq!(report["valid"], true, "{report}");
    assert_eq!(report["data_complete"], true, "{report}");
    assert_eq!(report["validation_errors"], json!([]), "{report}");
    assert_eq!(report["unavailable_evidence"], json!([]));
    assert_eq!(report["observed_absence"], json!([]));
    assert_eq!(report["decision"]["status"], "pass", "{report}");
    assert_eq!(report["decision"]["passed"], true);
    assert_eq!(report["decision"]["exploratory"], true);
    assert_eq!(report["decision"]["confirmed"], false);
    assert_eq!(report["decision"]["median_targets_met"], true);
    assert_eq!(report["decision"]["memory_target_met"], true);
    assert_eq!(report["decision"]["latency_cap_met"], true);
    assert_eq!(
        report["decision"]["all_individual_pairs_meet_targets"],
        false
    );
    assert_eq!(
        report["decision"]["individual_target_failures"],
        json!(["pair1:latency_cap_not_met"])
    );
    assert_eq!(
        report["decision"]["label"],
        "exploratory_post_screen_independent_of_primary_failed_selection"
    );
    assert_eq!(
        report["median_comparison"]["median_peak_pss_ratio"],
        0.599549
    );
    assert_eq!(
        report["median_comparison"]["median_peak_pss_reduction_fraction"],
        0.400451
    );
    assert_eq!(
        report["median_comparison"]["median_elapsed_ratio"],
        1.128048
    );
    assert_eq!(
        report["median_comparison"]["median_added_elapsed_fraction"],
        0.128048
    );
    assert_eq!(
        report["paired_medians"]["paired_peak_pss_ratio_median"],
        0.599731
    );
    assert_eq!(
        report["paired_medians"]["paired_added_elapsed_fraction_median"],
        0.128224
    );

    let arms = &report["arm_medians"];
    assert_eq!(arms["default"]["run_count"], 2);
    assert_eq!(arms["selected"]["run_count"], 2);
    assert_eq!(arms["default"]["peak_pss_kib_median"], 888266.5);
    assert_eq!(arms["selected"]["peak_pss_kib_median"], 532559.0);
    assert_eq!(arms["default"]["elapsed_s_median"], 102.9065);
    assert_eq!(arms["selected"]["elapsed_s_median"], 116.0835);

    let pairs = report["pair_outcomes"].as_array().unwrap();
    assert_eq!(pairs.len(), 2);
    assert_eq!(pairs[0]["pair_id"], "pair1");
    assert_eq!(pairs[0]["expected_order"], json!(["default", "selected"]));
    assert_eq!(pairs[0]["order_matches"], true);
    assert_eq!(pairs[0]["peak_pss_ratio"], 0.583611);
    assert_eq!(pairs[0]["memory_reduction_fraction"], 0.416389);
    assert_eq!(pairs[0]["memory_target_met"], true);
    assert_eq!(pairs[0]["elapsed_ratio"], 1.160609);
    assert_eq!(pairs[0]["added_elapsed_fraction"], 0.160609);
    assert_eq!(pairs[0]["latency_cap_met"], false);
    assert_eq!(pairs[0]["both_targets_met"], false);
    assert_eq!(
        pairs[0]["outcome"],
        "meets_memory_target_misses_latency_cap"
    );
    assert_eq!(pairs[1]["pair_id"], "pair2");
    assert_eq!(pairs[1]["expected_order"], json!(["selected", "default"]));
    assert_eq!(pairs[1]["order_matches"], true);
    assert_eq!(pairs[1]["peak_pss_ratio"], 0.61585);
    assert_eq!(pairs[1]["memory_reduction_fraction"], 0.38415);
    assert_eq!(pairs[1]["elapsed_ratio"], 1.095839);
    assert_eq!(pairs[1]["added_elapsed_fraction"], 0.095839);
    assert_eq!(pairs[1]["latency_cap_met"], true);
    assert_eq!(pairs[1]["both_targets_met"], true);
    assert_eq!(pairs[1]["outcome"], "meets_both_targets");

    for key in [
        "same_turn_markers_and_lengths_identical",
        "same_turn_request_response_accounting_identical",
        "counts_distinct_identical",
        "request_response_evidence_identical",
        "compaction_accounting_identical",
        "extra_provider_request_turns_identical",
    ] {
        assert_eq!(report["cross_run"][key], true, "cross_run {key}");
    }
    let runs = report["runs"].as_array().unwrap();
    assert_eq!(runs.len(), 4);
    for run in runs {
        assert_eq!(run["turns_requested"], 100);
        assert_eq!(run["turns_completed"], 100);
        assert_eq!(run["rows_count"], 100);
        assert_eq!(run["markers_ok"], true);
        assert_eq!(run["accounting_ok"], true);
        assert_eq!(run["compaction_observed"], true);
        assert_eq!(run["completion_checks_ok"], true);
        assert_eq!(run["close_clean"], true);
        assert_eq!(run["exit_status"], 0);
        assert_eq!(run["reported_peak_pss_kib"], run["recomputed_peak_pss_kib"]);
        assert_eq!(run["reported_peak_rss_kib"], run["recomputed_peak_rss_kib"]);
        assert_eq!(
            run["reported_last_turn_pss_kib"],
            run["recomputed_last_turn_pss_kib"]
        );
        assert_eq!(run["child_inheritance_status"], "verified");
        assert_eq!(run["fixed_flags_status"], "verified");
        assert_eq!(run["host_load_status"], "verified");
    }
    for key in [
        "pair1_default",
        "pair1_selected",
        "pair2_default",
        "pair2_selected",
    ] {
        assert_eq!(
            report["evidence"]["child_inheritance"][key]["status"],
            "verified"
        );
        assert_eq!(report["evidence"]["fixed_flags"][key]["status"], "verified");
        assert_eq!(report["evidence"]["fixed_flags"][key]["verified"], true);
        assert_eq!(report["evidence"]["fixed_flags"][key]["unavailable"], false);
        assert_eq!(
            report["evidence"]["fixed_flags"][key]["observed_absence"],
            false
        );
    }
    assert_eq!(
        report["evidence"]["fixed_flags"]["pair1_selected"]["node_options"],
        json!(["--heap-growing-percent=50", "--max-semi-space-size=8"])
    );
    assert_eq!(
        report["evidence"]["fixed_flags"]["pair1_default"]["node_options"],
        json!([])
    );
    assert_eq!(
        report["evidence"]["fixed_flags"]["pair1_selected"]["forced_full_gc_flags"],
        json!([])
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
fn input_order_is_independent_and_duplicates_or_missing_runs_are_rejected() {
    let values = load_values();
    let mut reversed = values.clone();
    reversed.reverse();
    let report = audit_values(&reversed);
    assert_eq!(report["valid"], true, "{report}");
    assert_eq!(report["decision"]["status"], "pass");

    let mut duplicate = values.clone();
    duplicate[1] = duplicate[0].clone();
    let report = audit_values(&duplicate);
    assert_eq!(report["valid"], false);
    assert_eq!(report["decision"]["status"], "rejected");

    let report = audit_values(&values[..3]);
    assert_eq!(report["valid"], false);
    assert_eq!(report["decision"]["status"], "rejected");

    let mut wrong_key = values.clone();
    wrong_key[0]["pair_id"] = json!("pair3");
    let report = audit_values(&wrong_key);
    assert_eq!(report["valid"], false);
    assert_eq!(report["decision"]["status"], "rejected");
}

#[test]
fn markers_turns_lengths_sequence_and_cross_arm_accounting_tampering_is_rejected() {
    assert_rejected_mutation("request marker tamper", |values| {
        run_mut(values, "pair1", "selected")["rows"][1][1] = json!("CTXMARK_9999");
    });
    assert_rejected_mutation("response marker tamper", |values| {
        run_mut(values, "pair2", "default")["rows"][2][6] = json!("ENDREPLY9999");
    });
    assert_rejected_mutation("visible marker tamper", |values| {
        run_mut(values, "pair2", "selected")["rows"][1][9] = json!("ENDREPLY7777");
    });
    assert_rejected_mutation("row length tamper", |values| {
        run_mut(values, "pair1", "default")["rows"][1]
            .as_array_mut()
            .unwrap()
            .pop();
    });
    assert_rejected_mutation("row count tamper", |values| {
        run_mut(values, "pair1", "default")["rows"]
            .as_array_mut()
            .unwrap()
            .pop();
    });
    assert_rejected_mutation("turns count tamper", |values| {
        run_mut(values, "pair1", "selected")["turns_completed"] = json!(99);
    });
    assert_rejected_mutation("turn sequence tamper", |values| {
        run_mut(values, "pair2", "default")["rows"][4][0] = json!(9);
    });
    assert_rejected_mutation("row_fields tamper", |values| {
        run_mut(values, "pair2", "default")["row_fields"][0] = json!("bad");
    });
    assert_rejected_mutation("cross arm request bytes mismatch", |values| {
        run_mut(values, "pair1", "default")["rows"][3][5] = json!(1);
    });
    assert_rejected_mutation("cross arm response bytes mismatch", |values| {
        run_mut(values, "pair2", "selected")["rows"][3][7] = json!(1);
    });
    assert_rejected_mutation("marker tamper at turn 5", |values| {
        let value = run_mut(values, "pair1", "default");
        value["rows"][5][9] = json!("ENDREPLY9999");
        value["rows"][5][6] = json!("ENDREPLY9999");
    });
    assert_rejected_mutation("counts tamper", |values| {
        run_mut(values, "pair1", "selected")["counts_distinct"]["provider_request_count"] =
            json!(999);
    });
    assert_rejected_mutation("evidence tamper", |values| {
        run_mut(values, "pair2", "default")["request_response_evidence"]
            ["extra_provider_requests"] = json!(0);
    });
    assert_rejected_mutation("extra turns tamper", |values| {
        run_mut(values, "pair2", "selected")["extra_provider_request_turns"] = json!([]);
    });
    assert_rejected_mutation("compaction event count tamper", |values| {
        run_mut(values, "pair1", "default")["compaction"]["event_counts"]
            .as_object_mut()
            .unwrap()
            .remove("session.compaction_complete");
    });
    assert_rejected_mutation("compaction drop tamper", |values| {
        run_mut(values, "pair2", "selected")["compaction"]["request_bytes_drop_events"] = json!([]);
    });
    assert_rejected_mutation("compaction observed false", |values| {
        run_mut(values, "pair1", "selected")["compaction"]["observed"] = json!(false);
    });
    assert_rejected_mutation("missing marker observed", |values| {
        run_mut(values, "pair2", "default")["missing_markers"] = json!(["ENDREPLY0001"]);
    });
    assert_rejected_mutation("unclean exit", |values| {
        run_mut(values, "pair1", "default")["close"]["clean"] = json!(false);
    });
    assert_rejected_mutation("nonzero exit", |values| {
        run_mut(values, "pair1", "selected")["close"]["exit_status"] = json!(1);
    });
    assert_rejected_mutation("timeout observed", |values| {
        run_mut(values, "pair2", "selected")["timed_out"] = json!(true);
    });
    assert_rejected_mutation("partial result", |values| {
        run_mut(values, "pair1", "default")["partial_preserved"] = json!(true);
    });
    assert_rejected_mutation("credential contamination", |values| {
        run_mut(values, "pair1", "default")["credentials"]["github_token_env"] = json!(true);
    });
    assert_rejected_mutation("tool grant present", |values| {
        run_mut(values, "pair2", "default")["tool_grants"] = json!(["shell"]);
    });
    assert_rejected_mutation("non-loopback namespace", |values| {
        run_mut(values, "pair1", "selected")["network"]["interfaces"] = json!(["lo", "eth0"]);
    });
    assert_rejected_mutation("external connect allowed", |values| {
        run_mut(values, "pair2", "selected")["network"]["external_connect"] = json!("allowed");
    });
    assert_rejected_mutation("workspace not cleaned", |values| {
        run_mut(values, "pair1", "default")["workspace"]["disposable_cleaned"] = json!(false);
    });
    assert_rejected_mutation("trusted folder persisted", |values| {
        run_mut(values, "pair2", "default")["workspace"]["trusted_folder_persisted"] = json!(true);
    });
}

#[test]
fn recomputed_peak_tampering_is_rejected_and_target_failures_do_not_false_pass() {
    assert_rejected_mutation("reported peak pss tamper", |values| {
        run_mut(values, "pair1", "selected")["peak_pss_kib"] = json!(1);
    });
    assert_rejected_mutation("reported peak rss tamper", |values| {
        run_mut(values, "pair2", "default")["peak_rss_kib"] = json!(1);
    });
    assert_rejected_mutation("reported last pss tamper", |values| {
        run_mut(values, "pair1", "default")["last_turn_pss_kib"] = json!(1);
    });
    assert_rejected_mutation("row pss components tamper", |values| {
        run_mut(values, "pair2", "selected")["rows"][2][11] = json!(999999);
    });

    // Slow both selected arms above the median 15% elapsed cap.
    let mut values = load_values();
    run_mut(&mut values, "pair1", "selected")["elapsed_s"] = json!(130.0);
    run_mut(&mut values, "pair2", "selected")["elapsed_s"] = json!(130.0);
    let report = audit_values(&values);
    assert_eq!(report["valid"], true, "{report}");
    assert_eq!(report["data_complete"], true, "{report}");
    assert_eq!(report["decision"]["status"], "fail");
    assert_eq!(report["decision"]["passed"], false);
    assert_eq!(report["decision"]["latency_cap_met"], false);
    assert_eq!(report["decision"]["median_targets_met"], false);
    assert_eq!(
        report["decision"]["individual_target_failures"],
        json!(["pair1:latency_cap_not_met", "pair2:latency_cap_not_met"])
    );
    assert!(report["decision"]["reasons"]
        .as_array()
        .unwrap()
        .iter()
        .any(|item| item == "median_added_elapsed_above_cap"));

    // Raise both selected memories enough that the median reduction misses 25%.
    let mut values = load_values();
    for (pair, role) in [("pair1", "selected"), ("pair2", "selected")] {
        let run = run_mut(&mut values, pair, role);
        for row in run["rows"].as_array_mut().unwrap() {
            row[12] = json!(900_000);
            row[13] = json!(1000);
            row[11] = json!(901_000);
            row[14] = json!(902_000);
        }
        run["peak_pss_kib"] = json!(901_000);
        run["peak_rss_kib"] = json!(902_000);
        run["last_turn_pss_kib"] = json!(901_000);
    }
    let report = audit_values(&values);
    assert_eq!(report["valid"], true, "{report}");
    assert_eq!(report["data_complete"], true, "{report}");
    assert_eq!(report["decision"]["status"], "fail");
    assert_eq!(report["decision"]["passed"], false);
    assert_eq!(report["decision"]["memory_target_met"], false);
    assert_eq!(report["decision"]["median_targets_met"], false);
    assert!(report["decision"]["reasons"]
        .as_array()
        .unwrap()
        .iter()
        .any(|item| item == "median_peak_pss_reduction_below_target"));
}

#[test]
fn child_inheritance_and_fixed_flags_observed_absence_is_rejected() {
    assert_observed_absence_mutation(
        "app child not seen",
        |values| {
            run_mut(values, "pair1", "selected")["process_evidence"]["app_child_seen"] =
                json!(false);
        },
        "process_app_child_seen_false",
    );
    assert_observed_absence_mutation(
        "loader not seen",
        |values| {
            run_mut(values, "pair2", "default")["process_evidence"]["loader_seen"] = json!(false);
        },
        "process_loader_seen_false",
    );
    assert_observed_absence_mutation(
        "app child has options false",
        |values| {
            run_mut(values, "pair2", "selected")["process_evidence"]["app_child_has_options"] =
                json!(false);
        },
        "process_app_child_has_options_false",
    );
    assert_observed_absence_mutation(
        "selected app child option missing",
        |values| {
            let options = run_mut(values, "pair1", "selected")["process_evidence"]["entries"][1]
                ["node_options_present"]
                .as_array_mut()
                .unwrap();
            options.retain(|item| item != "--max-semi-space-size=8");
        },
        "missing_expected_option",
    );
    assert_observed_absence_mutation(
        "process entry index.js absent",
        |values| {
            run_mut(values, "pair1", "default")["process_evidence"]["entries"]
                .as_array_mut()
                .unwrap()
                .retain(|entry| entry["script_basename"] != "index.js");
        },
        "process_entry_absent",
    );
    assert_observed_absence_mutation(
        "all expected options present false",
        |values| {
            run_mut(values, "pair2", "selected")["process_evidence"]["entries"][0]
                ["all_expected_options_present"] = json!(false);
        },
        "all_expected_options_present_false",
    );
    assert_observed_absence_mutation(
        "child inheritance completion check false",
        |values| {
            run_mut(values, "pair1", "selected")["completion_checks"]["checks"]
                ["child_inheritance"] = json!(false);
        },
        "completion_check_child_inheritance_observed_false",
    );
    assert_observed_absence_mutation(
        "selected fixed node options absent",
        |values| {
            run_mut(values, "pair2", "selected")["node_options"] = json!([]);
        },
        "node_options_missing_expected",
    );
    assert_observed_absence_mutation(
        "selected process entries empty",
        |values| {
            run_mut(values, "pair1", "selected")["process_evidence"]["entries"] = json!([]);
            run_mut(values, "pair1", "selected")["process_evidence"]["process_count"] = json!(0);
        },
        "process_entries_empty",
    );
    assert_rejected_mutation("default unexpected node options", |values| {
        run_mut(values, "pair1", "default")["node_options"] = json!(["--optimize-for-size"]);
    });
    assert_rejected_mutation("selected process expected options mismatch", |values| {
        run_mut(values, "pair1", "selected")["process_evidence"]["expected_node_options"] =
            json!([]);
    });
    assert_rejected_mutation("forced full gc flag present", |values| {
        run_mut(values, "pair1", "selected")["forced_full_gc_flags"] = json!(["--expose-gc"]);
    });
    assert_rejected_mutation("forbidden node option present", |values| {
        run_mut(values, "pair2", "selected")["node_options"]
            .as_array_mut()
            .unwrap()
            .push(json!("--expose-gc"));
    });
    assert_rejected_mutation("no_forced_full_gc false", |values| {
        run_mut(values, "pair2", "default")["no_forced_full_gc"] = json!(false);
    });
    assert_rejected_mutation("completion no forced gc false", |values| {
        run_mut(values, "pair1", "selected")["completion_checks"]["checks"]["no_forced_full_gc"] =
            json!(false);
    });
    assert_rejected_mutation("process count mismatch", |values| {
        run_mut(values, "pair2", "selected")["process_evidence"]["process_count"] = json!(3);
    });
    assert_rejected_mutation("wrong script basename", |values| {
        run_mut(values, "pair1", "default")["process_evidence"]["entries"][0]["script_basename"] =
            json!("other.js");
    });
    assert_rejected_mutation("wrong exe basename", |values| {
        run_mut(values, "pair1", "selected")["process_evidence"]["entries"][0]["exe_basename"] =
            json!("node");
    });
}

#[test]
fn fixed_identity_settings_and_host_load_tampering_is_rejected() {
    assert_rejected_mutation("criteria hash mismatch", |values| {
        run_mut(values, "pair1", "default")["criteria_sha256"] = json!("bad");
    });
    assert_rejected_mutation("parent criteria hash mismatch", |values| {
        run_mut(values, "pair1", "selected")["parent_criteria_sha256"] = json!("bad");
    });
    assert_rejected_mutation("plan hash mismatch", |values| {
        run_mut(values, "pair2", "default")["followup_plan_sha256"] = json!("bad");
    });
    assert_rejected_mutation("label mismatch", |values| {
        run_mut(values, "pair2", "selected")["label"] = json!("other");
    });
    assert_rejected_mutation("phase mismatch", |values| {
        run_mut(values, "pair1", "default")["phase"] = json!("screening");
    });
    assert_rejected_mutation("candidate mismatch", |values| {
        run_mut(values, "pair1", "selected")["candidate"] = json!("default");
    });
    assert_rejected_mutation("run id mismatch", |values| {
        run_mut(values, "pair1", "selected")["run_id"] = json!("wrong");
    });
    assert_rejected_mutation("order position mismatch", |values| {
        run_mut(values, "pair2", "selected")["order_position"] = json!(2);
    });
    assert_rejected_mutation("lines mismatch", |values| {
        run_mut(values, "pair1", "default")["lines_per_response"] = json!(3);
    });
    assert_rejected_mutation("prompt ceiling mismatch", |values| {
        run_mut(values, "pair1", "default")["max_prompt_tokens_env"] = json!(2000000);
    });
    assert_rejected_mutation("engine version mismatch", |values| {
        run_mut(values, "pair2", "default")["engine_runtime_version"] = json!("v22.0.0");
    });
    assert_rejected_mutation("copilot version mismatch", |values| {
        run_mut(values, "pair2", "selected")["copilot_version"] = json!("1.0.64");
    });
    assert_rejected_mutation("exploratory flag false", |values| {
        run_mut(values, "pair1", "default")["exploratory_post_screen"] = json!(false);
    });
    assert_rejected_mutation("followup independent false", |values| {
        run_mut(values, "pair1", "selected")["followup_independent"] = json!(false);
    });
    assert_rejected_mutation("primary result preserved false", |values| {
        run_mut(values, "pair2", "default")["primary_result_preserved"] = json!(false);
    });
    assert_rejected_mutation("host load delta mismatch", |values| {
        run_mut(values, "pair1", "selected")["host_load"]["load1_delta"] = json!(99.0);
    });
    assert_rejected_mutation("host load missing numeric", |values| {
        run_mut(values, "pair2", "default")["host_load"]["start"]["load1"] = json!("high");
    });
}

#[test]
fn unavailable_evidence_is_distinguished_from_observed_absence() {
    assert_unavailable_mutation(
        "process evidence missing",
        |values| {
            run_mut(values, "pair1", "selected")
                .as_object_mut()
                .unwrap()
                .remove("process_evidence");
        },
        "process_evidence_unavailable",
    );
    assert_unavailable_mutation(
        "process evidence null",
        |values| {
            run_mut(values, "pair2", "selected")["process_evidence"] = json!(null);
        },
        "process_evidence_unavailable",
    );
    assert_unavailable_mutation(
        "forced gc flags unavailable",
        |values| {
            run_mut(values, "pair1", "default")
                .as_object_mut()
                .unwrap()
                .remove("forced_full_gc_flags");
        },
        "forced_full_gc_flags_unavailable",
    );
    assert_unavailable_mutation(
        "host load unavailable",
        |values| {
            run_mut(values, "pair2", "default")
                .as_object_mut()
                .unwrap()
                .remove("host_load");
        },
        "host_load_unavailable",
    );
    assert_unavailable_mutation(
        "child inheritance completion evidence unavailable",
        |values| {
            run_mut(values, "pair1", "selected")["completion_checks"]["checks"]
                .as_object_mut()
                .unwrap()
                .remove("child_inheritance");
        },
        "completion_check_child_inheritance_unavailable",
    );
    assert_unavailable_mutation(
        "node options unavailable",
        |values| {
            run_mut(values, "pair2", "selected")
                .as_object_mut()
                .unwrap()
                .remove("node_options");
        },
        "node_options_unavailable",
    );
    assert_unavailable_mutation(
        "process entries unavailable",
        |values| {
            run_mut(values, "pair1", "default")["process_evidence"]
                .as_object_mut()
                .unwrap()
                .remove("entries");
        },
        "process_entries_unavailable",
    );

    // Explicit false/missing required child evidence is observed absence, not
    // merely unavailable metadata.
    let mut values = load_values();
    run_mut(&mut values, "pair1", "selected")["process_evidence"]["app_child_seen"] = json!(false);
    let report = audit_values(&values);
    assert_eq!(report["decision"]["status"], "rejected");
    assert_eq!(report["unavailable_evidence"], json!([]));
    assert!(!report["observed_absence"].as_array().unwrap().is_empty());
    assert!(report["observed_absence"]
        .as_array()
        .unwrap()
        .iter()
        .any(|item| item == "pair1_selected:process_app_child_seen_false"));
}

#[test]
fn malformed_inputs_sensitive_content_and_checkpoints_missing_are_handled() {
    let report = validate_reports(&["{".to_string(), "[]".to_string()]);
    assert_eq!(report["valid"], false);
    assert_eq!(report["decision"]["status"], "rejected");
    assert_eq!(report["decision"]["passed"], false);

    let mut texts = load_texts();
    texts[0] = "{".to_string();
    let report = validate_reports(&texts);
    assert_eq!(report["valid"], false);
    assert_eq!(report["decision"]["status"], "rejected");

    assert_rejected_mutation("sensitive path content", |values| {
        run_mut(values, "pair1", "default")["provider"] = json!("loopback BYOK /tmp/leak");
    });

    let mut values = load_values();
    run_mut(&mut values, "pair1", "default")
        .as_object_mut()
        .unwrap()
        .remove("rows");
    let report = audit_values(&values);
    assert_eq!(report["valid"], false);
    assert_eq!(report["decision"]["status"], "rejected");

    assert_unavailable_mutation(
        "checkpoints unavailable",
        |values| {
            run_mut(values, "pair2", "selected")
                .as_object_mut()
                .unwrap()
                .remove("checkpoints");
        },
        "checkpoints_unavailable",
    );

    let values = load_values();
    let inputs: Vec<(String, String)> = FILES
        .iter()
        .zip(values.iter())
        .map(|(name, value)| {
            (
                format!("/home/private/{name}"),
                serde_json::to_string(value).unwrap(),
            )
        })
        .collect();
    let report = validate_reports_named(&inputs);
    assert_eq!(report["decision"]["status"], "pass", "{report}");
    let text = serde_json::to_string(&report).unwrap();
    for pattern in ["/tmp/", "/home/", "/applications/", "Bearer ", "HOME="] {
        assert!(!text.contains(pattern), "output leaked input path");
    }
}
