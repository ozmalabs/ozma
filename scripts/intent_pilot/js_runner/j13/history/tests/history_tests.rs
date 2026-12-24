use std::fs;
use std::path::PathBuf;

use ozma_j13_history::{analyze_reports_named, standard_report_keys};
use serde_json::{json, Value};

const RELATIVE_PATHS: [(&str, &str); 6] = [
    (
        "sustained_default",
        "sustained/results/sustained_default.json",
    ),
    (
        "sustained_optimize_for_size",
        "sustained/results/sustained_optimize_for_size.json",
    ),
    (
        "long_static_hgp50_mss8",
        "long_static/results/long_static_hgp50_mss8.json",
    ),
    (
        "long_governor_adaptive",
        "long_governor/results/long_governor_adaptive.json",
    ),
    (
        "confirmation_default",
        "confirmation/results/confirmation_default.json",
    ),
    (
        "confirmation_hgp50_mss8",
        "confirmation/results/confirmation_hgp50_mss8.json",
    ),
];

fn j12_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../j12")
}

fn load_texts() -> Vec<(String, String)> {
    RELATIVE_PATHS
        .iter()
        .map(|(key, relative)| {
            let path = j12_root().join(relative);
            let text = fs::read_to_string(&path)
                .unwrap_or_else(|error| panic!("missing {key} at relative archive path: {error}"));
            ((*key).to_string(), text)
        })
        .collect()
}

fn load_values() -> Vec<(String, Value)> {
    load_texts()
        .iter()
        .map(|(key, text)| {
            (
                key.clone(),
                serde_json::from_str(text).expect("valid archived JSON"),
            )
        })
        .collect()
}

fn analyze_values(values: &[(String, Value)]) -> Value {
    let inputs: Vec<(String, String)> = values
        .iter()
        .map(|(key, value)| (key.clone(), serde_json::to_string(value).unwrap()))
        .collect();
    analyze_reports_named(&inputs)
}

fn value_mut<'a>(values: &'a mut [(String, Value)], key: &str) -> &'a mut Value {
    &mut values
        .iter_mut()
        .find(|(name, _)| name == key)
        .unwrap_or_else(|| panic!("missing key {key}"))
        .1
}

fn assert_rejected_mutation(label: &str, mutate: impl FnOnce(&mut Vec<(String, Value)>)) {
    let mut values = load_values();
    mutate(&mut values);
    let report = analyze_values(&values);
    assert_eq!(
        report["valid"], false,
        "{label}: expected rejected: {report}"
    );
    assert_eq!(report["status"], "rejected", "{label}");
    assert!(
        !report["validation_errors"].as_array().unwrap().is_empty(),
        "{label}: expected validation errors"
    );
}

