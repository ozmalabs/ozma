// SPDX-License-Identifier: MIT
//! Portable, host-independent checker for Interface Intent draft 1 decisions.
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    Satisfied,
    Violated,
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Condition {
    Active,
    Inactive,
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    Admitted,
    Partial,
    Refused,
    Conflict,
    Unknown,
    BudgetExhausted,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RuleResult {
    pub id: String,
    pub condition: Condition,
    pub outcome: Outcome,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Witness {
    pub outcome: Outcome,
    pub arguments: Value,
}

/// A proposed subject binding. `writer` distinguishes the effect-owning
/// surface from read-only mirrored views; neither is itself an authorization.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Binding {
    pub subject: String,
    pub surface: String,
    pub generation: u64,
    pub writer: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Resolution {
    pub verdict: Verdict,
    pub rules: Vec<RuleResult>,
    pub bindings: Vec<Binding>,
    pub evaluations: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CandidateResolution {
    pub selected_index: Option<usize>,
    pub result: Resolution,
}

fn field<'a>(root: &'a Value, path: &str) -> Option<&'a Value> {
    path.split('.')
        .try_fold(root, |value, part| value.get(part))
}

fn evaluate_condition(condition: Option<&Value>, snapshot: &Value) -> Condition {
    let Some(condition) = condition else {
        return Condition::Active;
    };
    let Some(path) = condition.get("snapshot_field").and_then(Value::as_str) else {
        return Condition::Unknown;
    };
    let Some(actual) = field(snapshot, path) else {
        return Condition::Unknown;
    };
    let Some(expected) = condition.get("value") else {
        return Condition::Unknown;
    };
    match condition.get("operator").and_then(Value::as_str) {
        Some("equals") if actual == expected => Condition::Active,
        Some("equals") => Condition::Inactive,
        Some("not-equals") if actual != expected => Condition::Active,
        Some("not-equals") => Condition::Inactive,
        _ => Condition::Unknown,
    }
}

fn evaluate_expression(
    expression: &Value,
    witnesses: &BTreeMap<(String, String), Witness>,
    steps: &mut usize,
    budget: usize,
) -> Result<Outcome, ()> {
    *steps += 1;
    if *steps > budget {
        return Err(());
    }
    if let Some(items) = expression.get("all").and_then(Value::as_array) {
        if items.is_empty() {
            return Ok(Outcome::Unknown);
        }
        let mut unknown = false;
        for item in items {
            match evaluate_expression(item, witnesses, steps, budget)? {
                Outcome::Violated => return Ok(Outcome::Violated),
                Outcome::Unknown => unknown = true,
                Outcome::Satisfied => (),
            }
        }
        return Ok(if unknown {
            Outcome::Unknown
        } else {
            Outcome::Satisfied
        });
    }
    if let Some(items) = expression.get("any").and_then(Value::as_array) {
        if items.is_empty() {
            return Ok(Outcome::Unknown);
        }
        let mut unknown = false;
        for item in items {
            match evaluate_expression(item, witnesses, steps, budget)? {
                Outcome::Satisfied => return Ok(Outcome::Satisfied),
                Outcome::Unknown => unknown = true,
                Outcome::Violated => (),
            }
        }
        return Ok(if unknown {
            Outcome::Unknown
        } else {
            Outcome::Violated
        });
    }
    let Some(name) = expression.get("name").and_then(Value::as_str) else {
        return Ok(Outcome::Unknown);
    };
    let Some(subject) = expression.get("subject").and_then(Value::as_str) else {
        return Ok(Outcome::Unknown);
    };
    const KNOWN: &[&str] = &[
        "perceptible-together",
        "reachable",
        "same-surface",
        "single-writer",
        "guard-sequence",
        "feedback-confirmed",
    ];
    if !KNOWN.contains(&name) {
        return Ok(Outcome::Unknown);
    }
    let Some(witness) = witnesses.get(&(name.to_owned(), subject.to_owned())) else {
        return Ok(Outcome::Unknown);
    };
    let expected = expression
        .get("arguments")
        .cloned()
        .unwrap_or_else(|| Value::Object(Default::default()));
    if witness.arguments != expected {
        return Ok(Outcome::Unknown);
    }
    Ok(witness.outcome)
}

fn group_check(
    intent: &Value,
    bindings: &[Binding],
    steps: &mut usize,
    budget: usize,
) -> Result<(bool, bool), ()> {
    let mut conflict = false;
    let mut unknown = false;
    let empty = Vec::new();
    for group in intent
        .get("groups")
        .and_then(Value::as_array)
        .unwrap_or(&empty)
    {
        *steps += 1;
        if *steps > budget {
            return Err(());
        }
        let members: Vec<_> = group
            .get("members")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .collect();
        let relations: BTreeSet<_> = group
            .get("relations")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .collect();
        const IMPLEMENTED: &[&str] = &["same-surface", "writer-exclusivity"];
        if relations
            .iter()
            .any(|relation| !IMPLEMENTED.contains(relation))
        {
            unknown = true;
        }
        let assigned: Vec<_> = bindings
            .iter()
            .filter(|b| members.contains(&b.subject.as_str()))
            .collect();
        let complete = members
            .iter()
            .all(|member| assigned.iter().any(|binding| binding.subject == *member));
        if relations.contains("same-surface") {
            if !complete {
                unknown = true;
            } else if assigned
                .iter()
                .map(|b| b.surface.as_str())
                .collect::<BTreeSet<_>>()
                .len()
                != 1
            {
                conflict = true;
            }
        }
        if relations.contains("writer-exclusivity") {
            if !complete {
                unknown = true;
            } else if assigned.iter().filter(|b| b.writer).count() > 1 {
                conflict = true;
            }
        }
    }
    Ok((conflict, unknown))
}

fn snapshot_matches_application(intent: &Value, snapshot: &Value) -> bool {
    let Some(application_revision) = intent
        .pointer("/application/revision")
        .and_then(Value::as_str)
    else {
        return false;
    };
    snapshot.get("schema").and_then(Value::as_str) == Some("org.ozma.interface-host-snapshot/1")
        && snapshot
            .get("instance")
            .and_then(Value::as_str)
            .is_some_and(|value| !value.is_empty())
        && snapshot.get("generation").and_then(Value::as_u64).is_some()
        && snapshot.get("state_revision").and_then(Value::as_str) == Some(application_revision)
        && snapshot
            .get("snapshot_id")
            .and_then(Value::as_str)
            .is_some_and(|value| !value.is_empty())
        && snapshot
            .get("policy_revision")
            .and_then(Value::as_str)
            .is_some_and(|value| !value.is_empty())
        && snapshot
            .get("preference_revision")
            .and_then(Value::as_str)
            .is_some_and(|value| !value.is_empty())
}

fn valid_references(intent: &Value) -> bool {
    if intent.get("schema").and_then(Value::as_str) != Some("org.ozma.interface-intent/1")
        || intent.get("profile_revision").and_then(Value::as_str) != Some("draft-1")
        || intent.get("predicate_vocabulary").and_then(Value::as_str)
            != Some("org.ozma.interface-predicate/1")
    {
        return false;
    }
    let mut ids = BTreeSet::new();
    for collection in ["content", "controls", "tasks", "groups", "rules"] {
        let Some(items) = intent.get(collection).and_then(Value::as_array) else {
            return false;
        };
        for item in items {
            let Some(id) = item.get("id").and_then(Value::as_str) else {
                return false;
            };
            if !ids.insert((collection, id)) {
                return false;
            }
        }
    }
    let mut subjects = BTreeSet::new();
    for collection in ["content", "controls", "tasks"] {
        for item in intent[collection].as_array().into_iter().flatten() {
            let Some(id) = item.get("id").and_then(Value::as_str) else {
                return false;
            };
            subjects.insert(id);
        }
    }
    for rule in intent["rules"].as_array().into_iter().flatten() {
        let Some(refs) = rule.get("subjects").and_then(Value::as_array) else {
            return false;
        };
        if refs
            .iter()
            .any(|r| r.as_str().is_none_or(|id| !subjects.contains(id)))
        {
            return false;
        }
    }
    for group in intent["groups"].as_array().into_iter().flatten() {
        let Some(refs) = group.get("members").and_then(Value::as_array) else {
            return false;
        };
        if refs
            .iter()
            .any(|r| r.as_str().is_none_or(|id| !subjects.contains(id)))
        {
            return false;
        }
    }
    true
}

/// Check a proposed resolution without selecting targets or granting effects.
/// Unknown and missing evidence never admit a `must` rule. The budget counts
/// each expression node and group inspected; exhaustion is distinct from conflict.
pub fn verify(
    intent: &Value,
    snapshot: &Value,
    witnesses: &BTreeMap<(String, String), Witness>,
    bindings: Vec<Binding>,
    budget: usize,
) -> Resolution {
    let mut steps = 0;
    let mut rules = Vec::new();
    if !valid_references(intent) || !snapshot_matches_application(intent, snapshot) {
        return Resolution {
            verdict: Verdict::Refused,
            rules,
            bindings,
            evaluations: steps,
        };
    }
    let mut failed_must = false;
    let mut uncertain = false;
    let mut active_must_subjects = BTreeSet::new();
    let empty = Vec::new();
    for rule in intent
        .get("rules")
        .and_then(Value::as_array)
        .unwrap_or(&empty)
    {
        steps += 1;
        if steps > budget {
            return Resolution {
                verdict: Verdict::BudgetExhausted,
                rules,
                bindings,
                evaluations: steps,
            };
        }
        let id = rule
            .get("id")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned();
        let strength = rule.get("strength").and_then(Value::as_str);
        if !matches!(strength, Some("must" | "should" | "may")) {
            return Resolution {
                verdict: Verdict::Refused,
                rules,
                bindings,
                evaluations: steps,
            };
        }
        let condition = evaluate_condition(rule.get("condition"), snapshot);
        if strength == Some("must") && condition == Condition::Active {
            active_must_subjects.extend(
                rule.get("subjects")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str),
            );
        }
        let outcome = match condition {
            Condition::Inactive => Outcome::Satisfied,
            _ => match rule.get("expression") {
                Some(expr) => match evaluate_expression(expr, witnesses, &mut steps, budget) {
                    Ok(outcome) => outcome,
                    Err(()) => {
                        return Resolution {
                            verdict: Verdict::BudgetExhausted,
                            rules,
                            bindings,
                            evaluations: steps,
                        }
                    }
                },
                None => Outcome::Unknown,
            },
        };
        if strength == Some("must") {
            match (condition, outcome) {
                (Condition::Inactive, _) | (Condition::Active, Outcome::Satisfied) => (),
                (Condition::Unknown, _) | (_, Outcome::Unknown) => uncertain = true,
                (_, Outcome::Violated) => failed_must = true,
            }
        }
        rules.push(RuleResult {
            id,
            condition,
            outcome,
        });
    }
    let (conflict, group_unknown) = match group_check(intent, &bindings, &mut steps, budget) {
        Ok(value) => value,
        Err(()) => {
            return Resolution {
                verdict: Verdict::BudgetExhausted,
                rules,
                bindings,
                evaluations: steps,
            }
        }
    };
    let mut binding_counts = BTreeMap::<&str, usize>::new();
    for binding in &bindings {
        *binding_counts.entry(&binding.subject).or_default() += 1;
    }
    if binding_counts.values().any(|count| *count > 1) {
        uncertain = true;
    }
    if active_must_subjects
        .iter()
        .any(|subject| !binding_counts.contains_key(subject))
    {
        uncertain = true;
    }
    let stale = bindings
        .iter()
        .any(|b| snapshot.get("generation").and_then(Value::as_u64) != Some(b.generation));
    let known_subjects: BTreeSet<_> = ["content", "controls", "tasks"]
        .into_iter()
        .flat_map(|collection| intent[collection].as_array().into_iter().flatten())
        .filter_map(|item| item.get("id").and_then(Value::as_str))
        .collect();
    let topology = snapshot.get("topology").and_then(Value::as_array);
    let invalid_binding = bindings.iter().any(|binding| {
        !known_subjects.contains(binding.subject.as_str())
            || topology.is_none_or(|entries| {
                !entries.iter().any(|entry| {
                    entry.get("id").and_then(Value::as_str) == Some(binding.surface.as_str())
                        && entry.get("availability").and_then(Value::as_str) == Some("available")
                })
            })
    });
    let verdict = if conflict || failed_must {
        Verdict::Conflict
    } else if stale || invalid_binding {
        Verdict::Refused
    } else if uncertain || group_unknown {
        Verdict::Unknown
    } else if rules.iter().any(|r| r.condition == Condition::Unknown) {
        Verdict::Unknown
    } else {
        Verdict::Admitted
    };
    Resolution {
        verdict,
        rules,
        bindings,
        evaluations: steps,
    }
}

