//! J12 V8 policy selector and paired final evaluator.
//!
//! Selection and evaluation criteria are read from the frozen criteria.json
//! snapshot; this binary only computes paired ratios, enforces validity and
//! latency/memory rules, and records the decision. It does not force GC or
//! modify the runtime, prompts, compaction or saved sessions.

#![recursion_limit = "512"]

use std::cmp::Ordering;
use std::collections::{BTreeSet, HashMap};
use std::env;
use std::fs;
use std::path::Path;
use std::process::ExitCode;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

#[derive(Debug, Deserialize)]
struct Criteria {
    schema: String,
    constraints: Constraints,
    screening: Screening,
    #[serde(rename = "final")]
    final_cfg: FinalCfg,
}

#[derive(Debug, Deserialize)]
struct Constraints {
    no_forced_full_gc: bool,
    forbidden_node_options_substrings: Vec<String>,
    require_clean_exit: bool,
    require_no_tool_grants: bool,
    require_loopback_only: bool,
    child_inheritance_required: bool,
    require_prompt_markers: bool,
    require_response_markers: bool,
    require_request_response_accounting: bool,
}

#[derive(Debug, Deserialize)]
struct Screening {
    turns: usize,
    lines_per_response: usize,
    max_prompt_tokens_env: u64,
    baseline: Candidate,
    candidates: Vec<Candidate>,
    latency_cap_added_fraction: f64,
    memory_target_reduction_fraction: f64,
    tie_break: Vec<String>,
    rules: Vec<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
struct Candidate {
    name: String,
    node_options: Vec<String>,
}

#[derive(Debug, Deserialize)]
struct FinalCfg {
    turns: usize,
    lines_per_response: usize,
    max_prompt_tokens_env: u64,
    sequence: Vec<String>,
    pairs: Vec<PairCfg>,
    target_peak_pss_reduction_fraction: f64,
    max_added_elapsed_fraction: f64,
    require_identical_markers_request_compaction_accounting: bool,
    require_clean_exit: bool,
    require_no_tool_grants: bool,
    require_compaction_observed: bool,
}

#[derive(Debug, Deserialize)]
struct PairCfg {
    pair_id: String,
    order: Vec<String>,
}

fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    format!("{:x}", hasher.finalize())
}

fn opt_bool(run: &Value, key: &str) -> Option<bool> {
    run.get(key).and_then(Value::as_bool)
}

fn opt_f64(run: &Value, key: &str) -> Option<f64> {
    run.get(key).and_then(Value::as_f64)
}

fn opt_u64(run: &Value, key: &str) -> Option<u64> {
    run.get(key).and_then(Value::as_u64)
}

fn opt_str<'a>(run: &'a Value, key: &str) -> Option<&'a str> {
    run.get(key).and_then(Value::as_str)
}

fn forbidden_options(options: &[String], criteria: &Criteria) -> Vec<String> {
    let mut found = Vec::new();
    for option in options {
        let low = option.to_lowercase();
        for item in &criteria.constraints.forbidden_node_options_substrings {
            if low.contains(&item.to_lowercase()) {
                found.push(option.clone());
                break;
            }
        }
    }
    found
}