#[test]
fn archived_six_arms_reconstruct_drop_sequence_and_divergence() {
    let inputs = load_texts();
    let report = analyze_reports_named(&inputs);
    assert_eq!(report["valid"], true, "{report}");
    assert_eq!(report["status"], "analyzed");
    assert_eq!(report["validation_errors"], json!([]));
    assert_eq!(report["mode"], "step1_length_only_drop_reconstruction");
    let token_rule = &report["fixture_token_rule"];
    assert_eq!(token_rule["bytes_per_token_divisor"], 4);
    assert_eq!(token_rule["request_floor_bytes"], 56_513);
    assert_eq!(token_rule["request_floor_fixture_input_tokens"], 14_128);
    assert_eq!(token_rule["response_floor_bytes"], 50_056);
    assert_eq!(token_rule["response_floor_fixture_output_tokens"], 12_514);
    assert_eq!(
        token_rule["majority_recorded_per_turn_fixture_input_tokens_total"],
        571_382_980
    );
    assert_eq!(
        token_rule
            ["discordant_confirmation_hgp50_mss8_recorded_per_turn_fixture_input_tokens_total"],
        571_369_193
    );
    assert_eq!(
        token_rule["total_fixture_input_token_difference_discordant_minus_majority"],
        -13_787
    );
    assert_eq!(
        token_rule["majority_turn_601_fixture_input_tokens"],
        984_469
    );
    assert_eq!(
        token_rule["discordant_turn_601_fixture_input_tokens"],
        970_682
    );
    assert_eq!(
        token_rule["turn_601_fixture_input_token_difference_discordant_minus_majority"],
        -13_787
    );
    assert_eq!(
        token_rule["turn_601_byte_delta_discordant_minus_majority"],
        -55_145
    );
    assert_eq!(
        token_rule["turn_601_byte_delta_div4_equivalent_exact"],
        -13_786.25
    );
    assert_eq!(token_rule["recorded_per_turn_request_count"], 650);
    assert_eq!(
        token_rule["separate_extra_provider_request_count_excluded"],
        1
    );
    assert_eq!(
        token_rule["separate_extra_provider_request_bytes_sum_excluded"],
        3_418_569
    );
    assert!(token_rule["row_total_scope"]
        .as_str()
        .unwrap()
        .contains("excludes separate extra provider request"));

    let inputs_map = report["inputs"].as_object().unwrap();
    assert_eq!(inputs_map.len(), 6);
    for (key, _) in RELATIVE_PATHS {
        assert!(inputs_map.contains_key(key));
    }

    let runs = report["runs"].as_array().unwrap();
    assert_eq!(runs.len(), 6);
    for run in runs {
        assert_eq!(run["turns"], 650);
        assert_eq!(run["drop_count"], 6);
        assert_eq!(run["adjacent_delta_count"], 649);
        assert_eq!(run["adjacent_deltas_bytes"].as_array().unwrap().len(), 649);
        assert_eq!(
            run["adjacent_fixture_input_token_deltas"]
                .as_array()
                .unwrap()
                .len(),
            649
        );
        assert_eq!(run["request_bytes"]["first_bytes"], 56_513);
        assert_eq!(run["request_bytes"]["last_bytes"], 3_894_395);
        assert_eq!(run["request_bytes"]["recorded_per_turn_request_count"], 650);
        assert_eq!(
            run["request_bytes"]["separate_extra_provider_request_count_excluded"],
            1
        );
        assert_eq!(
            run["request_bytes"]["separate_extra_provider_request_bytes_sum_excluded"],
            3_418_569
        );
        assert_eq!(run["request_bytes"]["first_fixture_input_tokens"], 14_128);
        assert_eq!(run["request_bytes"]["last_fixture_input_tokens"], 973_598);
        assert_eq!(run["fixture_floor"]["request_bytes_floor"], 56_513);
        assert_eq!(
            run["fixture_floor"]["request_bytes_floor_fixture_input_tokens"],
            14_128
        );
        assert_eq!(run["fixture_floor"]["response_bytes_floor"], 50_056);
        assert_eq!(
            run["fixture_floor"]["response_bytes_floor_fixture_output_tokens"],
            12_514
        );
        assert_eq!(run["fixture_floor"]["response_bytes_ceiling"], 52_056);
        assert_eq!(
            run["fixture_floor"]["response_bytes_ceiling_fixture_output_tokens"],
            13_014
        );
        assert_eq!(run["response_bytes"]["distinct_count"], 3);
        let slopes = run["adjacent_slopes_by_distinct_delta"].as_array().unwrap();
        assert_eq!(slopes.len(), 10);
    }

    let sustained = &runs[0];
    assert_eq!(sustained["key"], "sustained_default");
    assert_eq!(
        sustained["drop_positions"],
        json!([63, 137, 157, 276, 439, 602])
    );
    let drops = sustained["drops"].as_array().unwrap();
    assert_eq!(drops[0]["from_turn"], 62);
    assert_eq!(drops[0]["turn"], 63);
    assert_eq!(drops[0]["from_bytes"], 3_423_717);
    assert_eq!(drops[0]["to_bytes"], 166_572);
    assert_eq!(drops[0]["delta_bytes"], -3_257_145);
    assert_eq!(drops[0]["drop_bytes"], 3_257_145);
    assert_eq!(drops[0]["slope_before_bytes"], 59_536);
    assert_eq!(drops[0]["slope_after_bytes"], 54_388);
    assert_eq!(drops[0]["reported_bucket"], "compaction_associated");
    assert_eq!(drops[0]["associated_extra_provider_request_turn"], true);
    assert_eq!(drops[0]["from_fixture_input_tokens"], 855_929);
    assert_eq!(drops[0]["to_fixture_input_tokens"], 41_643);
    assert_eq!(
        drops[0]["fixture_input_token_difference_across_drop"],
        -814_286
    );
    assert_eq!(drops[0]["byte_delta_div4_equivalent_exact"], -814_286.25);
    assert_eq!(
        drops[0]["slope_before_fixture_input_token_difference"],
        14_884
    );
    assert_eq!(
        drops[0]["slope_after_fixture_input_token_difference"],
        13_597
    );
    assert_eq!(drops[5]["from_turn"], 601);
    assert_eq!(drops[5]["turn"], 602);
    assert_eq!(drops[5]["from_bytes"], 3_937_876);
    assert_eq!(drops[5]["to_bytes"], 3_882_974);
    assert_eq!(drops[5]["drop_bytes"], 54_902);
    assert_eq!(drops[5]["slope_before_bytes"], 243);
    assert_eq!(drops[5]["slope_after_bytes"], 243);
    assert_eq!(drops[5]["reported_bucket"], "other");
    assert_eq!(drops[5]["associated_extra_provider_request_turn"], false);
    assert_eq!(drops[5]["from_fixture_input_tokens"], 984_469);
    assert_eq!(drops[5]["to_fixture_input_tokens"], 970_743);
    assert_eq!(
        drops[5]["fixture_input_token_difference_across_drop"],
        -13_726
    );
    assert_eq!(drops[5]["byte_delta_div4_equivalent_exact"], -13_725.5);

    let hgp = runs
        .iter()
        .find(|run| run["key"] == "confirmation_hgp50_mss8")
        .unwrap();
    assert_eq!(hgp["drop_positions"], json!([63, 137, 157, 276, 439, 601]));
    assert_eq!(hgp["drops"][5]["from_turn"], 600);
    assert_eq!(hgp["drops"][5]["from_bytes"], 3_937_633);
    assert_eq!(hgp["drops"][5]["to_bytes"], 3_882_731);
    assert_eq!(hgp["drops"][5]["from_fixture_input_tokens"], 984_408);
    assert_eq!(hgp["drops"][5]["to_fixture_input_tokens"], 970_682);
    assert_eq!(
        hgp["drops"][5]["fixture_input_token_difference_across_drop"],
        -13_726
    );
    assert_eq!(
        hgp["request_bytes"]["recorded_per_turn_request_bytes_total"],
        json!(2_285_477_603u64)
    );
    assert_eq!(
        hgp["request_bytes"]["fixture_input_tokens_total_floor_each_request"],
        571_369_193
    );
    assert_eq!(
        sustained["request_bytes"]["fixture_input_tokens_total_floor_each_request"],
        571_382_980
    );

    let same_turn = &report["cross_run"]["same_turn"];
    assert_eq!(same_turn["markers_identical_across_all_runs"], true);
    assert_eq!(same_turn["response_bytes_identical_across_all_runs"], true);
    assert_eq!(
        same_turn["request_response_accounting_except_request_bytes_identical"],
        true
    );
    assert_eq!(same_turn["request_bytes_identical_across_all_runs"], false);
    assert_eq!(same_turn["request_bytes_differing_turns"], json!([601]));
    let detail = &same_turn["request_bytes_difference_details"][0];
    assert_eq!(detail["turn"], 601);
    assert_eq!(detail["min_bytes"], 3_882_731);
    assert_eq!(detail["max_bytes"], 3_937_876);
    assert_eq!(detail["spread_bytes"], 55_145);
    assert_eq!(detail["byte_spread_div4_equivalent_exact"], 13_786.25);
    assert_eq!(
        detail["fixture_input_token_spread_floor_each_request"],
        13_787
    );
    assert_eq!(detail["min_fixture_input_tokens"], 970_682);
    assert_eq!(detail["max_fixture_input_tokens"], 984_469);
    assert_eq!(
        detail["fixture_input_tokens_by_run"]["confirmation_hgp50_mss8"],
        970_682
    );
    assert_eq!(
        detail["fixture_input_tokens_by_run"]["confirmation_default"],
        984_469
    );
    assert_eq!(
        detail["request_bytes_by_run"]["confirmation_hgp50_mss8"],
        3_882_731
    );
    assert_eq!(
        detail["request_bytes_by_run"]["confirmation_default"],
        3_937_876
    );

    let groups = report["cross_run"]["sequence_equivalence_groups"]
        .as_array()
        .unwrap();
    assert_eq!(groups.len(), 2);
    assert_eq!(groups[0]["run_count"], 5);
    assert_eq!(groups[1]["run_count"], 1);
    assert_eq!(groups[1]["members"], json!(["confirmation_hgp50_mss8"]));

    let drop_sequence = &report["cross_run"]["drop_sequence"];
    assert_eq!(
        drop_sequence["drop_positions_identical_across_all_runs"],
        false
    );
    assert_eq!(drop_sequence["drop_sizes_identical_as_multiset"], true);
    assert_eq!(drop_sequence["drop_size_order_identical"], true);
    let diff = &drop_sequence["drop_position_differences"][0];
    assert_eq!(diff["drop_index"], 6);
    assert_eq!(diff["drop_bytes_values"], json!([54_902]));
    assert_eq!(diff["turn_by_run"]["confirmation_hgp50_mss8"], 601);
    assert_eq!(diff["turn_by_run"]["confirmation_default"], 602);

    let pairwise = report["cross_run"]["pairwise_comparisons"]
        .as_array()
        .unwrap();
    assert_eq!(pairwise.len(), 15);
    let hgp_default_pair = pairwise
        .iter()
        .find(|pair| {
            pair["left"] == "confirmation_default" && pair["right"] == "confirmation_hgp50_mss8"
        })
        .unwrap();
    assert_eq!(hgp_default_pair["request_bytes_identical"], false);
    assert_eq!(hgp_default_pair["differing_turns"], json!([601]));
    assert_eq!(hgp_default_pair["first_difference"]["delta_bytes"], -55_145);
    assert_eq!(
        hgp_default_pair["first_difference"]["byte_delta_div4_equivalent_exact"],
        -13_786.25
    );
    assert_eq!(
        hgp_default_pair["first_difference"]["left_fixture_input_tokens"],
        984_469
    );
    assert_eq!(
        hgp_default_pair["first_difference"]["right_fixture_input_tokens"],
        970_682
    );
    assert_eq!(
        hgp_default_pair["first_difference"]["fixture_input_token_difference_right_minus_left"],
        -13_787
    );
    assert_eq!(
        hgp_default_pair["total_request_bytes_delta_right_minus_left"],
        -55_145
    );
    assert_eq!(
        hgp_default_pair["total_byte_delta_div4_equivalent_exact"],
        -13_786.25
    );
    assert_eq!(
        hgp_default_pair["fixture_input_tokens_total_left_floor_each_request"],
        571_382_980
    );
    assert_eq!(
        hgp_default_pair["fixture_input_tokens_total_right_floor_each_request"],
        571_369_193
    );
    assert_eq!(
        hgp_default_pair["fixture_input_token_difference_summed_per_turn_right_minus_left"],
        -13_787
    );
    assert_eq!(
        hgp_default_pair["fixture_input_token_difference_of_totals_right_minus_left"],
        -13_787
    );
    assert_eq!(
        hgp_default_pair["fixture_input_token_difference_sums_reconcile"],
        true
    );
    assert_eq!(
        hgp_default_pair["max_abs_turn_fixture_input_token_difference"],
        13_787
    );
    assert_eq!(hgp_default_pair["drop_turn_sequence_equal"], false);
    assert_eq!(hgp_default_pair["drop_size_sequence_equal"], true);
    assert_eq!(hgp_default_pair["response_bytes_identical"], true);
    assert_eq!(hgp_default_pair["markers_identical"], true);

    let divergence = &report["divergence_reconstruction"];
    assert_eq!(divergence["detected"], true);
    assert_eq!(divergence["first_difference_turn"], 601);
    assert_eq!(divergence["last_difference_turn"], 601);
    assert_eq!(divergence["reconvergence_turn"], 602);
    assert_eq!(divergence["reconverged_after_difference"], true);
    assert_eq!(divergence["majority_members"].as_array().unwrap().len(), 5);
    assert_eq!(
        divergence["discordant_members"],
        json!(["confirmation_hgp50_mss8"])
    );
    assert_eq!(
        divergence["total_request_bytes_delta_discordant_minus_majority"],
        -55_145
    );
    assert_eq!(
        divergence["total_byte_delta_div4_equivalent_exact"],
        -13_786.25
    );
    assert_eq!(
        divergence["majority_recorded_per_turn_fixture_input_tokens_total"],
        571_382_980
    );
    assert_eq!(
        divergence["discordant_recorded_per_turn_fixture_input_tokens_total"],
        571_369_193
    );
    assert_eq!(
        divergence["fixture_input_token_difference_summed_per_turn_discordant_minus_majority"],
        -13_787
    );
    assert_eq!(
        divergence["fixture_input_token_difference_of_totals_discordant_minus_majority"],
        -13_787
    );
    assert_eq!(
        divergence["fixture_input_token_difference_reconciles"],
        true
    );
    assert_eq!(
        divergence["first_difference"]["majority_fixture_input_tokens"],
        984_469
    );
    assert_eq!(
        divergence["first_difference"]["discordant_fixture_input_tokens"],
        970_682
    );
    assert_eq!(
        divergence["first_difference"]["fixture_input_token_difference_discordant_minus_majority"],
        -13_787
    );
    let moved = &divergence["moved_drops"][0];
    assert_eq!(moved["drop_index"], 6);
    assert_eq!(moved["drop_bytes"], 54_902);
    assert_eq!(moved["byte_drop_div4_equivalent_exact"], 13_725.5);
    assert_eq!(
        moved["majority_drop_fixture_input_token_difference"],
        -13_726
    );
    assert_eq!(
        moved["discordant_drop_fixture_input_token_difference"],
        -13_726
    );
    assert_eq!(moved["majority_turn"], 602);
    assert_eq!(moved["discordant_turn"], 601);
    assert_eq!(moved["shift_turns"], -1);
    let decomposition = &divergence["decomposition"];
    assert_eq!(decomposition["discordant_drop_bytes"], 54_902);
    assert_eq!(decomposition["majority_slope_bytes"], 243);
    assert_eq!(decomposition["reconstructed_difference_bytes"], -55_145);
    assert_eq!(decomposition["matches_observed_difference"], true);
    assert_eq!(
        decomposition["majority_turn_before_fixture_input_tokens"],
        984_408
    );
    assert_eq!(decomposition["majority_turn_fixture_input_tokens"], 984_469);
    assert_eq!(
        decomposition["discordant_turn_before_fixture_input_tokens"],
        984_408
    );
    assert_eq!(
        decomposition["discordant_turn_fixture_input_tokens"],
        970_682
    );
    assert_eq!(
        decomposition["majority_slope_fixture_input_token_difference"],
        61
    );
    assert_eq!(
        decomposition["discordant_drop_fixture_input_token_difference"],
        -13_726
    );
    assert_eq!(
        decomposition["reconstructed_fixture_input_token_difference"],
        -13_787
    );
    assert_eq!(
        decomposition["observed_fixture_input_token_difference"],
        -13_787
    );
    assert_eq!(
        decomposition["matches_observed_fixture_input_token_difference"],
        true
    );

    let previous = &report["previous_audit_failure_labels"];
    assert_eq!(previous["status"], "invalid");
    assert_eq!(previous["valid"], false);
    assert_eq!(previous["wins_claimed"], false);
    assert_eq!(previous["winner"], Value::Null);
    assert_eq!(previous["labels_preserved_verbatim"], true);
    assert_eq!(
        previous["labels"],
        json!([
            "matched.compaction: request-byte drop events differ between reports",
            "matched.same_turn: turn 601 request_bytes baseline 3882731 != comparison 3937876",
            "matched.timeline: entry 602 differs between reports"
        ])
    );
    assert_eq!(
        previous["recomputed_label_consistency"]["matches_same_turn_label_values"],
        true
    );
    assert_eq!(
        previous["recomputed_label_consistency"]["timeline_entry_602_differs_recomputed"],
        true
    );
    assert_eq!(
        previous["recomputed_label_consistency"]
            ["baseline_confirmation_hgp50_mss8_turn_601_fixture_input_tokens"],
        970_682
    );
    assert_eq!(
        previous["recomputed_label_consistency"]
            ["comparison_confirmation_default_turn_601_fixture_input_tokens"],
        984_469
    );
    assert_eq!(
        previous["recomputed_label_consistency"]
            ["fixture_input_token_difference_baseline_minus_comparison"],
        -13_787
    );

    assert_eq!(
        report["evidence_bounds"]["can_establish_from_length_only_records"]
            .as_array()
            .unwrap()
            .len(),
        5
    );
    let bounds_text = report["evidence_bounds"]["can_establish_from_length_only_records"]
        .as_array()
        .unwrap()
        .iter()
        .map(|value| value.as_str().unwrap().to_string())
        .collect::<Vec<_>>()
        .join(" ");
    assert!(bounds_text.contains("-13787"));
    assert!(bounds_text.contains("-13786.25"));
    assert!(bounds_text.contains("NOT the per-request floored token difference"));
    assert!(bounds_text.contains("exclude"));
    assert_eq!(
        report["evidence_bounds"]["cannot_establish_from_length_only_records"]
            .as_array()
            .unwrap()
            .len(),
        5
    );
    assert!(report["limits"].as_array().unwrap().len() >= 5);
    assert_eq!(
        report["evidence_bounds"]["numeric_anchor"]["divergent_turn"],
        601
    );
    let anchor = &report["evidence_bounds"]["numeric_anchor"];
    assert_eq!(anchor["confirmation_hgp50_mss8_byte_delta_bytes"], -55_145);
    assert_eq!(
        anchor["confirmation_hgp50_mss8_byte_delta_div4_equivalent_exact"],
        -13_786.25
    );
    assert_eq!(
        anchor["confirmation_hgp50_mss8_turn_601_fixture_input_token_difference"],
        -13_787
    );
    assert_eq!(
        anchor["recorded_per_turn_fixture_input_tokens_total_majority"],
        571_382_980
    );
    assert_eq!(
        anchor["recorded_per_turn_fixture_input_tokens_total_confirmation_hgp50_mss8"],
        571_369_193
    );
    assert_eq!(
        anchor["total_fixture_input_token_difference_discordant_minus_majority"],
        -13_787
    );
    assert_eq!(anchor["separate_extra_provider_request_count_excluded"], 1);
    assert_eq!(
        anchor["separate_extra_provider_request_bytes_sum_excluded"],
        3_418_569
    );

    let text = serde_json::to_string(&report).unwrap();
    for pattern in ["/tmp/", "/home/", "/applications/", "Bearer ", "HOME="] {
        assert!(
            !text.contains(pattern),
            "sanitized output contained pattern"
        );
    }
    assert_eq!(
        standard_report_keys(),
        RELATIVE_PATHS
            .iter()
            .map(|(key, _)| *key)
            .collect::<Vec<_>>()
    );
}

