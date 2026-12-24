//! Memory-budget representation and eviction planning.

use crate::classify::{classify_value, ClassificationReport, NodeClassification};
use crate::error::OwnershipError;
use crate::model::{
    canonical_digest, parse_json_value, parse_measurements_value, parse_plan_request_value,
    MeasurementSetInput, Mutability, NodeMeasurementInput, PLAN_REQUEST_SCHEMA, PLAN_SCHEMA,
};
use serde::Serialize;
use std::collections::BTreeMap;

const KIND_RESIDENT: &str = "resident";
const KIND_SHARED: &str = "shared";
const KIND_COMPRESSED: &str = "compressed";
const KIND_MAPPED: &str = "mapped";
const KIND_RECOMPUTE: &str = "recompute";

#[derive(Debug, Clone, Copy)]
pub struct PlanParams {
    pub sessions: u64,
    pub budget_bytes: u64,
    pub pss_budget_bytes: Option<u64>,
}

#[derive(Debug, Clone, Serialize)]
pub struct PlanTotals {
    pub resident_bytes_total: u64,
    pub pss_bytes_total: u64,
    pub latency_ms_per_session: f64,
    pub latency_ms_total: f64,
}

#[derive(Debug, Clone, Serialize)]
pub struct PlanSavings {
    pub resident_bytes_saved: u64,
    pub pss_bytes_saved: u64,
    pub resident_bytes_saved_pct: f64,
    pub pss_bytes_saved_pct: f64,
    pub latency_added_ms_per_session: f64,
    pub latency_added_ms_total: f64,
}