/// Select the lexicographically first admissible binding plan. Candidates are
/// expected to be generated from the host snapshot; this function performs no
/// discovery, authority checks, rendering, or effect dispatch. The caller's
/// order is ignored so tie-breaking is stable across producers.
pub fn resolve_candidates(
    intent: &Value,
    snapshot: &Value,
    witnesses: &BTreeMap<(String, String), Witness>,
    candidates: Vec<Vec<Binding>>,
    budget_per_candidate: usize,
) -> CandidateResolution {
    if candidates.len() > budget_per_candidate {
        return CandidateResolution {
            selected_index: None,
            result: Resolution {
                verdict: Verdict::BudgetExhausted,
                rules: Vec::new(),
                bindings: Vec::new(),
                evaluations: 0,
            },
        };
    }
    let mut ordered: Vec<_> = candidates.into_iter().enumerate().collect();
    ordered.sort_by_key(|(_, bindings)| {
        bindings
            .iter()
            .map(|b| (b.subject.clone(), b.surface.clone(), b.generation, b.writer))
            .collect::<Vec<_>>()
    });
    let mut best: Option<(usize, Resolution)> = None;
    let mut result_verdict = Verdict::Refused;
    for (index, bindings) in ordered {
        let result = verify(intent, snapshot, witnesses, bindings, budget_per_candidate);
        if result.verdict == Verdict::Admitted {
            best = Some((index, result));
            break;
        }
        result_verdict = match (result_verdict, result.verdict) {
            (_, Verdict::BudgetExhausted) => Verdict::BudgetExhausted,
            (Verdict::BudgetExhausted, _) => Verdict::BudgetExhausted,
            (_, Verdict::Unknown) => Verdict::Unknown,
            (Verdict::Unknown, _) => Verdict::Unknown,
            (Verdict::Refused, Verdict::Conflict) => Verdict::Conflict,
            (current, _) => current,
        };
    }
    match best {
        Some((selected_index, result)) => CandidateResolution {
            selected_index: Some(selected_index),
            result,
        },
        None => CandidateResolution {
            selected_index: None,
            result: Resolution {
                verdict: result_verdict,
                rules: Vec::new(),
                bindings: Vec::new(),
                evaluations: 0,
            },
        },
    }
}