#[test]
fn input_key_contract_is_strict() {
    let mut inputs = load_texts();
    inputs.reverse();
    let report = analyze_reports_named(&inputs);
    assert_eq!(report["valid"], true, "{report}");
    assert_eq!(report["status"], "analyzed");

    let mut missing = load_texts();
    missing.retain(|(key, _)| key != "long_governor_adaptive");
    let report = analyze_reports_named(&missing);
    assert_eq!(report["valid"], false);
    assert_eq!(report["status"], "rejected");
    assert!(report["validation_errors"]
        .as_array()
        .unwrap()
        .iter()
        .any(|item| item == "inputs:missing_long_governor_adaptive"));

    let mut duplicate = load_texts();
    duplicate.push(load_texts()[0].clone());
    let report = analyze_reports_named(&duplicate);
    assert_eq!(report["valid"], false);
    assert!(report["validation_errors"]
        .as_array()
        .unwrap()
        .iter()
        .any(|item| item == "inputs:duplicate_sustained_default"));

    let mut unexpected = load_texts();
    unexpected.push(("other_report".to_string(), "{}".to_string()));
    let report = analyze_reports_named(&unexpected);
    assert_eq!(report["valid"], false);
    assert!(report["validation_errors"]
        .as_array()
        .unwrap()
        .iter()
        .any(|item| item == "inputs:unexpected_other_report"));
}

