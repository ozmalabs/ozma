//! Conservative offline placement selector for paired benchmark candidates.
//!
//! The selector is advisory only. It never authorizes or applies a placement.

use serde::{Deserialize, Serialize};

/// Raw request read from stdin.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Request {
    pub sessions: u64,
    pub candidates: Vec<CandidateInput>,
}

/// One benchmark candidate with paired wall-time samples.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CandidateInput {
    pub name: String,
    pub qualified: bool,
    pub wall_ms: Vec<f64>,
    pub acquire_ms: f64,
    pub bridge_ms: f64,
}

/// One candidate summary in the advisory decision.
#[derive(Debug, Serialize)]
pub struct CandidateReport {
    pub name: String,
    pub qualified: bool,
    pub pairs: usize,
    pub eligible: bool,
    pub selected: bool,
    pub amortized_acquire_ms: f64,
    pub bridge_ms: f64,
    pub baseline_median_ms: f64,
    pub candidate_median_ms: f64,
    pub median_pair_saving_ms: f64,
    pub conservative_pair_saving_ms: f64,
    pub conservative_pair_saving_pct: f64,
    pub reason: String,
}

/// Advisory placement decision. There is deliberately no authorization field.
#[derive(Debug, Serialize)]
pub struct Decision {
    pub selected: String,
    pub baseline: String,
    pub sessions: u64,
    pub advisory_only: bool,
    pub reason: String,
    pub selected_median_ms: f64,
    pub candidates: Vec<CandidateReport>,
}

struct CandidateStats {
    name: String,
    qualified: bool,
    eligible: bool,
    conservative_saving_ms: f64,
    report: CandidateReport,
}

fn finite_nonnegative(value: f64, field: &str) -> Result<(), String> {
    if !value.is_finite() {
        return Err(format!("{field} must be finite"));
    }
    if value < 0.0 {
        return Err(format!("{field} must be nonnegative"));
    }
    Ok(())
}

fn validate(request: &Request) -> Result<usize, String> {
    if request.sessions == 0 {
        return Err("sessions must be at least 1".to_string());
    }
    if request.candidates.is_empty() {
        return Err("candidates must not be empty".to_string());
    }

    let mut original_index = None;
    let mut seen = std::collections::BTreeSet::new();
    for (index, candidate) in request.candidates.iter().enumerate() {
        if candidate.name.trim().is_empty() {
            return Err(format!("candidate[{index}].name must not be empty"));
        }
        if !seen.insert(candidate.name.as_str()) {
            return Err(format!("duplicate candidate name: {}", candidate.name));
        }
        if candidate.wall_ms.is_empty() {
            return Err(format!("{}: wall_ms must not be empty", candidate.name));
        }
        finite_nonnegative(
            candidate.acquire_ms,
            &format!("{}.acquire_ms", candidate.name),
        )?;
        finite_nonnegative(
            candidate.bridge_ms,
            &format!("{}.bridge_ms", candidate.name),
        )?;
        for (trial, &wall) in candidate.wall_ms.iter().enumerate() {
            finite_nonnegative(wall, &format!("{}.wall_ms[{trial}]", candidate.name))?;
        }
        if candidate.name == "original" {
            if !candidate.qualified {
                return Err("original candidate must be qualified".to_string());
            }
            original_index = Some(index);
        }
    }

    let original_index =
        original_index.ok_or_else(|| "missing required original candidate".to_string())?;
    let baseline_pairs = request.candidates[original_index].wall_ms.len();
    for candidate in &request.candidates {
        if candidate.wall_ms.len() != baseline_pairs {
            return Err(format!(
                "{}: wall_ms has {} samples, original has {baseline_pairs}",
                candidate.name,
                candidate.wall_ms.len()
            ));
        }
    }
    Ok(original_index)
}

fn effective_costs(candidate: &CandidateInput, sessions: u64) -> Result<Vec<f64>, String> {
    let amortized = candidate.acquire_ms / sessions as f64;
    if !amortized.is_finite() {
        return Err(format!(
            "{}: amortized acquisition is not finite",
            candidate.name
        ));
    }
    candidate
        .wall_ms
        .iter()
        .enumerate()
        .map(|(trial, &wall)| {
            let total = wall + amortized + candidate.bridge_ms;
            if !total.is_finite() {
                return Err(format!(
                    "{}: effective cost overflow at wall_ms[{trial}]",
                    candidate.name
                ));
            }
            Ok(total)
        })
        .collect()
}