#[derive(Debug, Clone, Serialize)]
pub struct NodePlan {
    pub id: String,
    pub class: String,
    pub protected: bool,
    pub reconstructible: bool,
    pub representation: String,
    pub shared_across_sessions: bool,
    pub resident_bytes_total: u64,
    pub pss_bytes_total: u64,
    pub latency_ms_per_session: f64,
    pub budget_adjusted: bool,
    pub reason: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct PlanConstraints {
    pub protected_nodes_never_recomputed: bool,
    pub durable_and_visible_content_preserved: bool,
    pub session_credentials_kept_resident: bool,
    pub pending_side_effects_kept_resident: bool,
    pub resident_budget_respected: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pss_budget_respected: Option<bool>,
    pub protected_node_ids: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct PlanSummary {
    pub node_count: usize,
    pub representation_counts: BTreeMap<String, u64>,
    pub protected_preserved: usize,
}

#[derive(Debug, Clone, Serialize)]
pub struct PlanReport {
    pub schema: String,
    pub ok: bool,
    pub graph_sha256: String,
    pub measured_turn: u32,
    pub sessions: u64,
    pub budget_bytes: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pss_budget_bytes: Option<u64>,
    pub baseline: PlanTotals,
    pub plan: PlanTotals,
    pub savings: PlanSavings,
    pub summary: PlanSummary,
    pub constraints: PlanConstraints,
    pub nodes: Vec<NodePlan>,
}

#[derive(Debug, Clone)]
struct RepOption {
    kind: &'static str,
    rank: u8,
    resident_total: u128,
    pss_total: u128,
    latency_ms_per_session: f64,
    shared_across_sessions: bool,
}

#[derive(Debug, Clone, Copy)]
struct Aggregate {
    resident: u128,
    pss: u128,
    latency_ms_per_session: f64,
}

fn round_ms(value: f64) -> f64 {
    (value * 1_000_000.0).round() / 1_000_000.0
}

fn round_pct(value: f64) -> f64 {
    (value * 100.0).round() / 100.0
}

fn to_u64(value: u128, field: &str) -> Result<u64, OwnershipError> {
    u64::try_from(value).map_err(|_| {
        OwnershipError::new(
            "invalid_measurements",
            format!("{field} exceeds the supported 64-bit byte range"),
        )
    })
}

fn u128_to_json(value: u128) -> serde_json::Value {
    match u64::try_from(value) {
        Ok(number) => serde_json::json!(number),
        Err(_) => serde_json::json!(value.to_string()),
    }
}

fn checked_scaled(value: u64, sessions: u64, field: &str) -> Result<u128, OwnershipError> {
    (value as u128)
        .checked_mul(sessions as u128)
        .ok_or_else(|| {
            OwnershipError::new(
                "invalid_measurements",
                format!("{field} overflows when scaled by sessions"),
            )
        })
}

fn validate_latency(value: f64, field: &str) -> Result<(), OwnershipError> {
    if !value.is_finite() {
        return Err(OwnershipError::new(
            "invalid_measurements",
            format!("{field} must be finite"),
        ));
    }
    if value < 0.0 {
        return Err(OwnershipError::new(
            "invalid_measurements",
            format!("{field} must be nonnegative"),
        ));
    }
    Ok(())
}

fn build_options(
    node: &NodeClassification,
    measurement: &NodeMeasurementInput,
    sessions: u64,
) -> Result<Vec<RepOption>, OwnershipError> {
    validate_latency(measurement.latency_ms, &format!("{}.latency_ms", node.id))?;
    let baseline_resident = checked_scaled(
        measurement.resident_bytes,
        sessions,
        &format!("{}.resident_bytes", node.id),
    )?;
    let baseline_pss = checked_scaled(
        measurement.pss_bytes,
        sessions,
        &format!("{}.pss_bytes", node.id),
    )?;

    let mut options = vec![RepOption {
        kind: KIND_RESIDENT,
        rank: 0,
        resident_total: baseline_resident,
        pss_total: baseline_pss,
        latency_ms_per_session: 0.0,
        shared_across_sessions: false,
    }];

    if (node.credential || node.pending_side_effect) && !measurement.alternatives.is_empty() {
        return Err(OwnershipError::new(
            "unsafe_representation",
            format!(
                "node {} is a session credential or pending operation and must remain resident",
                node.id
            ),
        )
        .with_nodes([node.id.clone()]));
    }

    let mut seen_kinds: BTreeMap<String, ()> = BTreeMap::new();
    for (index, alternative) in measurement.alternatives.iter().enumerate() {
        let kind = alternative.kind.as_str();
        if !matches!(kind, KIND_COMPRESSED | KIND_MAPPED | KIND_SHARED) {
            return Err(OwnershipError::new(
                "invalid_measurements",
                format!(
                    "node {} alternatives[{index}] has unsupported kind {}",
                    node.id, alternative.kind
                ),
            )
            .with_nodes([node.id.clone()]));
        }
        if seen_kinds.insert(alternative.kind.clone(), ()).is_some() {
            return Err(OwnershipError::new(
                "invalid_measurements",
                format!(
                    "node {} has duplicate alternative kind {}",
                    node.id, alternative.kind
                ),
            )
            .with_nodes([node.id.clone()]));
        }
        validate_latency(
            alternative.latency_ms,
            &format!("{}.alternatives[{index}].latency_ms", node.id),
        )?;
        if alternative.resident_bytes > measurement.resident_bytes
            || alternative.pss_bytes > measurement.pss_bytes
        {
            return Err(OwnershipError::new(
                "invalid_measurements",
                format!(
                    "node {} alternative {} exceeds baseline resident or PSS bytes",
                    node.id, alternative.kind
                ),
            )
            .with_nodes([node.id.clone()]));
        }
        if !node.credential && !node.pending_side_effect {
            let (resident_total, pss_total, shared_across_sessions, rank) = if kind == KIND_SHARED {
                if !(node.shared
                    && node.mutability == Mutability::Immutable
                    && !node.credential
                    && !node.pending_side_effect)
                {
                    return Err(OwnershipError::new(
                        "unsafe_representation",
                        format!(
                            "node {} cannot use shared representation: not an immutable shared value",
                            node.id
                        ),
                    )
                    .with_nodes([node.id.clone()]));
                }
                (
                    alternative.resident_bytes as u128,
                    alternative.pss_bytes as u128,
                    true,
                    1,
                )
            } else {
                (
                    checked_scaled(
                        alternative.resident_bytes,
                        sessions,
                        &format!("{}.alternatives[{index}].resident_bytes", node.id),
                    )?,
                    checked_scaled(
                        alternative.pss_bytes,
                        sessions,
                        &format!("{}.alternatives[{index}].pss_bytes", node.id),
                    )?,
                    false,
                    if kind == KIND_COMPRESSED { 2 } else { 3 },
                )
            };
            let static_kind = if kind == KIND_COMPRESSED {
                KIND_COMPRESSED
            } else if kind == KIND_MAPPED {
                KIND_MAPPED
            } else {
                KIND_SHARED
            };
            options.push(RepOption {
                kind: static_kind,
                rank,
                resident_total,
                pss_total,
                latency_ms_per_session: alternative.latency_ms,
                shared_across_sessions,
            });
        }
    }

    let already_has_shared = options.iter().any(|option| option.kind == KIND_SHARED);
    if node.class == "shared"
        && node.mutability == Mutability::Immutable
        && !node.credential
        && !node.pending_side_effect
        && !already_has_shared
    {
        options.push(RepOption {
            kind: KIND_SHARED,
            rank: 1,
            resident_total: measurement.resident_bytes as u128,
            pss_total: measurement.pss_bytes as u128,
            latency_ms_per_session: 0.0,
            shared_across_sessions: true,
        });
    }

    if node.evictable {
        options.push(RepOption {
            kind: KIND_RECOMPUTE,
            rank: 4,
            resident_total: 0,
            pss_total: 0,
            latency_ms_per_session: measurement.latency_ms,
            shared_across_sessions: false,
        });
    }

    options.sort_by_key(|option| option.rank);
    Ok(options)
}

#[derive(Debug, Clone)]
struct Candidate {
    node_index: usize,
    option_index: usize,
    score: f64,
    added_latency: f64,
    progress: f64,
    node_id: String,
    option_rank: u8,
}

fn aggregate(selected: &[usize], options: &[Vec<RepOption>]) -> Result<Aggregate, OwnershipError> {
    let mut total = Aggregate {
        resident: 0,
        pss: 0,
        latency_ms_per_session: 0.0,
    };
    for (node_index, node_options) in options.iter().enumerate() {
        let option = &node_options[selected[node_index]];
        total.resident = total
            .resident
            .checked_add(option.resident_total)
            .ok_or_else(|| {
                OwnershipError::new(
                    "invalid_measurements",
                    "aggregate resident bytes exceed supported range",
                )
            })?;
        total.pss = total.pss.checked_add(option.pss_total).ok_or_else(|| {
            OwnershipError::new(
                "invalid_measurements",
                "aggregate PSS bytes exceed supported range",
            )
        })?;
        total.latency_ms_per_session += option.latency_ms_per_session;
    }
    Ok(total)
}

fn violates(aggregate: &Aggregate, params: &PlanParams) -> bool {
    aggregate.resident > params.budget_bytes as u128
        || params
            .pss_budget_bytes
            .is_some_and(|budget| aggregate.pss > budget as u128)
}

fn infeasible_error(
    report: &ClassificationReport,
    measurements: &BTreeMap<String, NodeMeasurementInput>,
    options: &[Vec<RepOption>],
    selected: &[usize],
    aggregate: &Aggregate,
    params: &PlanParams,
    sessions: u64,
) -> OwnershipError {
    let mut minimum_resident: u128 = 0;
    let mut minimum_pss: u128 = 0;
    for node_options in options {
        minimum_resident += node_options
            .iter()
            .map(|option| option.resident_total)
            .min()
            .unwrap_or(0);
        minimum_pss += node_options
            .iter()
            .map(|option| option.pss_total)
            .min()
            .unwrap_or(0);
    }
    let protected_nodes: Vec<serde_json::Value> = report
        .nodes
        .iter()
        .filter(|node| node.protected)
        .map(|node| {
            let measurement = measurements.get(&node.id);
            serde_json::json!({
                "id": node.id,
                "class": node.class,
                "credential": node.credential,
                "pending_side_effect": node.pending_side_effect,
                "resident_bytes_total": measurement.map_or(0u128, |m| m.resident_bytes as u128 * sessions as u128),
            })
        })
        .collect();
    let details = serde_json::json!({
        "sessions": sessions,
        "budget_bytes": params.budget_bytes,
        "pss_budget_bytes": params.pss_budget_bytes,
        "best_plan_resident_bytes_total": u128_to_json(aggregate.resident),
        "best_plan_pss_bytes_total": u128_to_json(aggregate.pss),
        "independent_minimum_resident_bytes": u128_to_json(minimum_resident),
        "independent_minimum_pss_bytes": u128_to_json(minimum_pss),
        "protected_nodes": protected_nodes,
        "reason": "budget is below the minimum feasible footprint of preserved state and non-evictable nodes",
    });
    let mut blocking: Vec<String> = report
        .nodes
        .iter()
        .filter(|node| node.protected)
        .map(|node| node.id.clone())
        .collect();
    if blocking.is_empty() {
        blocking = selected
            .iter()
            .enumerate()
            .filter(|(node_index, _)| options[*node_index].len() <= 1)
            .map(|(node_index, _)| report.nodes[node_index].id.clone())
            .collect();
    }
    OwnershipError::new(
        "infeasible_budget",
        format!(
            "no feasible representation plan fits budget {} bytes across {} session(s)",
            params.budget_bytes, sessions
        ),
    )
    .with_nodes(blocking)
    .with_details(details)
}

#[allow(clippy::too_many_arguments)]
fn build_report(
    report: &ClassificationReport,
    measurements: &BTreeMap<String, NodeMeasurementInput>,
    options: &[Vec<RepOption>],
    initial: &[usize],
    selected: &[usize],
    baseline: &Aggregate,
    final_aggregate: &Aggregate,
    params: &PlanParams,
) -> Result<PlanReport, OwnershipError> {
    let sessions = params.sessions;
    let mut plan_nodes = Vec::with_capacity(report.nodes.len());
    let mut representation_counts: BTreeMap<String, u64> = BTreeMap::new();
    let mut protected_preserved = 0usize;
    let mut protected_node_ids = Vec::new();
    let mut all_protected_not_recomputed = true;
    let mut durable_visible_content_preserved = true;
    let mut credentials_resident = true;
    let mut pending_resident = true;

    for (node_index, node) in report.nodes.iter().enumerate() {
        let option = &options[node_index][selected[node_index]];
        let measurement = &measurements[&node.id];
        let baseline_adjusted = selected[node_index] != initial[node_index];
        let reason = match option.kind {
            KIND_RESIDENT => {
                if node.protected {
                    "protected durable/visible/credential/pending state kept resident".to_string()
                } else {
                    "kept resident for zero rehydration latency".to_string()
                }
            }
            KIND_SHARED => {
                if baseline_adjusted {
                    "immutable shared value uses one measured copy across all sessions".to_string()
                } else {
                    "immutable shared value stays shared at zero added latency".to_string()
                }
            }
            KIND_COMPRESSED => {
                "measured compressed representation chosen to fit the memory budget".to_string()
            }
            KIND_MAPPED => {
                "measured mapped representation chosen to fit the memory budget".to_string()
            }
            KIND_RECOMPUTE => format!(
                "reconstructible node evicted; recompute latency {:.3} ms per session",
                measurement.latency_ms
            ),
            other => format!("representation {other}"),
        };

        if node.protected {
            protected_preserved += 1;
            protected_node_ids.push(node.id.clone());
            if option.kind == KIND_RECOMPUTE {
                all_protected_not_recomputed = false;
            }
            if (node.durable || node.visible) && option.kind == KIND_RECOMPUTE {
                durable_visible_content_preserved = false;
            }
            if node.credential && option.kind != KIND_RESIDENT {
                credentials_resident = false;
            }
            if node.pending_side_effect && option.kind != KIND_RESIDENT {
                pending_resident = false;
            }
        }

        *representation_counts
            .entry(option.kind.to_string())
            .or_insert(0) += 1;

        plan_nodes.push(NodePlan {
            id: node.id.clone(),
            class: node.class.clone(),
            protected: node.protected,
            reconstructible: node.reconstructible,
            representation: option.kind.to_string(),
            shared_across_sessions: option.shared_across_sessions,
            resident_bytes_total: to_u64(option.resident_total, "resident_bytes_total")?,
            pss_bytes_total: to_u64(option.pss_total, "pss_bytes_total")?,
            latency_ms_per_session: round_ms(option.latency_ms_per_session),
            budget_adjusted: baseline_adjusted,
            reason,
        });
    }

    let baseline_resident = to_u64(baseline.resident, "baseline resident bytes")?;
    let baseline_pss = to_u64(baseline.pss, "baseline PSS bytes")?;
    let plan_resident = to_u64(final_aggregate.resident, "plan resident bytes")?;
    let plan_pss = to_u64(final_aggregate.pss, "plan PSS bytes")?;
    let saved_resident = baseline_resident.saturating_sub(plan_resident);
    let saved_pss = baseline_pss.saturating_sub(plan_pss);
    let resident_pct = if baseline_resident == 0 {
        0.0
    } else {
        round_pct(saved_resident as f64 * 100.0 / baseline_resident as f64)
    };
    let pss_pct = if baseline_pss == 0 {
        0.0
    } else {
        round_pct(saved_pss as f64 * 100.0 / baseline_pss as f64)
    };
    let latency_per_session = round_ms(final_aggregate.latency_ms_per_session);
    let latency_total = round_ms(final_aggregate.latency_ms_per_session * sessions as f64);
    let baseline_latency_total = round_ms(baseline.latency_ms_per_session * sessions as f64);

    let pss_budget_respected = params
        .pss_budget_bytes
        .map(|budget| final_aggregate.pss <= budget as u128);

    Ok(PlanReport {
        schema: PLAN_SCHEMA.to_string(),
        ok: true,
        graph_sha256: report.graph_sha256.clone(),
        measured_turn: report.session.turns,
        sessions,
        budget_bytes: params.budget_bytes,
        pss_budget_bytes: params.pss_budget_bytes,
        baseline: PlanTotals {
            resident_bytes_total: baseline_resident,
            pss_bytes_total: baseline_pss,
            latency_ms_per_session: round_ms(baseline.latency_ms_per_session),
            latency_ms_total: baseline_latency_total,
        },
        plan: PlanTotals {
            resident_bytes_total: plan_resident,
            pss_bytes_total: plan_pss,
            latency_ms_per_session: latency_per_session,
            latency_ms_total: latency_total,
        },
        savings: PlanSavings {
            resident_bytes_saved: saved_resident,
            pss_bytes_saved: saved_pss,
            resident_bytes_saved_pct: resident_pct,
            pss_bytes_saved_pct: pss_pct,
            latency_added_ms_per_session: latency_per_session,
            latency_added_ms_total: round_ms(latency_total - baseline_latency_total),
        },
        summary: PlanSummary {
            node_count: report.nodes.len(),
            representation_counts,
            protected_preserved,
        },
        constraints: PlanConstraints {
            protected_nodes_never_recomputed: all_protected_not_recomputed,
            durable_and_visible_content_preserved: durable_visible_content_preserved,
            session_credentials_kept_resident: credentials_resident,
            pending_side_effects_kept_resident: pending_resident,
            resident_budget_respected: final_aggregate.resident <= params.budget_bytes as u128,
            pss_budget_respected,
            protected_node_ids,
        },
        nodes: plan_nodes,
    })
}

fn validate_measurements(
    report: &ClassificationReport,
    measurements_value: &serde_json::Value,
    graph_sha256: &str,
) -> Result<MeasurementSetInput, OwnershipError> {
    let measurements = parse_measurements_value(measurements_value)?;
    if measurements.graph_sha256 != graph_sha256 {
        return Err(OwnershipError::new(
            "stale_measurements",
            "measurements graph_sha256 does not match the supplied graph",
        ));
    }
    if measurements.measured_turn != report.session.turns {
        return Err(OwnershipError::new(
            "stale_measurements",
            format!(
                "measurements measured_turn {} does not match graph turn {}",
                measurements.measured_turn, report.session.turns
            ),
        ));
    }
    if measurements.stale {
        return Err(OwnershipError::new(
            "stale_measurements",
            "measurements are explicitly marked stale",
        ));
    }

    let graph_ids: BTreeMap<&str, ()> = report
        .nodes
        .iter()
        .map(|node| (node.id.as_str(), ()))
        .collect();
    let mut seen: BTreeMap<&str, ()> = BTreeMap::new();
    let mut duplicates = Vec::new();
    for measurement in &measurements.nodes {
        if seen.insert(measurement.id.as_str(), ()).is_some() {
            duplicates.push(measurement.id.clone());
        }
    }
    if !duplicates.is_empty() {
        duplicates.sort();
        duplicates.dedup();
        return Err(
            OwnershipError::new("invalid_measurements", "duplicate per-node measurements")
                .with_nodes(duplicates),
        );
    }
    let measured_ids: BTreeMap<&str, ()> = measurements
        .nodes
        .iter()
        .map(|measurement| (measurement.id.as_str(), ()))
        .collect();
    let missing: Vec<String> = report
        .nodes
        .iter()
        .filter(|node| !measured_ids.contains_key(node.id.as_str()))
        .map(|node| node.id.clone())
        .collect();
    if !missing.is_empty() {
        return Err(OwnershipError::new(
            "stale_measurements",
            "measurements are missing nodes from the graph",
        )
        .with_nodes(missing));
    }
    let extra: Vec<String> = measurements
        .nodes
        .iter()
        .filter(|measurement| !graph_ids.contains_key(measurement.id.as_str()))
        .map(|measurement| measurement.id.clone())
        .collect();
    if !extra.is_empty() {
        return Err(OwnershipError::new(
            "stale_measurements",
            "measurements contain nodes absent from the graph",
        )
        .with_nodes(extra));
    }
    Ok(measurements)
}

fn optimize(
    report: &ClassificationReport,
    measurements: &BTreeMap<String, NodeMeasurementInput>,
    options: &[Vec<RepOption>],
    params: &PlanParams,
) -> Result<(Vec<usize>, Vec<usize>, Aggregate), OwnershipError> {
    let mut initial = Vec::with_capacity(options.len());
    for node_options in options {
        let mut best = 0usize;
        for (index, option) in node_options.iter().enumerate() {
            let current = &node_options[best];
            let better = match option
                .latency_ms_per_session
                .total_cmp(&current.latency_ms_per_session)
            {
                std::cmp::Ordering::Less => true,
                std::cmp::Ordering::Greater => false,
                std::cmp::Ordering::Equal => {
                    (option.resident_total, option.pss_total, option.rank)
                        < (current.resident_total, current.pss_total, current.rank)
                }
            };
            if better {
                best = index;
            }
        }
        initial.push(best);
    }

    let mut selected = initial.clone();
    let mut current = aggregate(&selected, options)?;
    let max_steps: usize = options.iter().map(Vec::len).sum::<usize>() + 1;
    let mut steps = 0usize;

    while violates(&current, params) {
        steps += 1;
        if steps > max_steps {
            break;
        }
        let budget_resident = params.budget_bytes as u128;
        let deficit_resident = current.resident.saturating_sub(budget_resident);
        let pss_budget = params.pss_budget_bytes.map(|budget| budget as u128);
        let deficit_pss = pss_budget.map_or(0, |budget| current.pss.saturating_sub(budget));

        let mut best: Option<Candidate> = None;
        for (node_index, node_options) in options.iter().enumerate() {
            let current_option = &node_options[selected[node_index]];
            for (option_index, option) in node_options.iter().enumerate() {
                if option_index == selected[node_index] {
                    continue;
                }
                if option.resident_total > current_option.resident_total
                    || option.pss_total > current_option.pss_total
                {
                    continue;
                }
                let saved_resident = current_option.resident_total - option.resident_total;
                let saved_pss = current_option.pss_total - option.pss_total;
                if saved_resident == 0 && saved_pss == 0 {
                    continue;
                }
                let reduces_resident = deficit_resident > 0 && saved_resident > 0;
                let reduces_pss = deficit_pss > 0 && saved_pss > 0;
                if !reduces_resident && !reduces_pss {
                    continue;
                }
                let mut progress = 0.0f64;
                if deficit_resident > 0 {
                    progress += saved_resident as f64 / deficit_resident as f64;
                }
                if deficit_pss > 0 {
                    progress += saved_pss as f64 / deficit_pss as f64;
                }
                if progress <= 0.0 {
                    continue;
                }
                let added_latency = (option.latency_ms_per_session
                    - current_option.latency_ms_per_session)
                    .max(0.0);
                let score = added_latency / progress;
                let candidate = Candidate {
                    node_index,
                    option_index,
                    score,
                    added_latency,
                    progress,
                    node_id: report.nodes[node_index].id.clone(),
                    option_rank: option.rank,
                };
                let replace = match &best {
                    None => true,
                    Some(existing) => {
                        let ordering = candidate.score.total_cmp(&existing.score);
                        ordering == std::cmp::Ordering::Less
                            || (ordering == std::cmp::Ordering::Equal
                                && (candidate.added_latency.total_cmp(&existing.added_latency)
                                    == std::cmp::Ordering::Less
                                    || (candidate.added_latency == existing.added_latency
                                        && (candidate.progress > existing.progress
                                            || (candidate.progress == existing.progress
                                                && (candidate.node_id < existing.node_id
                                                    || (candidate.node_id == existing.node_id
                                                        && candidate.option_rank
                                                            < existing.option_rank)))))))
                    }
                };
                if replace {
                    best = Some(candidate);
                }
            }
        }

        let Some(candidate) = best else {
            return Err(infeasible_error(
                report,
                measurements,
                options,
                &selected,
                &current,
                params,
                params.sessions,
            ));
        };
        selected[candidate.node_index] = candidate.option_index;
        current = aggregate(&selected, options)?;
    }

    if violates(&current, params) {
        return Err(infeasible_error(
            report,
            measurements,
            options,
            &selected,
            &current,
            params,
            params.sessions,
        ));
    }

    Ok((initial, selected, current))
}

/// Plan representations for one graph and measurement set.
pub fn plan_from_values(
    graph_value: &serde_json::Value,
    measurements_value: &serde_json::Value,
    params: PlanParams,
) -> Result<PlanReport, OwnershipError> {
    if params.sessions == 0 {
        return Err(OwnershipError::new(
            "invalid_plan_request",
            "sessions must be at least 1",
        ));
    }
    let digest = canonical_digest(graph_value)?;
    let (_, report) = classify_value(graph_value)?;
    let measurements_input = validate_measurements(&report, measurements_value, &digest)?;
    let measurements: BTreeMap<String, NodeMeasurementInput> = measurements_input
        .nodes
        .iter()
        .map(|measurement| (measurement.id.clone(), measurement.clone()))
        .collect();

    let mut options = Vec::with_capacity(report.nodes.len());
    for node in &report.nodes {
        let measurement = measurements.get(&node.id).ok_or_else(|| {
            OwnershipError::new(
                "stale_measurements",
                format!("missing measurement for node {}", node.id),
            )
        })?;
        options.push(build_options(node, measurement, params.sessions)?);
    }

    let baseline = aggregate(&vec![0usize; options.len()], &options)?;
    let (initial, selected, final_aggregate) = optimize(&report, &measurements, &options, &params)?;
    build_report(
        &report,
        &measurements,
        &options,
        &initial,
        &selected,
        &baseline,
        &final_aggregate,
        &params,
    )
}

/// Plan from JSON bytes for graph and measurement files.
pub fn plan_from_json_bytes(
    graph_bytes: &[u8],
    measurement_bytes: &[u8],
    params: PlanParams,
) -> Result<PlanReport, OwnershipError> {
    let graph_value = parse_json_value(graph_bytes)?;
    let measurement_value = parse_json_value(measurement_bytes)?;
    plan_from_values(&graph_value, &measurement_value, params)
}

/// Plan from a combined `plan_request/1` JSON document.
pub fn plan_from_request_json_bytes(bytes: &[u8]) -> Result<PlanReport, OwnershipError> {
    let value = parse_json_value(bytes)?;
    let request = parse_plan_request_value(&value)?;
    debug_assert_eq!(request.schema, PLAN_REQUEST_SCHEMA);
    plan_from_values(
        &request.graph,
        &request.measurements,
        PlanParams {
            sessions: request.sessions,
            budget_bytes: request.budget_bytes,
            pss_budget_bytes: request.pss_budget_bytes,
        },
    )
}