#[test]
fn row_markers_sequence_and_compaction_drops_are_validated() {
    assert_rejected_mutation("request marker mismatch", |values| {
        value_mut(values, "sustained_default")["rows"][1][4] = json!("CTXMARK_9999");
    });
    assert_rejected_mutation("response marker mismatch", |values| {
        value_mut(values, "long_static_hgp50_mss8")["rows"][2][11] = json!("ENDREPLY9999");
    });
    assert_rejected_mutation("visible marker mismatch", |values| {
        value_mut(values, "confirmation_default")["rows"][3][15] = json!("ENDREPLY9999");
    });
    assert_rejected_mutation("turn sequence mismatch", |values| {
        value_mut(values, "confirmation_hgp50_mss8")["rows"][4][0] = json!(9);
    });
    assert_rejected_mutation("row length mismatch", |values| {
        value_mut(values, "sustained_optimize_for_size")["rows"][5]
            .as_array_mut()
            .unwrap()
            .pop();
    });
    assert_rejected_mutation("row count mismatch", |values| {
        value_mut(values, "long_governor_adaptive")["rows"]
            .as_array_mut()
            .unwrap()
            .pop();
    });
    assert_rejected_mutation("row_fields mismatch", |values| {
        value_mut(values, "sustained_default")["row_fields"][0] = json!("bad");
    });
    assert_rejected_mutation("reported drop turn mismatch", |values| {
        let value = value_mut(values, "confirmation_hgp50_mss8");
        value["compaction"]["other_request_bytes_drops"][4]["turn"] = json!(602);
        value["compaction"]["other_request_bytes_drops"][4]["from_turn"] = json!(601);
    });
    assert_rejected_mutation("reported drop bytes mismatch", |values| {
        value_mut(values, "sustained_default")["compaction"]
            ["compaction_associated_request_bytes_drops"][0]["drop_bytes"] = json!(1);
    });
    assert_rejected_mutation("drop boundary request bytes tamper", |values| {
        value_mut(values, "confirmation_default")["rows"][601][9] = json!(39_000_001);
    });
    assert_rejected_mutation("compaction first bytes tamper", |values| {
        value_mut(values, "long_static_hgp50_mss8")["compaction"]["first_request_bytes"] = json!(1);
    });
    assert_rejected_mutation("compaction last bytes tamper", |values| {
        value_mut(values, "long_governor_adaptive")["compaction"]["last_request_bytes"] = json!(1);
    });
    assert_rejected_mutation("compaction max drop tamper", |values| {
        value_mut(values, "sustained_default")["compaction"]["max_request_bytes_drop"] = json!(1);
    });
    assert_rejected_mutation("compaction observed false", |values| {
        value_mut(values, "confirmation_hgp50_mss8")["compaction"]["observed"] = json!(false);
    });
    assert_rejected_mutation("turns mismatch", |values| {
        value_mut(values, "sustained_default")["turns_completed"] = json!(649);
    });
    assert_rejected_mutation("failure present", |values| {
        value_mut(values, "long_static_hgp50_mss8")["failure"] = json!("timeout");
    });
    assert_rejected_mutation("missing rows", |values| {
        value_mut(values, "long_governor_adaptive")
            .as_object_mut()
            .unwrap()
            .remove("rows");
    });
}