fn validate_run(
    run: &Value,
    criteria: &Criteria,
    phase: &str,
    expected_turns: usize,
    expected_max_prompt_tokens: u64,
) -> Vec<String> {
    let mut errors = Vec::new();
    let mut push = |msg: &str| errors.push(msg.to_string());

    if run.get("completed").and_then(Value::as_bool) != Some(true) {
        push("not completed");
    }
    if run.get("timed_out").and_then(Value::as_bool) == Some(true) {
        push("timed out");
    }
    if !run.get("failure").map(Value::is_null).unwrap_or(false) {
        push("failure present");
    }
    if opt_u64(run, "turns_requested") != Some(expected_turns as u64) {
        push("turns_requested mismatch");
    }
    if opt_u64(run, "turns_completed") != Some(expected_turns as u64) {
        push("turns_completed mismatch");
    }
    if opt_u64(run, "observed_output_markers") != Some(expected_turns as u64) {
        push("observed_output_markers mismatch");
    }
    match run.get("missing_markers").and_then(Value::as_array) {
        Some(items) if items.is_empty() => {}
        _ => push("missing_markers not empty"),
    }
    if opt_u64(run, "max_prompt_tokens_env") != Some(expected_max_prompt_tokens) {
        push("max_prompt_tokens_env mismatch");
    }

    let close_ok = run
        .get("close")
        .map(|close| {
            close.get("clean").and_then(Value::as_bool) == Some(true)
                && close.get("method").and_then(Value::as_str) == Some("/exit")
                && close.get("exit_status").and_then(Value::as_i64) == Some(0)
                && close
                    .get("signal")
                    .map(Value::is_null)
                    .unwrap_or(false)
        })
        .unwrap_or(false);
    if criteria.constraints.require_clean_exit && !close_ok {
        push("clean /exit not observed");
    }

    let counts = run.get("counts_distinct");
    let counts_ok = counts
        .map(|c| {
            c.get("request_count_ok").and_then(Value::as_bool) == Some(true)
                && c.get("response_count_ok").and_then(Value::as_bool) == Some(true)
                && c.get("output_marker_count_ok").and_then(Value::as_bool) == Some(true)
                && c.get("provider_request_count")
                    == c.get("server_response_count")
                && c.get("provider_request_count").and_then(Value::as_u64).is_some()
        })
        .unwrap_or(false);
    if !counts_ok {
        push("request/response/marker counts not exact");
    }

    if criteria.constraints.require_prompt_markers
        && opt_bool(run, "request_markers_in_provider_bodies") != Some(true)
    {
        push("prompt markers not verified in provider bodies");
    }
    if criteria.constraints.require_response_markers
        && opt_bool(run, "response_markers_in_server_responses") != Some(true)
    {
        push("response markers not verified in server responses");
    }
    if opt_bool(run, "visible_marker_checks_ok") != Some(true) {
        push("visible marker checks failed");
    }

    if criteria.constraints.require_no_tool_grants {
        match run.get("tool_grants").and_then(Value::as_array) {
            Some(items) if items.is_empty() => {}
            _ => push("tool grants recorded"),
        }
    }
    let creds_ok = run
        .get("credentials")
        .map(|c| {
            c.get("github_token_env").and_then(Value::as_bool) == Some(false)
                && c.get("provider_api_key_env").and_then(Value::as_bool) == Some(false)
                && c.get("provider_bearer_token_env").and_then(Value::as_bool) == Some(false)
        })
        .unwrap_or(false);
    if !creds_ok {
        push("credential environment not empty");
    }

    if criteria.constraints.require_loopback_only {
        let net_ok = run
            .get("network")
            .map(|n| {
                n.get("interfaces")
                    .and_then(Value::as_array)
                    .map(|a| a.len() == 1 && a[0].as_str() == Some("lo"))
                    .unwrap_or(false)
                    && n.get("default_route_present").and_then(Value::as_bool) == Some(false)
                    && n.get("external_connect").and_then(Value::as_str) == Some("denied")
                    && n.get("loopback_connect").and_then(Value::as_str) == Some("allowed")
            })
            .unwrap_or(false);
        if !net_ok {
            push("loopback-only network check failed");
        }
    }

    let workspace_ok = run
        .get("workspace")
        .map(|w| {
            w.get("empty_at_start").and_then(Value::as_bool) == Some(true)
                && w.get("session_only_folder_confirmation").and_then(Value::as_bool)
                    == Some(true)
                && w.get("workdir_unchanged").and_then(Value::as_bool) == Some(true)
                && w.get("trusted_folder_persisted").and_then(Value::as_bool) == Some(false)
                && w.get("disposable_cleaned").and_then(Value::as_bool) == Some(true)
        })
        .unwrap_or(false);
    if !workspace_ok {
        push("workspace/session confinement check failed");
    }

    if criteria.constraints.child_inheritance_required {
        let pe = run.get("process_evidence");
        let pe_ok = pe
            .map(|p| {
                p.get("loader_seen").and_then(Value::as_bool) == Some(true)
                    && p.get("app_child_seen").and_then(Value::as_bool) == Some(true)
                    && p.get("loader_has_options").and_then(Value::as_bool) == Some(true)
                    && p.get("app_child_has_options").and_then(Value::as_bool) == Some(true)
            })
            .unwrap_or(false);
        if !pe_ok {
            push("flag inheritance not verified in loader/app child");
        }
    }

    let options: Vec<String> = run
        .get("node_options")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(|v| v.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default();
    if run.get("node_options").and_then(Value::as_array).is_none() {
        push("node_options missing");
    }
    if !forbidden_options(&options, criteria).is_empty() {
        push("forbidden forced-GC option present");
    }
    if criteria.constraints.no_forced_full_gc {
        if opt_bool(run, "no_forced_full_gc") != Some(true) {
            push("no_forced_full_gc not true");
        }
        match run.get("forced_full_gc_flags").and_then(Value::as_array) {
            Some(items) if items.is_empty() => {}
            _ => push("forced_full_gc_flags not empty"),
        }
    }

    if phase == "final" {
        let comp = run.get("compaction");
        let comp_ok = comp
            .map(|c| {
                c.get("observed").and_then(Value::as_bool) == Some(true)
                    && c.get("detected_events").and_then(Value::as_bool) == Some(true)
                    && c.get("events").and_then(Value::as_u64).unwrap_or(0) >= 1
                    && c.get("max_prompt_tokens_env").and_then(Value::as_u64)
                        == Some(expected_max_prompt_tokens)
            })
            .unwrap_or(false);
        if !comp_ok {
            push("compaction not observed/accounted in final arm");
        }
        if run.get("accounting").map(Value::is_object).unwrap_or(false) != true {
            push("separate accounting object missing");
        }
    } else if run.get("compaction").map(Value::is_object).unwrap_or(false) != true {
        push("compaction evidence missing");
    }

    let host_load_ok = run
        .get("host_load")
        .map(|h| {
            h.get("start").and_then(|s| s.get("load1")).and_then(Value::as_f64).is_some()
                && h.get("end").and_then(|s| s.get("load1")).and_then(Value::as_f64).is_some()
        })
        .unwrap_or(false);
    if !host_load_ok {
        push("host load not recorded at start and end");
    }

    let checks_ok = run
        .get("completion_checks")
        .map(|cc| {
            cc.get("ok").and_then(Value::as_bool) == Some(true)
                && cc
                    .get("errors")
                    .and_then(Value::as_array)
                    .map(|a| a.is_empty())
                    .unwrap_or(false)
                && cc
                    .get("checks")
                    .and_then(Value::as_object)
                    .map(|obj| obj.values().all(|v| v.as_bool() == Some(true)))
                    .unwrap_or(false)
        })
        .unwrap_or(false);
    if !checks_ok {
        push("python completion checks not all true");
    }

    if opt_f64(run, "elapsed_s").map(|v| v > 0.0).unwrap_or(false) != true {
        push("positive elapsed_s missing");
    }
    if opt_f64(run, "peak_pss_kib").map(|v| v > 0.0).unwrap_or(false) != true {
        push("positive peak_pss_kib missing");
    }
    errors
}

fn median(values: &mut [f64]) -> Option<f64> {
    if values.is_empty() {
        return None;
    }
    values.sort_by(|a, b| a.total_cmp(b));
    let n = values.len();
    if n % 2 == 1 {
        Some(values[n / 2])
    } else {
        Some((values[n / 2 - 1] + values[n / 2]) / 2.0)
    }
}

fn round6(value: f64) -> f64 {
    (value * 1_000_000.0).round() / 1_000_000.0
}

#[derive(Debug, Clone)]
struct CandidateMetric {
    name: String,
    node_options: Vec<String>,
    valid: bool,
    errors: Vec<String>,
    baseline_peak_pss_kib: Option<f64>,
    candidate_peak_pss_kib: Option<f64>,
    baseline_elapsed_s: Option<f64>,
    candidate_elapsed_s: Option<f64>,
    candidate_peak_rss_kib: Option<f64>,
    peak_pss_ratio: Option<f64>,
    memory_reduction_fraction: Option<f64>,
    elapsed_ratio: Option<f64>,
    added_elapsed_fraction: Option<f64>,
    meets_latency_cap: bool,
    meets_memory_target: bool,
    eligible_tier1: bool,
    eligible_tier2: bool,
    pair_order: Option<Vec<String>>,
    host_load: Option<Value>,
}

fn metric_json(m: &CandidateMetric) -> Value {
    json!({
        "name": m.name,
        "node_options": m.node_options,
        "valid": m.valid,
        "errors": m.errors,
        "baseline_peak_pss_kib": m.baseline_peak_pss_kib,
        "candidate_peak_pss_kib": m.candidate_peak_pss_kib,
        "baseline_elapsed_s": m.baseline_elapsed_s,
        "candidate_elapsed_s": m.candidate_elapsed_s,
        "candidate_peak_rss_kib": m.candidate_peak_rss_kib,
        "peak_pss_ratio": m.peak_pss_ratio.map(round6),
        "memory_reduction_fraction": m.memory_reduction_fraction.map(round6),
        "elapsed_ratio": m.elapsed_ratio.map(round6),
        "added_elapsed_fraction": m.added_elapsed_fraction.map(round6),
        "meets_latency_cap": m.meets_latency_cap,
        "meets_memory_target": m.meets_memory_target,
        "eligible_tier1": m.eligible_tier1,
        "eligible_tier2": m.eligible_tier2,
        "pair_order": m.pair_order,
        "host_load": m.host_load,
    })
}

fn compare_candidates(a: &CandidateMetric, b: &CandidateMetric) -> Ordering {
    let a_ratio = a.peak_pss_ratio.unwrap_or(f64::INFINITY);
    let b_ratio = b.peak_pss_ratio.unwrap_or(f64::INFINITY);
    a_ratio
        .total_cmp(&b_ratio)
        .then_with(|| {
            let a_elapsed = a.elapsed_ratio.unwrap_or(f64::INFINITY);
            let b_elapsed = b.elapsed_ratio.unwrap_or(f64::INFINITY);
            a_elapsed.total_cmp(&b_elapsed)
        })
        .then_with(|| {
            let a_rss = a.candidate_peak_rss_kib.unwrap_or(f64::INFINITY);
            let b_rss = b.candidate_peak_rss_kib.unwrap_or(f64::INFINITY);
            a_rss.total_cmp(&b_rss)
        })
        .then_with(|| a.name.cmp(&b.name))
}

fn select(
    criteria: &Criteria,
    criteria_sha: &str,
    input: &Value,
    input_sha: &str,
) -> Result<Value, String> {
    let runs = input
        .get("runs")
        .and_then(Value::as_array)
        .ok_or_else(|| "input runs array missing".to_string())?;
    let mut by_pair: HashMap<String, Vec<&Value>> = HashMap::new();
    for run in runs {
        let pair_id = opt_str(run, "pair_id")
            .ok_or_else(|| "run missing pair_id".to_string())?
            .to_string();
        by_pair.entry(pair_id).or_default().push(run);
    }
    let expected_pair_ids: BTreeSet<String> = criteria
        .screening
        .candidates
        .iter()
        .map(|c| format!("screen_{}", c.name))
        .collect();
    let unexpected_pair_ids: Vec<String> = by_pair
        .keys()
        .filter(|k| !expected_pair_ids.contains(*k))
        .cloned()
        .collect();

    let cap = criteria.screening.latency_cap_added_fraction;
    let target = criteria.screening.memory_target_reduction_fraction;
    let eps = 1e-9;
    let mut metrics: Vec<CandidateMetric> = Vec::new();

    for candidate in &criteria.screening.candidates {
        let pair_id = format!("screen_{}", candidate.name);
        let mut errors = Vec::new();
        let pair_runs = by_pair.get(&pair_id);
        let mut baseline_run: Option<&Value> = None;
        let mut candidate_run: Option<&Value> = None;
        let mut pair_order: Option<Vec<String>> = None;
        match pair_runs {
            None => errors.push("screening pair missing".to_string()),
            Some(list) => {
                if list.len() != 2 {
                    errors.push(format!("screening pair has {} runs, expected 2", list.len()));
                }
                for run in list {
                    match opt_str(run, "role") {
                        Some("baseline") => {
                            if baseline_run.is_some() {
                                errors.push("duplicate baseline run in pair".to_string());
                            }
                            baseline_run = Some(run);
                        }
                        Some("candidate") => {
                            if candidate_run.is_some() {
                                errors.push("duplicate candidate run in pair".to_string());
                            }
                            candidate_run = Some(run);
                        }
                        _ => errors.push("unknown or missing role in pair".to_string()),
                    }
                }
                let mut sorted = list.to_vec();
                sorted.sort_by_key(|r| {
                    r.get("order_position").and_then(Value::as_u64).unwrap_or(99)
                });
                if sorted.len() == 2 {
                    pair_order = Some(
                        sorted
                            .iter()
                            .map(|r| {
                                opt_str(r, "role")
                                    .unwrap_or("unknown")
                                    .to_string()
                            })
                            .collect(),
                    );
                }
            }
        }
        if let Some(b) = baseline_run {
            let opts: Vec<String> = b
                .get("node_options")
                .and_then(Value::as_array)
                .map(|a| {
                    a.iter()
                        .filter_map(|v| v.as_str().map(str::to_string))
                        .collect()
                })
                .unwrap_or_default();
            if opts != criteria.screening.baseline.node_options {
                errors.push("baseline node_options mismatch criteria".to_string());
            }
            if opt_str(b, "candidate") != Some(candidate.name.as_str()) {
                errors.push("baseline run candidate label mismatch".to_string());
            }
        }
        if let Some(c) = candidate_run {
            let opts: Vec<String> = c
                .get("node_options")
                .and_then(Value::as_array)
                .map(|a| {
                    a.iter()
                        .filter_map(|v| v.as_str().map(str::to_string))
                        .collect()
                })
                .unwrap_or_default();
            if opts != candidate.node_options {
                errors.push("candidate node_options mismatch criteria".to_string());
            }
            if opt_str(c, "candidate") != Some(candidate.name.as_str()) {
                errors.push("candidate run candidate label mismatch".to_string());
            }
        }
        if let Some(b) = baseline_run {
            for e in validate_run(
                b,
                criteria,
                "screening",
                criteria.screening.turns,
                criteria.screening.max_prompt_tokens_env,
            ) {
                errors.push(format!("baseline: {e}"));
            }
        }
        if let Some(c) = candidate_run {
            for e in validate_run(
                c,
                criteria,
                "screening",
                criteria.screening.turns,
                criteria.screening.max_prompt_tokens_env,
            ) {
                errors.push(format!("candidate: {e}"));
            }
        }

        let baseline_peak = baseline_run.and_then(|r| opt_f64(r, "peak_pss_kib"));
        let candidate_peak = candidate_run.and_then(|r| opt_f64(r, "peak_pss_kib"));
        let baseline_elapsed = baseline_run.and_then(|r| opt_f64(r, "elapsed_s"));
        let candidate_elapsed = candidate_run.and_then(|r| opt_f64(r, "elapsed_s"));
        let candidate_rss = candidate_run.and_then(|r| opt_f64(r, "peak_rss_kib"));
        let peak_ratio = match (baseline_peak, candidate_peak) {
            (Some(b), Some(c)) if b > 0.0 => Some(c / b),
            _ => None,
        };
        let memory_reduction = peak_ratio.map(|r| 1.0 - r);
        let elapsed_ratio = match (baseline_elapsed, candidate_elapsed) {
            (Some(b), Some(c)) if b > 0.0 => Some(c / b),
            _ => None,
        };
        let added_elapsed = elapsed_ratio.map(|r| r - 1.0);
        let valid = errors.is_empty()
            && baseline_peak.is_some()
            && candidate_peak.is_some()
            && baseline_elapsed.is_some()
            && candidate_elapsed.is_some()
            && peak_ratio.is_some()
            && elapsed_ratio.is_some();
        let meets_latency = added_elapsed
            .map(|a| a <= cap + eps)
            .unwrap_or(false);
        let meets_memory = memory_reduction
            .map(|r| r >= target - eps)
            .unwrap_or(false);
        let positive_memory = memory_reduction.map(|r| r > eps).unwrap_or(false);
        let eligible_tier1 = valid && meets_latency && meets_memory;
        let eligible_tier2 = valid && meets_latency && positive_memory;
        let host_load = json!({
            "baseline": baseline_run.and_then(|r| r.get("host_load")),
            "candidate": candidate_run.and_then(|r| r.get("host_load")),
        });
        metrics.push(CandidateMetric {
            name: candidate.name.clone(),
            node_options: candidate.node_options.clone(),
            valid,
            errors,
            baseline_peak_pss_kib: baseline_peak,
            candidate_peak_pss_kib: candidate_peak,
            baseline_elapsed_s: baseline_elapsed,
            candidate_elapsed_s: candidate_elapsed,
            candidate_peak_rss_kib: candidate_rss,
            peak_pss_ratio: peak_ratio,
            memory_reduction_fraction: memory_reduction,
            elapsed_ratio,
            added_elapsed_fraction: added_elapsed,
            meets_latency_cap: meets_latency,
            meets_memory_target: meets_memory,
            eligible_tier1,
            eligible_tier2,
            pair_order,
            host_load: Some(host_load),
        });
    }

    let tier1: Vec<CandidateMetric> = metrics
        .iter()
        .filter(|m| m.eligible_tier1)
        .cloned()
        .collect();
    let tier2: Vec<CandidateMetric> = metrics
        .iter()
        .filter(|m| m.eligible_tier2)
        .cloned()
        .collect();
    let package_unchanged = input
        .pointer("/package/unchanged")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    let input_valid = unexpected_pair_ids.is_empty() && package_unchanged;

    let (tier, selected_json) = if !input_valid {
        let reason = if !unexpected_pair_ids.is_empty() {
            "unexpected screening pair ids present; selecting default"
        } else {
            "package/engine tree not confirmed unchanged; selecting default"
        };
        (
            "tier3_default".to_string(),
            json!({
                "name": criteria.screening.baseline.name,
                "node_options": criteria.screening.baseline.node_options,
                "reason": reason,
            }),
        )
    } else if !tier1.is_empty() {
        let mut sorted = tier1;
        sorted.sort_by(compare_candidates);
        let w = &sorted[0];
        (
            "tier1_meets_both_targets".to_string(),
            json!({
                "name": w.name,
                "node_options": w.node_options,
                "paired_peak_pss_kib": w.candidate_peak_pss_kib,
                "baseline_peak_pss_kib": w.baseline_peak_pss_kib,
                "paired_elapsed_s": w.candidate_elapsed_s,
                "baseline_elapsed_s": w.baseline_elapsed_s,
                "peak_pss_ratio": w.peak_pss_ratio.map(round6),
                "memory_reduction_fraction": w.memory_reduction_fraction.map(round6),
                "elapsed_ratio": w.elapsed_ratio.map(round6),
                "added_elapsed_fraction": w.added_elapsed_fraction.map(round6),
                "reason": "lowest paired peak PSS ratio among valid candidates meeting both 25% memory reduction and 15% added-elapsed cap; tie-break lower elapsed ratio, lower peak RSS, lexicographic name",
            }),
        )
    } else if !tier2.is_empty() {
        let mut sorted = tier2;
        sorted.sort_by(compare_candidates);
        let w = &sorted[0];
        (
            "tier2_meets_latency_cap".to_string(),
            json!({
                "name": w.name,
                "node_options": w.node_options,
                "paired_peak_pss_kib": w.candidate_peak_pss_kib,
                "baseline_peak_pss_kib": w.baseline_peak_pss_kib,
                "paired_elapsed_s": w.candidate_elapsed_s,
                "baseline_elapsed_s": w.baseline_elapsed_s,
                "peak_pss_ratio": w.peak_pss_ratio.map(round6),
                "memory_reduction_fraction": w.memory_reduction_fraction.map(round6),
                "elapsed_ratio": w.elapsed_ratio.map(round6),
                "added_elapsed_fraction": w.added_elapsed_fraction.map(round6),
                "reason": "no valid candidate met both 25% memory target and 15% elapsed cap; chose lowest paired peak PSS ratio with positive memory reduction within 15% elapsed cap; tie-break lower elapsed ratio, lower peak RSS, lexicographic name",
            }),
        )
    } else {
        (
            "tier3_default".to_string(),
            json!({
                "name": criteria.screening.baseline.name,
                "node_options": criteria.screening.baseline.node_options,
                "reason": "no valid candidate had positive memory reduction within the 15% added-elapsed cap; selected default baseline with no extra options",
            }),
        )
    };

    let excluded: Vec<Value> = metrics
        .iter()
        .filter(|m| !m.valid)
        .map(|m| json!({"name": m.name, "errors": m.errors}))
        .collect();

    Ok(json!({
        "schema": "ozma-j12-policy-selection-v1",
        "phase": "selection",
        "criteria_sha256": criteria_sha,
        "input_sha256": input_sha,
        "criteria_schema": criteria.schema,
        "screening": {
            "turns": criteria.screening.turns,
            "lines_per_response": criteria.screening.lines_per_response,
            "max_prompt_tokens_env": criteria.screening.max_prompt_tokens_env,
            "baseline": criteria.screening.baseline,
            "latency_cap_added_fraction": criteria.screening.latency_cap_added_fraction,
            "memory_target_reduction_fraction": criteria.screening.memory_target_reduction_fraction,
            "tie_break": criteria.screening.tie_break,
            "rules": criteria.screening.rules,
        },
        "package_unchanged": package_unchanged,
        "unexpected_pair_ids": unexpected_pair_ids,
        "tier": tier,
        "selected": selected_json,
        "candidates": metrics.iter().map(metric_json).collect::<Vec<_>>(),
        "excluded": excluded,
        "constraints": {
            "no_forced_full_gc": criteria.constraints.no_forced_full_gc,
            "require_request_response_accounting": criteria.constraints.require_request_response_accounting,
            "native_ownership_claim": false,
            "live_release_claim": false,
        },
    }))
}

fn accounting_mismatch_fields(runs: &[&Value]) -> Vec<String> {
    let mut fields: BTreeSet<String> = BTreeSet::new();
    for run in runs {
        if let Some(obj) = run.get("accounting").and_then(Value::as_object) {
            for key in obj.keys() {
                fields.insert(key.clone());
            }
        }
    }
    let mut mismatched = Vec::new();
    for field in fields {
        let first = runs
            .first()
            .and_then(|r| r.get("accounting"))
            .and_then(|a| a.get(&field));
        let differing = runs.iter().skip(1).any(|r| {
            r.get("accounting").and_then(|a| a.get(&field)) != first
        });
        if differing {
            mismatched.push(field);
        }
    }
    mismatched
}

fn evaluate(
    criteria: &Criteria,
    criteria_sha: &str,
    input: &Value,
    input_sha: &str,
) -> Result<Value, String> {
    let runs = input
        .get("runs")
        .and_then(Value::as_array)
        .ok_or_else(|| "input runs array missing".to_string())?;
    let run_refs: Vec<&Value> = runs.iter().collect();
    let mut invalid_runs: Vec<Value> = Vec::new();
    let mut run_errors: HashMap<String, Vec<String>> = HashMap::new();
    for run in runs {
        let run_id = opt_str(run, "run_id").unwrap_or("unknown").to_string();
        let errors = validate_run(
            run,
            criteria,
            "final",
            criteria.final_cfg.turns,
            criteria.final_cfg.max_prompt_tokens_env,
        );
        if !errors.is_empty() {
            invalid_runs.push(json!({"run_id": run_id, "errors": errors.clone()}));
        }
        run_errors.insert(run_id, errors);
    }

    // Build pair lookup using criteria pair definitions.
    let mut pairs_json = Vec::new();
    let mut default_runs: Vec<&Value> = Vec::new();
    let mut selected_runs: Vec<&Value> = Vec::new();
    let mut pair_default_peaks = Vec::new();
    let mut pair_selected_peaks = Vec::new();
    let mut pair_default_elapsed = Vec::new();
    let mut pair_selected_elapsed = Vec::new();
    for pair_cfg in &criteria.final_cfg.pairs {
        let mut default_run: Option<&Value> = None;
        let mut selected_run: Option<&Value> = None;
        let mut pair_valid = true;
        for run in runs {
            if opt_str(run, "pair_id") != Some(pair_cfg.pair_id.as_str()) {
                continue;
            }
            match opt_str(run, "role") {
                Some("default") => {
                    if default_run.is_some() {
                        pair_valid = false;
                    }
                    default_run = Some(run);
                }
                Some("selected") => {
                    if selected_run.is_some() {
                        pair_valid = false;
                    }
                    selected_run = Some(run);
                }
                _ => pair_valid = false,
            }
        }
        // Check ordering matches criteria pair order.
        let observed_order = || -> Vec<String> {
            let mut list: Vec<&Value> = runs
                .iter()
                .filter(|r| opt_str(r, "pair_id") == Some(pair_cfg.pair_id.as_str()))
                .collect();
            list.sort_by_key(|r| r.get("order_position").and_then(Value::as_u64).unwrap_or(99));
            list.iter()
                .map(|r| opt_str(r, "role").unwrap_or("unknown").to_string())
                .collect()
        }();
        let order_matches = observed_order == pair_cfg.order;
        if default_run.is_none() || selected_run.is_none() || !order_matches {
            pair_valid = false;
        }
        // Node options checks: default must be empty; selected must match input selected or run's own consistent options.
        let input_selected_options: Vec<String> = input
            .pointer("/selected/node_options")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(|v| v.as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default();
        for (label, run) in [("default", default_run), ("selected", selected_run)] {
            if let Some(r) = run {
                let opts: Vec<String> = r
                    .get("node_options")
                    .and_then(Value::as_array)
                    .map(|a| {
                        a.iter()
                            .filter_map(|v| v.as_str().map(str::to_string))
                            .collect()
                    })
                    .unwrap_or_default();
                if label == "default" && !opts.is_empty() {
                    pair_valid = false;
                }
                if label == "selected" && opts != input_selected_options {
                    pair_valid = false;
                }
                let run_id = opt_str(r, "run_id").unwrap_or("unknown");
                if run_errors.get(run_id).map(|e| !e.is_empty()).unwrap_or(true) {
                    pair_valid = false;
                }
            }
        }

        let default_peak = default_run.and_then(|r| opt_f64(r, "peak_pss_kib"));
        let selected_peak = selected_run.and_then(|r| opt_f64(r, "peak_pss_kib"));
        let default_elapsed = default_run.and_then(|r| opt_f64(r, "elapsed_s"));
        let selected_elapsed = selected_run.and_then(|r| opt_f64(r, "elapsed_s"));
        let peak_ratio = match (default_peak, selected_peak) {
            (Some(d), Some(s)) if d > 0.0 => Some(s / d),
            _ => None,
        };
        let elapsed_ratio = match (default_elapsed, selected_elapsed) {
            (Some(d), Some(s)) if d > 0.0 => Some(s / d),
            _ => None,
        };
        if let Some(d) = default_run {
            default_runs.push(d);
            if let Some(v) = default_peak {
                pair_default_peaks.push(v);
            }
            if let Some(v) = default_elapsed {
                pair_default_elapsed.push(v);
            }
        }
        if let Some(s) = selected_run {
            selected_runs.push(s);
            if let Some(v) = selected_peak {
                pair_selected_peaks.push(v);
            }
            if let Some(v) = selected_elapsed {
                pair_selected_elapsed.push(v);
            }
        }
        pairs_json.push(json!({
            "pair_id": pair_cfg.pair_id,
            "expected_order": pair_cfg.order,
            "observed_order": observed_order,
            "order_matches": order_matches,
            "valid": pair_valid,
            "default_run_id": default_run.and_then(|r| opt_str(r, "run_id")),
            "selected_run_id": selected_run.and_then(|r| opt_str(r, "run_id")),
            "default_peak_pss_kib": default_peak,
            "selected_peak_pss_kib": selected_peak,
            "peak_pss_ratio": peak_ratio.map(round6),
            "memory_reduction_fraction": peak_ratio.map(|r| round6(1.0 - r)),
            "default_elapsed_s": default_elapsed,
            "selected_elapsed_s": selected_elapsed,
            "elapsed_ratio": elapsed_ratio.map(round6),
            "added_elapsed_fraction": elapsed_ratio.map(|r| round6(r - 1.0)),
        }));
    }

    let mut flattened_sequence = Vec::new();
    for pair in &criteria.final_cfg.pairs {
        for role in &pair.order {
            flattened_sequence.push(role.clone());
        }
    }
    if flattened_sequence != criteria.final_cfg.sequence {
        return Err("criteria final sequence does not match pair orders".to_string());
    }
    let _ = criteria.final_cfg.lines_per_response;
    let total_expected_runs: usize = criteria
        .final_cfg
        .pairs
        .iter()
        .map(|p| p.order.len())
        .sum();
    let unexpected_run_count = runs.len() != total_expected_runs;
    let duplicate_role_count = default_runs.len() != criteria.final_cfg.pairs.len()
        || selected_runs.len() != criteria.final_cfg.pairs.len();

    let arm_stats = |subset: &[&Value]| -> Value {
        let mut peaks: Vec<f64> = subset
            .iter()
            .filter_map(|r| opt_f64(r, "peak_pss_kib"))
            .collect();
        let mut elapsed: Vec<f64> = subset
            .iter()
            .filter_map(|r| opt_f64(r, "elapsed_s"))
            .collect();
        let mut rss: Vec<f64> = subset
            .iter()
            .filter_map(|r| opt_f64(r, "peak_rss_kib"))
            .collect();
        let mut last_pss: Vec<f64> = subset
            .iter()
            .filter_map(|r| opt_f64(r, "last_turn_pss_kib"))
            .collect();
        let mut peaks_sorted = peaks.clone();
        peaks_sorted.sort_by(|a, b| a.total_cmp(b));
        let mut elapsed_sorted = elapsed.clone();
        elapsed_sorted.sort_by(|a, b| a.total_cmp(b));
        json!({
            "run_count": subset.len(),
            "peak_pss_kib_values": peaks_sorted,
            "peak_pss_kib_median": median(&mut peaks),
            "elapsed_s_values": elapsed_sorted,
            "elapsed_s_median": median(&mut elapsed),
            "peak_rss_kib_values": rss,
            "peak_rss_kib_median": median(&mut rss),
            "last_turn_pss_kib_values": last_pss,
            "last_turn_pss_kib_median": median(&mut last_pss),
        })
    };
    let default_stats = arm_stats(&default_runs);
    let selected_stats = arm_stats(&selected_runs);
    let default_peak_median = default_stats
        .get("peak_pss_kib_median")
        .and_then(Value::as_f64);
    let selected_peak_median = selected_stats
        .get("peak_pss_kib_median")
        .and_then(Value::as_f64);
    let default_elapsed_median = default_stats
        .get("elapsed_s_median")
        .and_then(Value::as_f64);
    let selected_elapsed_median = selected_stats
        .get("elapsed_s_median")
        .and_then(Value::as_f64);
    let median_peak_ratio = match (default_peak_median, selected_peak_median) {
        (Some(d), Some(s)) if d > 0.0 => Some(s / d),
        _ => None,
    };
    let median_memory_reduction = median_peak_ratio.map(|r| 1.0 - r);
    let median_elapsed_ratio = match (default_elapsed_median, selected_elapsed_median) {
        (Some(d), Some(s)) if d > 0.0 => Some(s / d),
        _ => None,
    };
    let median_added_elapsed = median_elapsed_ratio.map(|r| r - 1.0);

    let mut pair_peak_ratios: Vec<f64> = pairs_json
        .iter()
        .filter_map(|p| p.get("peak_pss_ratio").and_then(Value::as_f64))
        .collect();
    let mut pair_elapsed_ratios: Vec<f64> = pairs_json
        .iter()
        .filter_map(|p| p.get("elapsed_ratio").and_then(Value::as_f64))
        .collect();
    let pair_peak_median = median(&mut pair_peak_ratios);
    let pair_elapsed_median = median(&mut pair_elapsed_ratios);

    let all_runs_valid = invalid_runs.is_empty()
        && !unexpected_run_count
        && !duplicate_role_count
        && pairs_json
            .iter()
            .all(|p| p.get("valid").and_then(Value::as_bool) == Some(true));
    let accounting_identical = if criteria
        .final_cfg
        .require_identical_markers_request_compaction_accounting
    {
        accounting_mismatch_fields(&run_refs).is_empty()
    } else {
        true
    };
    let accounting_mismatch = accounting_mismatch_fields(&run_refs);
    let all_clean_exit = !criteria.final_cfg.require_clean_exit
        || runs.iter().all(|r| {
            r.get("close")
                .map(|c| {
                    c.get("clean").and_then(Value::as_bool) == Some(true)
                        && c.get("method").and_then(Value::as_str) == Some("/exit")
                        && c.get("exit_status").and_then(Value::as_i64) == Some(0)
                        && c.get("signal").map(Value::is_null).unwrap_or(false)
                })
                .unwrap_or(false)
        });
    let all_no_tool_grants = !criteria.final_cfg.require_no_tool_grants
        || runs.iter().all(|r| {
            matches!(r.get("tool_grants").and_then(Value::as_array), Some(a) if a.is_empty())
        });
    let compaction_all = !criteria.final_cfg.require_compaction_observed
        || runs.iter().all(|r| {
            r.get("compaction")
                .map(|c| {
                    c.get("observed").and_then(Value::as_bool) == Some(true)
                        && c.get("detected_events").and_then(Value::as_bool) == Some(true)
                        && c.get("events").and_then(Value::as_u64).unwrap_or(0) >= 1
                })
                .unwrap_or(false)
        });
    let eps = 1e-9;
    let target_met = median_memory_reduction
        .map(|r| r >= criteria.final_cfg.target_peak_pss_reduction_fraction - eps)
        .unwrap_or(false);
    let latency_met = median_added_elapsed
        .map(|a| a <= criteria.final_cfg.max_added_elapsed_fraction + eps)
        .unwrap_or(false);
    let pass_targets = all_runs_valid
        && accounting_identical
        && all_clean_exit
        && all_no_tool_grants
        && compaction_all
        && target_met
        && latency_met;

    let selected_name = input
        .pointer("/selected/name")
        .and_then(Value::as_str)
        .unwrap_or("selected");
    let selected_options = input
        .pointer("/selected/node_options")
        .cloned()
        .unwrap_or_else(|| json!([]));

    Ok(json!({
        "schema": "ozma-j12-policy-final-evaluation-v1",
        "phase": "final_evaluation",
        "criteria_sha256": criteria_sha,
        "input_sha256": input_sha,
        "selected_mode": {
            "name": selected_name,
            "node_options": selected_options,
            "default_node_options": [],
        },
        "runs_total": runs.len(),
        "runs_expected": total_expected_runs,
        "unexpected_run_count": unexpected_run_count,
        "duplicate_role_count": duplicate_role_count,
        "pairs": pairs_json,
        "default": default_stats,
        "selected": selected_stats,
        "comparison": {
            "median_peak_pss_ratio": median_peak_ratio.map(round6),
            "median_peak_pss_reduction_fraction": median_memory_reduction.map(round6),
            "median_elapsed_ratio": median_elapsed_ratio.map(round6),
            "median_added_elapsed_fraction": median_added_elapsed.map(round6),
            "paired_peak_pss_ratio_median": pair_peak_median.map(round6),
            "paired_memory_reduction_fraction_median": pair_peak_median.map(|r| round6(1.0 - r)),
            "paired_elapsed_ratio_median": pair_elapsed_median.map(round6),
            "paired_added_elapsed_fraction_median": pair_elapsed_median.map(|r| round6(r - 1.0)),
        },
        "checks": {
            "all_runs_valid": all_runs_valid,
            "all_clean_exit": all_clean_exit,
            "all_no_tool_grants": all_no_tool_grants,
            "compaction_observed_all": compaction_all,
            "accounting_identical": accounting_identical,
            "accounting_mismatch_fields": accounting_mismatch,
            "target_memory_reduction_fraction": criteria.final_cfg.target_peak_pss_reduction_fraction,
            "target_memory_reduction_met": target_met,
            "max_added_elapsed_fraction": criteria.final_cfg.max_added_elapsed_fraction,
            "target_latency_cap_met": latency_met,
            "pass_targets": pass_targets,
        },
        "invalid_runs": invalid_runs,
        "constraints": {
            "no_forced_full_gc": criteria.constraints.no_forced_full_gc,
            "require_request_response_accounting": criteria.constraints.require_request_response_accounting,
            "native_ownership_claim": false,
            "live_release_claim": false,
        },
    }))
}

fn usage() -> String {
    "usage:\n  j12-policy-select select --criteria criteria.json --input screening_runs.json --output selection.json\n  j12-policy-select evaluate --criteria criteria.json --input final_runs.json --output final_evaluation.json".to_string()
}

fn run_cli(args: &[String]) -> Result<(), String> {
    if args.is_empty() {
        return Err(usage());
    }
    let command = args[0].as_str();
    let mut criteria_path: Option<String> = None;
    let mut input_path: Option<String> = None;
    let mut output_path: Option<String> = None;
    let mut idx = 1;
    while idx < args.len() {
        match args[idx].as_str() {
            "--criteria" => {
                idx += 1;
                criteria_path = args.get(idx).cloned();
            }
            "--input" => {
                idx += 1;
                input_path = args.get(idx).cloned();
            }
            "--output" => {
                idx += 1;
                output_path = args.get(idx).cloned();
            }
            other => return Err(format!("unknown argument: {other}\n{}", usage())),
        }
        idx += 1;
    }
    let criteria_path = criteria_path.ok_or_else(|| format!("--criteria required\n{}", usage()))?;
    let input_path = input_path.ok_or_else(|| format!("--input required\n{}", usage()))?;
    let output_path = output_path.ok_or_else(|| format!("--output required\n{}", usage()))?;
    let criteria_bytes = fs::read(&criteria_path)
        .map_err(|e| format!("failed to read criteria: {e}"))?;
    let criteria_sha = sha256_hex(&criteria_bytes);
    let criteria: Criteria = serde_json::from_slice(&criteria_bytes)
        .map_err(|e| format!("invalid criteria json: {e}"))?;
    let input_bytes = fs::read(&input_path).map_err(|e| format!("failed to read input: {e}"))?;
    let input_sha = sha256_hex(&input_bytes);
    let input: Value = serde_json::from_slice(&input_bytes)
        .map_err(|e| format!("invalid input json: {e}"))?;
    if let Some(expected) = input.get("criteria_sha256").and_then(Value::as_str) {
        if expected != criteria_sha {
            return Err(format!(
                "input criteria_sha256 {expected} does not match criteria file hash {criteria_sha}"
            ));
        }
    } else {
        return Err("input missing criteria_sha256".to_string());
    }
    let result = match command {
        "select" => select(&criteria, &criteria_sha, &input, &input_sha)?,
        "evaluate" => evaluate(&criteria, &criteria_sha, &input, &input_sha)?,
        other => return Err(format!("unknown command: {other}\n{}", usage())),
    };
    if let Some(parent) = Path::new(&output_path).parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent).map_err(|e| format!("failed to create output dir: {e}"))?;
        }
    }
    let text = serde_json::to_string_pretty(&result)
        .map_err(|e| format!("failed to serialize output: {e}"))?;
    fs::write(&output_path, format!("{text}\n"))
        .map_err(|e| format!("failed to write output: {e}"))?;
    match command {
        "select" => println!(
            "selected={} tier={} options={}",
            result
                .pointer("/selected/name")
                .and_then(Value::as_str)
                .unwrap_or("?"),
            result
                .get("tier")
                .and_then(Value::as_str)
                .unwrap_or("?"),
            result
                .pointer("/selected/node_options")
                .map(|v| v.to_string())
                .unwrap_or_else(|| "[]".to_string()),
        ),
        _ => println!(
            "pass_targets={} memory_reduction={} added_elapsed={} accounting_identical={}",
            result
                .pointer("/checks/pass_targets")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            result
                .pointer("/comparison/median_peak_pss_reduction_fraction")
                .map(|v| v.to_string())
                .unwrap_or_else(|| "null".to_string()),
            result
                .pointer("/comparison/median_added_elapsed_fraction")
                .map(|v| v.to_string())
                .unwrap_or_else(|| "null".to_string()),
            result
                .pointer("/checks/accounting_identical")
                .and_then(Value::as_bool)
                .unwrap_or(false),
        ),
    }
    Ok(())
}