fn median(values: &[f64]) -> f64 {
    let mut sorted = values.to_vec();
    sorted.sort_by(f64::total_cmp);
    let middle = sorted.len() / 2;
    if sorted.len().is_multiple_of(2) {
        (sorted[middle - 1] + sorted[middle]) / 2.0
    } else {
        sorted[middle]
    }
}

/// Evaluate a parsed request and return an advisory decision.
pub fn evaluate(request: &Request) -> Result<Decision, String> {
    let original_index = validate(request)?;
    let original = &request.candidates[original_index];
    let baseline_costs = effective_costs(original, request.sessions)?;
    let baseline_median = median(&baseline_costs);
    let pairs = baseline_costs.len();

    let mut stats = Vec::with_capacity(request.candidates.len());
    for (index, candidate) in request.candidates.iter().enumerate() {
        let costs = effective_costs(candidate, request.sessions)?;
        let candidate_median = median(&costs);
        let mut savings = Vec::with_capacity(pairs);
        let mut percentages = Vec::with_capacity(pairs);
        for (base, cand) in baseline_costs.iter().zip(&costs) {
            let saving = base - cand;
            if !saving.is_finite() {
                return Err(format!("{}: paired saving is not finite", candidate.name));
            }
            let percentage = if *base > 0.0 {
                saving / base * 100.0
            } else if saving > 0.0 {
                100.0
            } else if saving == 0.0 {
                0.0
            } else {
                -100.0
            };
            if !percentage.is_finite() {
                return Err(format!(
                    "{}: paired saving percentage is not finite",
                    candidate.name
                ));
            }
            savings.push(saving);
            percentages.push(percentage);
        }
        let median_saving = median(&savings);
        let conservative_saving = savings.iter().copied().fold(f64::INFINITY, f64::min);
        let conservative_pct = percentages.iter().copied().fold(f64::INFINITY, f64::min);

        let original_candidate = index == original_index;
        let (eligible, reason) = if original_candidate {
            (false, "baseline".to_string())
        } else if !candidate.qualified {
            (false, "not qualified".to_string())
        } else if pairs < 2 {
            (false, "insufficient paired samples".to_string())
        } else if conservative_saving > 0.0 {
            (true, "conservative paired advantage".to_string())
        } else {
            (false, "no conservative paired advantage".to_string())
        };

        let report = CandidateReport {
            name: candidate.name.clone(),
            qualified: candidate.qualified,
            pairs,
            eligible,
            selected: false,
            amortized_acquire_ms: candidate.acquire_ms / request.sessions as f64,
            bridge_ms: candidate.bridge_ms,
            baseline_median_ms: baseline_median,
            candidate_median_ms: candidate_median,
            median_pair_saving_ms: median_saving,
            conservative_pair_saving_ms: conservative_saving,
            conservative_pair_saving_pct: conservative_pct,
            reason,
        };
        stats.push(CandidateStats {
            name: candidate.name.clone(),
            qualified: candidate.qualified,
            eligible,
            conservative_saving_ms: conservative_saving,
            report,
        });
    }

    let mut selected_index = original_index;
    let mut selected_saving = 0.0;
    for (index, candidate) in stats.iter().enumerate() {
        if candidate.eligible
            && candidate.qualified
            && candidate.conservative_saving_ms > selected_saving
        {
            selected_index = index;
            selected_saving = candidate.conservative_saving_ms;
        }
    }

    for (index, candidate) in stats.iter_mut().enumerate() {
        candidate.report.selected = index == selected_index;
    }
    let selected = stats[selected_index].name.clone();
    let selected_median = stats[selected_index].report.candidate_median_ms;
    let reason = if selected_index == original_index {
        "original retained".to_string()
    } else {
        "conservative paired advantage".to_string()
    };

    Ok(Decision {
        selected,
        baseline: "original".to_string(),
        sessions: request.sessions,
        advisory_only: true,
        reason,
        selected_median_ms: selected_median,
        candidates: stats.into_iter().map(|item| item.report).collect(),
    })
}

/// Parse JSON bytes, validate, and evaluate. Invalid input returns a message.
pub fn evaluate_json(input: &[u8]) -> Result<Decision, String> {
    let request: Request =
        serde_json::from_slice(input).map_err(|error| format!("invalid JSON: {error}"))?;
    evaluate(&request)
}