#[test]
fn recomputation_responds_to_row_length_and_response_tampering() {
    // A middle-row length change that leaves reported drop accounting intact
    // must still change recomputed adjacent slopes and cross-run comparisons.
    let mut values = load_values();
    let baseline = analyze_values(&values);

    let value = value_mut(&mut values, "sustained_default");
    value["rows"][300][9] = json!(value["rows"][300][9].as_u64().unwrap() + 4);
    let report = analyze_values(&values);
    assert_eq!(report["valid"], true, "{report}");
    assert_eq!(report["status"], "analyzed");
    let run = &report["runs"][0];
    assert_eq!(
        run["request_bytes"]["recorded_per_turn_request_bytes_total"],
        json!(2_285_532_752u64)
    );
    assert_ne!(
        run["adjacent_deltas_bytes"],
        baseline["runs"][0]["adjacent_deltas_bytes"]
    );
    assert_eq!(
        run["request_bytes"]["fixture_input_tokens_total_floor_each_request"],
        571_382_981
    );
    // Position 299 in the zero-based delta array is target turn 300.
    assert_eq!(
        run["adjacent_deltas_bytes"][299],
        baseline["runs"][0]["adjacent_deltas_bytes"][299]
            .as_i64()
            .unwrap()
            + 4
    );
    assert_eq!(
        run["adjacent_deltas_bytes"][300],
        baseline["runs"][0]["adjacent_deltas_bytes"][300]
            .as_i64()
            .unwrap()
            - 4
    );
    assert_eq!(
        report["cross_run"]["same_turn"]["request_bytes_differing_turns"],
        json!([300, 601])
    );

    // Response-byte changes do not alter request length accounting but do
    // recompute the fixture response floor and same-turn response comparison.
    let mut values = load_values();
    value_mut(&mut values, "sustained_default")["rows"][0][12] = json!(50_000);
    let report = analyze_values(&values);
    assert_eq!(report["valid"], true, "{report}");
    assert_eq!(
        report["runs"][0]["fixture_floor"]["response_bytes_floor"],
        50_000
    );
    assert_eq!(
        report["runs"][0]["fixture_floor"]["response_bytes_floor_fixture_output_tokens"],
        12_500
    );
    assert_eq!(
        report["cross_run"]["same_turn"]["response_bytes_identical_across_all_runs"],
        false
    );
    assert_eq!(
        report["cross_run"]["same_turn"]["response_bytes_mismatch_turns"],
        json!([0])
    );
}