fn main() -> ExitCode {
    let args: Vec<String> = env::args().skip(1).collect();
    match run_cli(&args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("{message}");
            ExitCode::from(2)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn real_criteria() -> Criteria {
        let raw = include_str!("../../criteria.json");
        serde_json::from_str(raw).expect("criteria json")
    }

    fn valid_run(name: &str, role: &str, pair_id: &str, order_position: u64) -> Value {
        let options: Vec<String> = if role == "baseline" || name == "default" {
            vec![]
        } else {
            match name {
                "hgp20" => vec!["--heap-growing-percent=20".to_string()],
                "hgp50" => vec!["--heap-growing-percent=50".to_string()],
                "mss8" => vec!["--max-semi-space-size=8".to_string()],
                "mss4" => vec!["--max-semi-space-size=4".to_string()],
                "hgp20_mss8" => vec![
                    "--heap-growing-percent=20".to_string(),
                    "--max-semi-space-size=8".to_string(),
                ],
                "hgp50_mss8" => vec![
                    "--heap-growing-percent=50".to_string(),
                    "--max-semi-space-size=8".to_string(),
                ],
                "optimize" => vec!["--optimize-for-size".to_string()],
                _ => vec![],
            }
        };
        json!({
            "run_id": format!("{pair_id}_{role}"),
            "candidate": name,
            "role": role,
            "phase": "screening",
            "pair_id": pair_id,
            "order_position": order_position,
            "node_options": options,
            "completed": true,
            "timed_out": false,
            "failure": null,
            "turns_requested": 20,
            "turns_completed": 20,
            "observed_output_markers": 20,
            "missing_markers": [],
            "max_prompt_tokens_env": 1_000_000,
            "elapsed_s": 10.0,
            "peak_pss_kib": 1000.0,
            "peak_rss_kib": 1100.0,
            "last_turn_pss_kib": 900.0,
            "counts_distinct": {
                "request_count_ok": true,
                "response_count_ok": true,
                "output_marker_count_ok": true,
                "provider_request_count": 20,
                "server_response_count": 20,
            },
            "request_markers_in_provider_bodies": true,
            "response_markers_in_server_responses": true,
            "visible_marker_checks_ok": true,
            "tool_grants": [],
            "credentials": {
                "github_token_env": false,
                "provider_api_key_env": false,
                "provider_bearer_token_env": false,
            },
            "network": {
                "interfaces": ["lo"],
                "default_route_present": false,
                "external_connect": "denied",
                "loopback_connect": "allowed",
            },
            "workspace": {
                "empty_at_start": true,
                "session_only_folder_confirmation": true,
                "workdir_unchanged": true,
                "trusted_folder_persisted": false,
                "disposable_cleaned": true,
            },
            "process_evidence": {
                "loader_seen": true,
                "app_child_seen": true,
                "loader_has_options": true,
                "app_child_has_options": true,
            },
            "no_forced_full_gc": true,
            "forced_full_gc_flags": [],
            "compaction": {"observed": false, "detected_events": false, "events": 0},
            "close": {"clean": true, "method": "/exit", "exit_status": 0, "signal": null},
            "host_load": {
                "start": {"load1": 5.0},
                "end": {"load1": 5.1},
            },
            "completion_checks": {
                "ok": true,
                "errors": [],
                "checks": {
                    "completed": true,
                    "clean_exit": true,
                    "all_markers": true,
                    "counts_exact": true,
                    "prompt_markers": true,
                    "response_markers": true,
                    "visible_markers": true,
                    "token_ceiling_1m": true,
                    "no_tool_grants": true,
                    "no_credentials": true,
                    "loopback_only": true,
                    "workspace_clean": true,
                    "child_inheritance": true,
                    "no_forced_full_gc": true,
                    "compaction_recorded": true,
                    "host_load_recorded": true
                }
            },
        })
    }

    fn set_metric(run: &mut Value, peak: f64, elapsed: f64) {
        run["peak_pss_kib"] = json!(peak);
        run["elapsed_s"] = json!(elapsed);
    }

    fn screening_input(pairs: Vec<(Value, Value)>, package_unchanged: bool) -> Value {
        let mut runs = Vec::new();
        for (a, b) in pairs {
            runs.push(a);
            runs.push(b);
        }
        json!({
            "criteria_sha256": "placeholder",
            "package": {"unchanged": package_unchanged},
            "runs": runs,
        })
    }

    #[test]
    fn tier1_prefers_memory_winner_discards_slow_candidate_and_invalid() {
        let criteria = real_criteria();
        let mut base = valid_run("hgp20", "baseline", "screen_hgp20", 1);
        set_metric(&mut base, 1000.0, 10.0);
        let mut cand = valid_run("hgp20", "candidate", "screen_hgp20", 2);
        set_metric(&mut cand, 700.0, 11.0); // 30% lower, +10% time -> tier1

        let mut base2 = valid_run("mss8", "candidate", "screen_mss8", 1);
        set_metric(&mut base2, 1000.0, 10.0);
        let mut cand2 = valid_run("mss8", "baseline", "screen_mss8", 2);
        set_metric(&mut cand2, 500.0, 20.0); // 50% lower, +100% time -> excluded
        let input = screening_input(vec![(base, cand), (base2, cand2)], true);
        let out = select(&criteria, "sha", &input, "inputsha").unwrap();
        assert_eq!(out["tier"], "tier1_meets_both_targets");
        assert_eq!(out["selected"]["name"], "hgp20");
        assert_eq!(out["selected"]["node_options"], json!(["--heap-growing-percent=20"]));
    }

    #[test]
    fn tier2_when_memory_below_25_but_latency_ok() {
        let criteria = real_criteria();
        let mut base = valid_run("hgp20_mss8", "baseline", "screen_hgp20_mss8", 1);
        set_metric(&mut base, 1000.0, 10.0);
        let mut cand = valid_run("hgp20_mss8", "candidate", "screen_hgp20_mss8", 2);
        set_metric(&mut cand, 850.0, 10.5); // 15% lower, +5%
        let input = screening_input(vec![(base, cand)], true);
        let out = select(&criteria, "sha", &input, "inputsha").unwrap();
        assert_eq!(out["tier"], "tier2_meets_latency_cap");
        assert_eq!(out["selected"]["name"], "hgp20_mss8");
    }

    #[test]
    fn tier3_default_when_all_exceed_latency_or_no_reduction() {
        let criteria = real_criteria();
        let mut base = valid_run("hgp20", "baseline", "screen_hgp20", 1);
        set_metric(&mut base, 1000.0, 10.0);
        let mut cand = valid_run("hgp20", "candidate", "screen_hgp20", 2);
        set_metric(&mut cand, 400.0, 15.0); // +50% time -> not eligible
        let input = screening_input(vec![(base, cand)], true);
        let out = select(&criteria, "sha", &input, "inputsha").unwrap();
        assert_eq!(out["tier"], "tier3_default");
        assert_eq!(out["selected"]["name"], "default");
        assert_eq!(out["selected"]["node_options"], json!([]));
    }

    #[test]
    fn invalid_and_forced_gc_excluded() {
        let criteria = real_criteria();
        let mut base = valid_run("hgp20", "baseline", "screen_hgp20", 1);
        set_metric(&mut base, 1000.0, 10.0);
        let mut cand = valid_run("hgp20", "candidate", "screen_hgp20", 2);
        set_metric(&mut cand, 500.0, 10.0);
        cand["node_options"] = json!(["--expose-gc"]);
        cand["forced_full_gc_flags"] = json!(["--expose-gc"]);
        cand["no_forced_full_gc"] = json!(false);
        let input = screening_input(vec![(base, cand)], true);
        let out = select(&criteria, "sha", &input, "inputsha").unwrap();
        assert_eq!(out["tier"], "tier3_default");
        let excluded = out["excluded"].as_array().unwrap();
        let entry = excluded
            .iter()
            .find(|e| e["name"] == "hgp20")
            .expect("hgp20 excluded");
        let errors = entry["errors"].to_string();
        assert!(errors.contains("forced-GC") || errors.contains("forced"));
        assert!(excluded.iter().any(|e| e["name"] == "optimize"));
    }

    #[test]
    fn median_averages_even_samples() {
        let mut vals = vec![10.0, 20.0];
        assert_eq!(median(&mut vals), Some(15.0));
        let mut odd = vec![30.0, 10.0, 20.0];
        assert_eq!(median(&mut odd), Some(20.0));
    }

    fn final_run(role: &str, pair: &str, pos: u64, peak: f64, elapsed: f64, accounting: Value) -> Value {
        let mut run = valid_run(
            if role == "default" { "default" } else { "hgp20" },
            role,
            pair,
            pos,
        );
        run["phase"] = json!("final");
        run["turns_requested"] = json!(100);
        run["turns_completed"] = json!(100);
        run["observed_output_markers"] = json!(100);
        run["counts_distinct"]["provider_request_count"] = json!(101);
        run["counts_distinct"]["server_response_count"] = json!(101);
        run["compaction"] = json!({
            "observed": true,
            "detected_events": true,
            "events": 2,
            "max_prompt_tokens_env": 1_000_000,
        });
        run["accounting"] = accounting;
        set_metric(&mut run, peak, elapsed);
        run
    }

    #[test]
    fn evaluate_accepts_abba_and_reports_medians() {
        let criteria = real_criteria();
        let acct = json!({"provider_request_count": 101, "missing_markers": []});
        let input = json!({
            "criteria_sha256": "placeholder",
            "selected": {"name": "hgp20", "node_options": ["--heap-growing-percent=20"]},
            "runs": [
                final_run("default", "pair1", 1, 1000.0, 100.0, acct.clone()),
                final_run("selected", "pair1", 2, 700.0, 110.0, acct.clone()),
                final_run("selected", "pair2", 1, 720.0, 112.0, acct.clone()),
                final_run("default", "pair2", 2, 1040.0, 104.0, acct.clone()),
            ],
        });
        let out = evaluate(&criteria, "sha", &input, "inputsha").unwrap();
        assert_eq!(out["checks"]["all_runs_valid"], true);
        assert_eq!(out["checks"]["accounting_identical"], true);
        assert_eq!(out["checks"]["pass_targets"], true);
        assert_eq!(out["default"]["peak_pss_kib_median"], 1020.0);
        assert_eq!(out["selected"]["peak_pss_kib_median"], 710.0);
        assert_eq!(out["pairs"][1]["observed_order"], json!(["selected", "default"]));
    }

    #[test]
    fn evaluate_rejects_accounting_mismatch() {
        let criteria = real_criteria();
        let acct1 = json!({"provider_request_count": 101});
        let acct2 = json!({"provider_request_count": 102});
        let input = json!({
            "criteria_sha256": "placeholder",
            "selected": {"name": "hgp20", "node_options": ["--heap-growing-percent=20"]},
            "runs": [
                final_run("default", "pair1", 1, 1000.0, 100.0, acct1.clone()),
                final_run("selected", "pair1", 2, 700.0, 110.0, acct2.clone()),
                final_run("selected", "pair2", 1, 720.0, 112.0, acct1.clone()),
                final_run("default", "pair2", 2, 1040.0, 104.0, acct1.clone()),
            ],
        });
        let out = evaluate(&criteria, "sha", &input, "inputsha").unwrap();
        assert_eq!(out["checks"]["accounting_identical"], false);
        assert_eq!(out["checks"]["pass_targets"], false);
        assert_eq!(
            out["checks"]["accounting_mismatch_fields"],
            json!(["provider_request_count"])
        );
    }

    #[test]
    fn evaluate_fails_wrong_order() {
        let criteria = real_criteria();
        let acct = json!({"provider_request_count": 101});
        let input = json!({
            "criteria_sha256": "placeholder",
            "selected": {"name": "hgp20", "node_options": ["--heap-growing-percent=20"]},
            "runs": [
                final_run("selected", "pair1", 1, 700.0, 110.0, acct.clone()),
                final_run("selected", "pair1", 2, 700.0, 110.0, acct.clone()),
                final_run("default", "pair2", 1, 1000.0, 100.0, acct.clone()),
                final_run("default", "pair2", 2, 1000.0, 100.0, acct.clone()),
            ],
        });
        let out = evaluate(&criteria, "sha", &input, "inputsha").unwrap();
        assert_eq!(out["checks"]["all_runs_valid"], false);
        assert_eq!(out["checks"]["pass_targets"], false);
    }
}