#[test]
fn fixture_input_tokens_floor_each_request_first_and_row_totals_exclude_extra_request() {
    let values = load_values();
    let report = analyze_values(&values);
    let default_value = &values
        .iter()
        .find(|(key, _)| key == "sustained_default")
        .unwrap()
        .1;
    let hgp_value = &values
        .iter()
        .find(|(key, _)| key == "confirmation_hgp50_mss8")
        .unwrap()
        .1;
    let rows = |value: &Value| value["rows"].as_array().unwrap().clone();
    let default_rows = rows(default_value);
    let hgp_rows = rows(hgp_value);
    let default_tokens: u64 = default_rows
        .iter()
        .map(|row| row[9].as_u64().unwrap() / 4)
        .sum();
    let hgp_tokens: u64 = hgp_rows
        .iter()
        .map(|row| row[9].as_u64().unwrap() / 4)
        .sum();
    assert_eq!(default_tokens, 571_382_980);
    assert_eq!(hgp_tokens, 571_369_193);
    assert_eq!(default_tokens as i64 - hgp_tokens as i64, 13_787);

    let default_601_bytes = default_rows[601][9].as_u64().unwrap();
    let hgp_601_bytes = hgp_rows[601][9].as_u64().unwrap();
    assert_eq!(default_601_bytes, 3_937_876);
    assert_eq!(hgp_601_bytes, 3_882_731);
    assert_eq!(default_601_bytes / 4, 984_469);
    assert_eq!(hgp_601_bytes / 4, 970_682);
    let actual_token_difference = hgp_601_bytes as i64 / 4 - default_601_bytes as i64 / 4;
    assert_eq!(actual_token_difference, -13_787);
    let byte_delta = hgp_601_bytes as i64 - default_601_bytes as i64;
    assert_eq!(byte_delta, -55_145);
    assert!((byte_delta as f64 / 4.0 - (-13_786.25)).abs() < f64::EPSILON);
    assert_ne!(actual_token_difference, -13_786);
    let summed_per_turn: i64 = hgp_rows
        .iter()
        .zip(default_rows.iter())
        .map(|(hgp, default)| {
            (hgp[9].as_u64().unwrap() / 4) as i64 - (default[9].as_u64().unwrap() / 4) as i64
        })
        .sum();
    assert_eq!(summed_per_turn, -13_787);
    assert_eq!(summed_per_turn, actual_token_difference);

    // Row totals are strictly over recorded per-turn rows and exclude the
    // separate extra provider request.
    let default_row_bytes_sum: u64 = default_rows
        .iter()
        .map(|row| row[9].as_u64().unwrap())
        .sum();
    assert_eq!(default_row_bytes_sum, 2_285_532_748);
    let extra_accounting = default_value["extra_provider_request_accounting"]
        .as_array()
        .unwrap();
    assert_eq!(extra_accounting.len(), 1);
    let extra_bytes = extra_accounting[0]["request_bytes"].as_u64().unwrap();
    assert_eq!(extra_bytes, 3_418_569);
    let default_run = &report["runs"][0];
    assert_eq!(
        default_run["request_bytes"]["recorded_per_turn_request_bytes_total"],
        json!(default_row_bytes_sum)
    );
    assert_ne!(
        default_run["request_bytes"]["recorded_per_turn_request_bytes_total"],
        json!(default_row_bytes_sum + extra_bytes)
    );
    assert_eq!(
        default_run["request_bytes"]["separate_extra_provider_request_count_excluded"],
        1
    );
    assert_eq!(
        default_run["request_bytes"]["separate_extra_provider_request_bytes_sum_excluded"],
        extra_bytes
    );
    assert!(default_run["request_bytes"]["scope"]
        .as_str()
        .unwrap()
        .contains("excludes"));

    // Adjacent per-request token deltas telescope to last minus first token.
    for run in report["runs"].as_array().unwrap() {
        let first = run["request_bytes"]["first_fixture_input_tokens"]
            .as_i64()
            .unwrap();
        let last = run["request_bytes"]["last_fixture_input_tokens"]
            .as_i64()
            .unwrap();
        let adjacent_sum: i64 = run["adjacent_fixture_input_token_deltas"]
            .as_array()
            .unwrap()
            .iter()
            .map(|value| value.as_i64().unwrap())
            .sum();
        assert_eq!(adjacent_sum, last - first);
    }
}

#[test]
fn malformed_and_sensitive_inputs_are_rejected_without_panicking() {
    let mut inputs = load_texts();
    inputs[0].1 = "{".to_string();
    let report = analyze_reports_named(&inputs);
    assert_eq!(report["valid"], false);
    assert_eq!(report["status"], "rejected");

    let mut inputs = load_texts();
    inputs[1].1 = "[]".to_string();
    let report = analyze_reports_named(&inputs);
    assert_eq!(report["valid"], false);
    assert_eq!(report["status"], "rejected");

    let mut inputs = load_texts();
    let parsed: Value = serde_json::from_str(&inputs[0].1).unwrap();
    let mut parsed = parsed;
    parsed["provider"] = json!("loopback BYOK /tmp/leak");
    inputs[0].1 = serde_json::to_string(&parsed).unwrap();
    let report = analyze_reports_named(&inputs);
    assert_eq!(report["valid"], false);
    assert_eq!(report["status"], "rejected");
    assert!(report["validation_errors"]
        .as_array()
        .unwrap()
        .iter()
        .any(|item| item
            .as_str()
            .unwrap()
            .contains("sensitive_or_unsanitized_content")));
}
