// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Thin media adapter over the pinned SDK I2 verifier.
//!
//! The adapter translates the authored media owner/encoder/destination state
//! into a host snapshot, candidate bindings and owner-feedback witnesses,
//! invokes the SDK `verify` / `resolve_candidates` functions unchanged, and
//! applies conservative media checks that the candidate verifier itself does
//! not implement or that must not be inferred from an absent condition.

use crate::owner::{parse_media_binding, Delta, MediaBinding, MediaOwnerState, Transition};
use crate::sdk::interface_intent::{
    resolve_candidates, verify, Binding as SdkBinding, CandidateResolution, Condition, Outcome,
    Resolution, RuleResult, Verdict, Witness,
};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};

/// Predicate names implemented by the pinned SDK I2 candidate verifier.
pub const SDK_KNOWN_PREDICATES: &[&str] = &[
    "perceptible-together",
    "reachable",
    "same-surface",
    "single-writer",
    "guard-sequence",
    "feedback-confirmed",
];

/// Group relations implemented by the pinned SDK I2 candidate verifier.
pub const SDK_IMPLEMENTED_GROUP_RELATIONS: &[&str] = &["same-surface", "writer-exclusivity"];

const TRANSPORT_MEMBERS: &[&str] = &[
    "content.playback-status",
    "control.resume",
    "control.play",
    "control.seek",
    "control.pause",
    "control.stop",
];

const TRACK_MEMBERS: &[&str] = &["content.track-selection", "control.track.select"];

const CATALOG_MEMBERS: &[&str] = &[
    "content.library-results",
    "content.browse-results",
    "content.search-field",
    "content.search-results",
    "content.details",
    "control.library.open",
    "control.browse",
    "control.search",
    "control.details",
];

const PLAYBACK_CONTROLS: &[&str] = &[
    "control.resume",
    "control.play",
    "control.seek",
    "control.pause",
    "control.stop",
];

/// A declaration feature that the pinned verifier does not implement, or a
/// mandatory predicate argument that does not match the pinned vocabulary.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScanIssue {
    pub kind: String,
    pub record_id: String,
    pub detail: String,
}

impl ScanIssue {
    pub fn code(&self) -> String {
        format!("{}:{}:{}", self.kind, self.record_id, self.detail)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AdapterVerdict {
    Admitted,
    Refused,
    Unknown,
    BudgetExhausted,
}

impl AdapterVerdict {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Admitted => "admitted",
            Self::Refused => "refused",
            Self::Unknown => "unknown",
            Self::BudgetExhausted => "budget_exhausted",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlanVariant {
    Canonical,
    TwoWriters,
    ZeroWriters,
    SplitSurface,
    StaleGeneration,
    UnknownSurface,
}

impl PlanVariant {
    pub fn parse(value: &str) -> Option<Self> {
        Some(match value {
            "canonical" => Self::Canonical,
            "two_writers" => Self::TwoWriters,
            "zero_writers" => Self::ZeroWriters,
            "split_surface" => Self::SplitSurface,
            "stale_generation" => Self::StaleGeneration,
            "unknown_surface" => Self::UnknownSurface,
            _ => return None,
        })
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct EvalOptions {
    pub plan: PlanVariant,
    pub stop_actions: u64,
    pub stop_reachable_violated: bool,
    pub stop_witness_missing: bool,
    /// `Some(true)` satisfied, `Some(false)` violated, `None` missing.
    pub perceptible: Option<bool>,
    pub track_change_supported: bool,
    pub track_feedback_available: bool,
    /// Diagnostic only: satisfy the declared `guard-sequence` alternative for
    /// track selection. No guard is synthesized by the adapter itself.
    pub track_guard_satisfied: bool,
    /// Supply `modalities` as an array matching the authored declaration and
    /// pinned vocabulary. False is used only by the diagnostic
    /// vocabulary-mismatch mutation to emit the legacy string form.
    pub modalities_array: bool,
    pub catalog_evidence: bool,
    pub playback_feedback_missing: bool,
    pub playback_feedback_violated: bool,
    pub budget: usize,
}

impl Default for EvalOptions {
    fn default() -> Self {
        Self {
            plan: PlanVariant::Canonical,
            stop_actions: 0,
            stop_reachable_violated: false,
            stop_witness_missing: false,
            perceptible: Some(true),
            track_change_supported: false,
            track_feedback_available: true,
            track_guard_satisfied: false,
            modalities_array: true,
            catalog_evidence: false,
            playback_feedback_missing: false,
            playback_feedback_violated: false,
            budget: 128,
        }
    }
}

/// True when feedback is available and bound to the exact current owner,
/// encoder and destination generations. This permits queuing a new delta but
/// does not claim that the current generation has a confirmed owner receipt.
pub fn feedback_bound_current(state: &MediaOwnerState) -> bool {
    let Some(encoder) = state.encoder.as_ref() else {
        return false;
    };
    state.feedback_available
        && state.feedback_binding
            == Some((
                state.owner.clone(),
                encoder.clone(),
                state.destination.clone(),
            ))
}

/// True only when the current full feedback binding is also backed by a
/// confirmed state receipt from that exact owner/encoder/destination triple.
pub fn owner_feedback_confirmed(state: &MediaOwnerState) -> bool {
    feedback_bound_current(state)
        && state.confirmed_state != "unknown"
        && state.encoder.as_ref() == Some(&state.confirmed_encoder)
        && state.destination == state.confirmed_destination
}

#[derive(Debug, Clone, PartialEq)]
pub struct AdapterOutcome {
    pub sdk_verdict: Verdict,
    pub verdict: AdapterVerdict,
    pub resolution: Resolution,
    pub bindings: Vec<SdkBinding>,
    pub writer_count: usize,
    pub reasons: Vec<String>,
    pub unsupported: Vec<ScanIssue>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ResolveObservation {
    pub sdk_verdict: Verdict,
    pub verdict: AdapterVerdict,
    pub selected_index: Option<usize>,
    pub candidate: CandidateResolution,
    pub reasons: Vec<String>,
    pub unsupported: Vec<ScanIssue>,
}

pub fn real_intent() -> Value {
    serde_json::from_str(crate::MEDIA_INTERFACE_INTENT_JSON)
        .expect("embedded media interface intent JSON")
}

pub fn real_application() -> Value {
    serde_json::from_str(crate::MEDIA_APPLICATION_IR_JSON).expect("embedded media application JSON")
}

pub fn real_vocabulary() -> Value {
    serde_json::from_str(crate::MEDIA_PREDICATE_VOCABULARY_JSON)
        .expect("embedded media predicate vocabulary JSON")
}

fn json_type_name(value: &Value) -> &'static str {
    match value {
        Value::Null => "null",
        Value::Bool(_) => "boolean",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

fn vocabulary_type_matches(expected: &str, actual: &Value) -> bool {
    match expected {
        "string" | "stable identifier" | "ordered event identifiers" => actual.as_str().is_some(),
        "string[]" => actual
            .as_array()
            .is_some_and(|items| items.iter().all(Value::is_string)),
        "nonnegative integer" => actual.as_u64().is_some(),
        "positive integer" => actual.as_u64().is_some_and(|value| value > 0),
        _ => false,
    }
}

fn predicate_table(vocabulary: &Value) -> BTreeMap<String, BTreeMap<String, String>> {
    let mut table = BTreeMap::new();
    let Some(predicates) = vocabulary.get("predicates").and_then(Value::as_array) else {
        return table;
    };
    for predicate in predicates {
        let Some(name) = predicate.get("id").and_then(Value::as_str) else {
            continue;
        };
        let mut arguments = BTreeMap::new();
        if let Some(map) = predicate.get("arguments").and_then(Value::as_object) {
            for (arg, kind) in map {
                if let Some(kind) = kind.as_str() {
                    arguments.insert(arg.clone(), kind.to_owned());
                }
            }
        }
        table.insert(name.to_owned(), arguments);
    }
    table
}

fn scan_expression_subjects(
    expression: &Value,
    rule_id: &str,
    known: &BTreeSet<String>,
    issues: &mut BTreeSet<(String, String, String)>,
) {
    if let Some(items) = expression.get("all").and_then(Value::as_array) {
        for item in items {
            scan_expression_subjects(item, rule_id, known, issues);
        }
        return;
    }
    if let Some(items) = expression.get("any").and_then(Value::as_array) {
        for item in items {
            scan_expression_subjects(item, rule_id, known, issues);
        }
        return;
    }
    let Some(name) = expression.get("name").and_then(Value::as_str) else {
        return;
    };
    let Some(subject) = expression.get("subject").and_then(Value::as_str) else {
        issues.insert((
            "malformed-mandatory-expression".to_owned(),
            rule_id.to_owned(),
            format!("{name}:leaf-missing-subject"),
        ));
        return;
    };
    if !known.contains(subject) {
        issues.insert((
            "unsupported-predicate-subject".to_owned(),
            rule_id.to_owned(),
            format!("{name}:{subject}:dangling"),
        ));
    }
}

fn scan_expression(
    expression: &Value,
    rule_id: &str,
    predicates: &BTreeMap<String, BTreeMap<String, String>>,
    issues: &mut BTreeSet<(String, String, String)>,
) {
    if let Some(items) = expression.get("all").and_then(Value::as_array) {
        if items.is_empty() {
            issues.insert((
                "malformed-mandatory-expression".to_owned(),
                rule_id.to_owned(),
                "empty-all".to_owned(),
            ));
        }
        for item in items {
            scan_expression(item, rule_id, predicates, issues);
        }
        return;
    }
    if let Some(items) = expression.get("any").and_then(Value::as_array) {
        if items.is_empty() {
            issues.insert((
                "malformed-mandatory-expression".to_owned(),
                rule_id.to_owned(),
                "empty-any".to_owned(),
            ));
        }
        for item in items {
            scan_expression(item, rule_id, predicates, issues);
        }
        return;
    }
    let Some(name) = expression.get("name").and_then(Value::as_str) else {
        issues.insert((
            "malformed-mandatory-expression".to_owned(),
            rule_id.to_owned(),
            "leaf-missing-name".to_owned(),
        ));
        return;
    };
    let Some(subject) = expression.get("subject").and_then(Value::as_str) else {
        issues.insert((
            "malformed-mandatory-expression".to_owned(),
            rule_id.to_owned(),
            format!("{name}:leaf-missing-subject"),
        ));
        return;
    };
    let record = format!("{rule_id}/{subject}");
    let Some(expected_args) = predicates.get(name) else {
        issues.insert((
            "unsupported-predicate".to_owned(),
            record,
            format!("{name}:not-in-vocabulary"),
        ));
        return;
    };
    if !SDK_KNOWN_PREDICATES.contains(&name) {
        issues.insert((
            "unsupported-predicate".to_owned(),
            record.clone(),
            format!("{name}:not-implemented-by-sdk-i2"),
        ));
    }
    let actual_args = expression
        .get("arguments")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    let expected_keys: BTreeSet<&String> = expected_args.keys().collect();
    let actual_keys: BTreeSet<&String> = actual_args.keys().collect();
    if expected_keys != actual_keys {
        issues.insert((
            "unsupported-predicate-argument".to_owned(),
            record.clone(),
            format!("{name}:argument-keys-mismatch"),
        ));
    }
    for (arg, expected_type) in expected_args {
        let Some(actual) = actual_args.get(arg) else {
            continue;
        };
        let matches = vocabulary_type_matches(expected_type, actual);
        if !matches {
            issues.insert((
                "unsupported-predicate-argument".to_owned(),
                record.clone(),
                format!(
                    "{name}.{arg}:expected-{expected_type}:found-{}",
                    json_type_name(actual)
                ),
            ));
        }
    }
}

/// Conservatively inspect the real declaration before relying on a verifier
/// admission. Unsupported mandatory predicate syntax, vocabulary argument type
/// mismatches and unimplemented group relations are recorded rather than
/// ignored.
pub fn scan_declaration(intent: &Value, vocabulary: &Value) -> Vec<ScanIssue> {
    let predicates = predicate_table(vocabulary);
    let mut issues: BTreeSet<(String, String, String)> = BTreeSet::new();
    if intent.get("predicate_vocabulary").and_then(Value::as_str)
        != vocabulary.get("schema").and_then(Value::as_str)
    {
        issues.insert((
            "unsupported-vocabulary".to_owned(),
            "intent".to_owned(),
            "predicate-vocabulary-mismatch".to_owned(),
        ));
    }
    if let Some(groups) = intent.get("groups").and_then(Value::as_array) {
        for group in groups {
            let group_id = group
                .get("id")
                .and_then(Value::as_str)
                .unwrap_or("<unknown-group>");
            if let Some(relations) = group.get("relations").and_then(Value::as_array) {
                for relation in relations.iter().filter_map(Value::as_str) {
                    if !SDK_IMPLEMENTED_GROUP_RELATIONS.contains(&relation) {
                        issues.insert((
                            "unsupported-group-relation".to_owned(),
                            group_id.to_owned(),
                            relation.to_owned(),
                        ));
                    }
                }
            }
        }
    }
    let mut sdk_subjects: BTreeSet<String> = BTreeSet::new();
    let mut all_subjects: BTreeSet<String> = BTreeSet::new();
    for collection in ["content", "controls", "tasks"] {
        if let Some(items) = intent.get(collection).and_then(Value::as_array) {
            for item in items {
                if let Some(id) = item.get("id").and_then(Value::as_str) {
                    sdk_subjects.insert(id.to_owned());
                    all_subjects.insert(id.to_owned());
                }
            }
        }
    }
    for collection in ["groups", "rules"] {
        if let Some(items) = intent.get(collection).and_then(Value::as_array) {
            for item in items {
                if let Some(id) = item.get("id").and_then(Value::as_str) {
                    all_subjects.insert(id.to_owned());
                }
            }
        }
    }
    if let Some(rules) = intent.get("rules").and_then(Value::as_array) {
        for rule in rules {
            let rule_id = rule
                .get("id")
                .and_then(Value::as_str)
                .unwrap_or("<unknown-rule>");
            if let Some(subjects) = rule.get("subjects").and_then(Value::as_array) {
                for subject in subjects.iter().filter_map(Value::as_str) {
                    if !sdk_subjects.contains(subject) {
                        let detail = if all_subjects.contains(subject) {
                            format!("{subject}:not-an-sdk-rule-subject")
                        } else {
                            format!("{subject}:dangling")
                        };
                        issues.insert((
                            "unsupported-rule-subject".to_owned(),
                            rule_id.to_owned(),
                            detail,
                        ));
                    }
                }
            }
            if let Some(expression) = rule.get("expression") {
                scan_expression_subjects(expression, rule_id, &all_subjects, &mut issues);
            }
            if rule.get("strength").and_then(Value::as_str) != Some("must") {
                continue;
            }
            match rule.get("expression") {
                Some(expression) => scan_expression(expression, rule_id, &predicates, &mut issues),
                None => {
                    issues.insert((
                        "malformed-mandatory-expression".to_owned(),
                        rule_id.to_owned(),
                        "missing-expression".to_owned(),
                    ));
                }
            }
        }
    }
    issues
        .into_iter()
        .map(|(kind, record_id, detail)| ScanIssue {
            kind,
            record_id,
            detail,
        })
        .collect()
}

/// Stable surface identifier for an authored media binding.
pub fn binding_surface(role: &str, binding: &MediaBinding) -> String {
    format!("media-{role}:{}:g{}", binding.identity, binding.generation)
}

pub fn owner_surface(state: &MediaOwnerState) -> String {
    binding_surface("owner", &state.owner)
}

pub fn destination_surface(state: &MediaOwnerState) -> String {
    binding_surface("destination", &state.destination)
}

/// Build the host snapshot projection consumed by the SDK verifier. Besides
/// schema fields it includes top-level `playback` condition fields expected by
/// the verifier's `snapshot_field` evaluator; those condition fields are not
/// part of the pinned `interface-host-snapshot-v1` schema (whose
/// `additionalProperties` is false), so this is a verifier projection rather
/// than a schema-validated host snapshot claim.
pub fn authored_snapshot(
    state: &MediaOwnerState,
    generation: u64,
    application_revision: &str,
    track_change_supported: bool,
    include_catalog_surface: bool,
) -> Value {
    let feedback_current = feedback_bound_current(state);
    let bound = feedback_current;
    let playing = state.playing == Some(true);
    let mut topology = vec![json!({
        "id": owner_surface(state),
        "kind": "playback-owner",
        "trust": "declared",
        "availability": "available",
        "geometry": {
            "identity": state.owner.identity,
            "generation": state.owner.generation,
            "role": "effect-owner"
        }
    })];
    match &state.encoder {
        Some(encoder) => topology.push(json!({
            "id": binding_surface("encoder", encoder),
            "kind": "encoder",
            "trust": "declared",
            "availability": "available",
            "geometry": {
                "identity": encoder.identity,
                "generation": encoder.generation,
                "role": "encoder"
            }
        })),
        None => topology.push(json!({
            "id": "media-encoder:none",
            "kind": "encoder",
            "trust": "declared",
            "availability": "unavailable"
        })),
    }
    topology.push(json!({
        "id": destination_surface(state),
        "kind": "output-destination",
        "trust": "declared",
        "availability": "available",
        "geometry": {
            "identity": state.destination.identity,
            "generation": state.destination.generation,
            "role": "output-destination"
        }
    }));
    if include_catalog_surface {
        topology.push(json!({
            "id": "media-catalog-owner",
            "kind": "media-catalog-owner",
            "trust": "declared-external",
            "availability": "available"
        }));
    }
    let feedback_capability = if feedback_current {
        json!(["media-playback-owner-confirmed"])
    } else {
        json!([])
    };
    json!({
        "schema": "org.ozma.interface-host-snapshot/1",
        "snapshot_id": format!("media-snapshot-g{generation}"),
        "instance": "local-player",
        "generation": generation,
        "captured_at": "2026-12-24T00:00:00Z",
        "audience": "viewer",
        "mode": "normal",
        "state_revision": application_revision,
        "topology": topology,
        "capabilities": {
            "input": ["activate"],
            "feedback": feedback_capability,
            "accessibility": ["viewer"],
            "policy_evidence": ["authored-media-topology"],
            "device_evidence": ["declared-owner-encoder-destination"]
        },
        "policy_revision": "media-policy-r1",
        "preference_revision": "media-prefs-r1",
        "resources": {
            "memory_bytes": 0,
            "latency_budget_ms": 5000
        },
        "extensions": {
            "media_adapter": {
                "owner": state.owner.to_json(),
                "encoder": state.encoder.as_ref().map(MediaBinding::to_json),
                "destination": state.destination.to_json(),
                "confirmed_state": state.confirmed_state,
                "feedback_available": state.feedback_available
            }
        },
        "playback": {
            "bound": bound,
            "playing": playing,
            "trackChangeSupported": track_change_supported,
            "feedback_available": state.feedback_available,
            "confirmed_state": state.confirmed_state
        }
    })
}

/// Build candidate SDK bindings from authored media state.
pub fn plan_bindings(
    state: &MediaOwnerState,
    snapshot_generation: u64,
    variant: PlanVariant,
    include_catalog: bool,
) -> Vec<SdkBinding> {
    let generation = match variant {
        PlanVariant::StaleGeneration => snapshot_generation.saturating_sub(1),
        _ => snapshot_generation,
    };
    let owner = owner_surface(state);
    let destination = destination_surface(state);
    let mut bindings = Vec::new();
    for subject in TRANSPORT_MEMBERS {
        let surface = if variant == PlanVariant::SplitSurface && *subject == "control.pause" {
            destination.clone()
        } else if variant == PlanVariant::UnknownSurface && *subject == "content.playback-status" {
            "surface.not-authored".to_owned()
        } else {
            owner.clone()
        };
        let writer = match variant {
            PlanVariant::TwoWriters => *subject == "control.play" || *subject == "control.pause",
            PlanVariant::ZeroWriters => false,
            _ => *subject == "control.play",
        };
        bindings.push(SdkBinding {
            subject: (*subject).to_owned(),
            surface,
            generation,
            writer,
        });
    }
    for subject in TRACK_MEMBERS {
        bindings.push(SdkBinding {
            subject: (*subject).to_owned(),
            surface: owner.clone(),
            generation,
            writer: false,
        });
    }
    if include_catalog {
        for subject in CATALOG_MEMBERS {
            bindings.push(SdkBinding {
                subject: (*subject).to_owned(),
                surface: "media-catalog-owner".to_owned(),
                generation,
                writer: false,
            });
        }
    }
    bindings
}

pub fn transport_writer_count(bindings: &[SdkBinding]) -> usize {
    bindings
        .iter()
        .filter(|binding| TRANSPORT_MEMBERS.contains(&binding.subject.as_str()) && binding.writer)
        .count()
}

/// Build witnesses keyed by `(predicate, subject)` for the SDK verifier.
pub fn witnesses_for(
    state: &MediaOwnerState,
    bindings: &[SdkBinding],
    options: &EvalOptions,
) -> BTreeMap<(String, String), Witness> {
    let mut witnesses = BTreeMap::new();
    let mut insert = |name: &str, subject: &str, outcome: Outcome, arguments: Value| {
        witnesses.insert(
            (name.to_owned(), subject.to_owned()),
            Witness { outcome, arguments },
        );
    };
    let feedback_bound = feedback_bound_current(state);
    let feedback_confirmed = owner_feedback_confirmed(state);
    if !options.playback_feedback_missing
        && (feedback_confirmed || (options.playback_feedback_violated && feedback_bound))
    {
        let outcome = if options.playback_feedback_violated {
            Outcome::Violated
        } else {
            Outcome::Satisfied
        };
        for subject in PLAYBACK_CONTROLS {
            insert(
                "feedback-confirmed",
                subject,
                outcome,
                json!({"source": "media-playback-owner", "deadline_ms": 5000}),
            );
        }
    }
    let writer_count = transport_writer_count(bindings);
    insert(
        "single-writer",
        "group.transport",
        if writer_count <= 1 {
            Outcome::Satisfied
        } else {
            Outcome::Violated
        },
        json!({"maximum": 1}),
    );
    if !options.stop_witness_missing {
        if options.stop_reachable_violated {
            insert(
                "reachable",
                "control.stop",
                Outcome::Violated,
                json!({"actions": 0}),
            );
        } else if options.stop_actions == 0 {
            insert(
                "reachable",
                "control.stop",
                Outcome::Satisfied,
                json!({"actions": 0}),
            );
        } else {
            // The host witness claims a nonzero action bound; the declaration
            // requires `{"actions": 0}`, so the verifier treats it as unknown.
            insert(
                "reachable",
                "control.stop",
                Outcome::Satisfied,
                json!({"actions": options.stop_actions}),
            );
        }
    }
    if let Some(perceptible) = options.perceptible {
        let modalities = if options.modalities_array {
            // Matches the authored declaration and pinned vocabulary.
            json!(["visual", "audible"])
        } else {
            // Diagnostic legacy mismatch only.
            json!("visual,audible")
        };
        insert(
            "perceptible-together",
            "content.playback-status",
            if perceptible {
                Outcome::Satisfied
            } else {
                Outcome::Violated
            },
            json!({"audience": "viewer", "modalities": modalities}),
        );
    }
    if options.track_change_supported && options.track_guard_satisfied {
        insert(
            "guard-sequence",
            "control.track.select",
            Outcome::Satisfied,
            json!({"sequence": "select-track-then-confirm"}),
        );
    }
    if options.track_change_supported && options.track_feedback_available {
        if !options.playback_feedback_missing
            && (feedback_confirmed || (options.playback_feedback_violated && feedback_bound))
        {
            insert(
                "feedback-confirmed",
                "control.track.select",
                if options.playback_feedback_violated {
                    Outcome::Violated
                } else {
                    Outcome::Satisfied
                },
                json!({"source": "media-playback-owner", "deadline_ms": 5000}),
            );
        }
    }
    if options.catalog_evidence {
        for (subject, deadline) in [
            ("control.library.open", 5000),
            ("control.browse", 5000),
            ("control.search", 10000),
            ("control.details", 5000),
        ] {
            insert(
                "feedback-confirmed",
                subject,
                Outcome::Satisfied,
                json!({"source": "media-catalog-owner", "deadline_ms": deadline}),
            );
        }
    }
    let transport_surfaces: BTreeSet<&str> = bindings
        .iter()
        .filter(|binding| TRANSPORT_MEMBERS.contains(&binding.subject.as_str()))
        .map(|binding| binding.surface.as_str())
        .collect();
    insert(
        "same-surface",
        "group.transport",
        if transport_surfaces.len() == 1 {
            Outcome::Satisfied
        } else {
            Outcome::Violated
        },
        json!({"surface": "active-playback-surface"}),
    );
    witnesses
}

fn verdict_name(verdict: Verdict) -> &'static str {
    match verdict {
        Verdict::Admitted => "admitted",
        Verdict::Partial => "partial",
        Verdict::Refused => "refused",
        Verdict::Conflict => "conflict",
        Verdict::Unknown => "unknown",
        Verdict::BudgetExhausted => "budget-exhausted",
    }
}

pub fn outcome_name(outcome: Outcome) -> &'static str {
    match outcome {
        Outcome::Satisfied => "satisfied",
        Outcome::Violated => "violated",
        Outcome::Unknown => "unknown",
    }
}

fn condition_name(condition: Condition) -> &'static str {
    match condition {
        Condition::Active => "active",
        Condition::Inactive => "inactive",
        Condition::Unknown => "unknown",
    }
}

pub fn condition_label(condition: Condition) -> &'static str {
    condition_name(condition)
}

fn push_unique(reasons: &mut Vec<String>, reason: impl Into<String>) {
    let reason = reason.into();
    if !reasons.contains(&reason) {
        reasons.push(reason);
    }
}

fn rule_strength<'a>(intent: &'a Value, rule_id: &str) -> Option<&'a str> {
    intent
        .get("rules")
        .and_then(Value::as_array)?
        .iter()
        .find(|rule| rule.get("id").and_then(Value::as_str) == Some(rule_id))
        .and_then(|rule| rule.get("strength"))
        .and_then(Value::as_str)
}

fn evaluate_built(
    intent: &Value,
    vocabulary: &Value,
    state: &MediaOwnerState,
    snapshot: &Value,
    bindings: Vec<SdkBinding>,
    witnesses: &BTreeMap<(String, String), Witness>,
    options: &EvalOptions,
) -> AdapterOutcome {
    let resolution = verify(
        intent,
        snapshot,
        witnesses,
        bindings.clone(),
        options.budget,
    );
    let unsupported = scan_declaration(intent, vocabulary);
    let mut reasons = Vec::new();
    for issue in &unsupported {
        push_unique(&mut reasons, issue.code());
    }
    let writer_count = transport_writer_count(&bindings);
    let feedback_bound = feedback_bound_current(state);
    let feedback_confirmed = owner_feedback_confirmed(state);
    let mut adapter_refused = false;
    let mut adapter_unknown = false;
    if !feedback_bound {
        push_unique(&mut reasons, "feedback-unavailable");
        adapter_refused = true;
    } else if !feedback_confirmed {
        push_unique(&mut reasons, "owner-feedback-unconfirmed");
        adapter_unknown = true;
    }
    if state.encoder.is_none() {
        push_unique(&mut reasons, "encoder-unavailable");
        adapter_refused = true;
    }
    if bindings
        .iter()
        .any(|binding| binding.generation != options_generation(snapshot))
    {
        push_unique(&mut reasons, "stale-binding-generation");
        adapter_refused = true;
    }
    let available_surfaces: BTreeSet<&str> = snapshot
        .get("topology")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|entry| entry.get("availability").and_then(Value::as_str) == Some("available"))
        .filter_map(|entry| entry.get("id").and_then(Value::as_str))
        .collect();
    if bindings
        .iter()
        .any(|binding| !available_surfaces.contains(binding.surface.as_str()))
    {
        push_unique(&mut reasons, "unavailable-or-unknown-surface");
    }
    if writer_count > 1 {
        push_unique(&mut reasons, "multiple-writers");
        adapter_refused = true;
    } else if writer_count == 0 {
        push_unique(&mut reasons, "no-single-writer");
        adapter_refused = true;
    }
    for rule in &resolution.rules {
        let strength = rule_strength(intent, &rule.id);
        if strength == Some("must") {
            if rule.condition == Condition::Unknown {
                push_unique(&mut reasons, format!("must-condition-unknown:{}", rule.id));
                adapter_unknown = true;
            }
            if rule.condition != Condition::Inactive && rule.outcome != Outcome::Satisfied {
                push_unique(
                    &mut reasons,
                    format!(
                        "must-rule-not-satisfied:{}:{}",
                        rule.id,
                        outcome_name(rule.outcome)
                    ),
                );
            }
        }
        if rule.id == "rule.stop-reachable-with-status" && rule.condition == Condition::Active {
            if options.stop_actions != 0 {
                push_unique(&mut reasons, "stop-zero-step-nonzero");
                adapter_refused = true;
            }
            match rule.outcome {
                Outcome::Violated => {
                    push_unique(&mut reasons, "stop-zero-step-violated");
                    adapter_refused = true;
                }
                Outcome::Unknown => {
                    push_unique(&mut reasons, "stop-zero-step-unproven");
                    adapter_unknown = true;
                }
                Outcome::Satisfied => {}
            }
            if options.stop_reachable_violated {
                push_unique(&mut reasons, "stop-zero-step-violated");
                adapter_refused = true;
            }
        }
        if rule.id == "rule.track-selection-feedback"
            && rule.condition == Condition::Active
            && rule.outcome != Outcome::Satisfied
        {
            push_unique(
                &mut reasons,
                format!("track-selection-unproven:{}", outcome_name(rule.outcome)),
            );
            if rule.outcome == Outcome::Violated {
                adapter_refused = true;
            } else {
                adapter_unknown = true;
            }
        }
    }
    push_unique(
        &mut reasons,
        format!("sdk-{}", verdict_name(resolution.verdict)),
    );
    let verdict = if resolution.verdict == Verdict::BudgetExhausted {
        AdapterVerdict::BudgetExhausted
    } else if resolution.verdict == Verdict::Conflict
        || resolution.verdict == Verdict::Refused
        || adapter_refused
    {
        AdapterVerdict::Refused
    } else if resolution.verdict == Verdict::Unknown || !unsupported.is_empty() || adapter_unknown {
        AdapterVerdict::Unknown
    } else if resolution.verdict == Verdict::Admitted {
        AdapterVerdict::Admitted
    } else {
        AdapterVerdict::Unknown
    };
    AdapterOutcome {
        sdk_verdict: resolution.verdict,
        verdict,
        resolution,
        bindings,
        writer_count,
        reasons,
        unsupported,
    }
}

fn options_generation(snapshot: &Value) -> u64 {
    snapshot
        .get("generation")
        .and_then(Value::as_u64)
        .unwrap_or(0)
}

/// Evaluate the real declaration with the SDK verifier and the conservative
/// media checks.
pub fn evaluate_state(
    intent: &Value,
    vocabulary: &Value,
    state: &MediaOwnerState,
    snapshot_generation: u64,
    options: &EvalOptions,
) -> AdapterOutcome {
    let application = real_application();
    let application_revision = application
        .get("revision")
        .and_then(Value::as_str)
        .unwrap_or("media-app-r1");
    let snapshot = authored_snapshot(
        state,
        snapshot_generation,
        application_revision,
        options.track_change_supported,
        options.catalog_evidence,
    );
    let bindings = plan_bindings(
        state,
        snapshot_generation,
        options.plan,
        options.catalog_evidence,
    );
    let witnesses = witnesses_for(state, &bindings, options);
    evaluate_built(
        intent, vocabulary, state, &snapshot, bindings, &witnesses, options,
    )
}

/// Resolve multiple candidate plan variants through the SDK
/// `resolve_candidates` function with the same authored snapshot/witnesses.
pub fn resolve_plans(
    intent: &Value,
    vocabulary: &Value,
    state: &MediaOwnerState,
    snapshot_generation: u64,
    plans: &[PlanVariant],
    options: &EvalOptions,
    budget_per_candidate: usize,
) -> ResolveObservation {
    let application = real_application();
    let application_revision = application
        .get("revision")
        .and_then(Value::as_str)
        .unwrap_or("media-app-r1");
    let snapshot = authored_snapshot(
        state,
        snapshot_generation,
        application_revision,
        options.track_change_supported,
        options.catalog_evidence,
    );
    let candidates: Vec<Vec<SdkBinding>> = plans
        .iter()
        .map(|plan| plan_bindings(state, snapshot_generation, *plan, options.catalog_evidence))
        .collect();
    let witness_bindings = plan_bindings(
        state,
        snapshot_generation,
        PlanVariant::Canonical,
        options.catalog_evidence,
    );
    let mut witness_options = options.clone();
    witness_options.playback_feedback_missing = options.playback_feedback_missing;
    let witnesses = witnesses_for(state, &witness_bindings, &witness_options);
    let candidate = resolve_candidates(
        intent,
        &snapshot,
        &witnesses,
        candidates,
        budget_per_candidate,
    );
    let unsupported = scan_declaration(intent, vocabulary);
    let mut reasons = Vec::new();
    for issue in &unsupported {
        push_unique(&mut reasons, issue.code());
    }
    push_unique(
        &mut reasons,
        format!("sdk-{}", verdict_name(candidate.result.verdict)),
    );
    let sdk_verdict = candidate.result.verdict;
    let verdict = if sdk_verdict == Verdict::BudgetExhausted {
        AdapterVerdict::BudgetExhausted
    } else if sdk_verdict == Verdict::Conflict || sdk_verdict == Verdict::Refused {
        AdapterVerdict::Refused
    } else if candidate.selected_index.is_some() {
        let writer_count = transport_writer_count(&candidate.result.bindings);
        let feedback_bound = feedback_bound_current(state);
        let feedback_confirmed = owner_feedback_confirmed(state);
        if writer_count != 1 {
            push_unique(
                &mut reasons,
                if writer_count > 1 {
                    "multiple-writers"
                } else {
                    "no-single-writer"
                },
            );
            AdapterVerdict::Refused
        } else if !feedback_bound {
            push_unique(&mut reasons, "feedback-unavailable");
            AdapterVerdict::Refused
        } else if !feedback_confirmed {
            push_unique(&mut reasons, "owner-feedback-unconfirmed");
            AdapterVerdict::Unknown
        } else if unsupported.is_empty() {
            AdapterVerdict::Admitted
        } else {
            AdapterVerdict::Unknown
        }
    } else if sdk_verdict == Verdict::Admitted {
        AdapterVerdict::Admitted
    } else {
        AdapterVerdict::Unknown
    };
    ResolveObservation {
        sdk_verdict,
        verdict,
        selected_index: candidate.selected_index,
        candidate,
        reasons,
        unsupported,
    }
}

/// Media session adapter that couples owner-state transitions with snapshot
/// binding generation increments. Refused transitions leave both the owner
/// state and binding generation untouched.
#[derive(Debug, Clone, PartialEq)]
pub struct MediaAdapter {
    pub trace: crate::owner::MediaOwnerTrace,
    pub binding_generation: u64,
}

impl MediaAdapter {
    pub fn new(owner_id: &str, encoder_id: &str, destination_id: &str) -> Result<Self, String> {
        Ok(Self {
            trace: crate::owner::MediaOwnerTrace::new(owner_id, encoder_id, destination_id)?,
            binding_generation: 1,
        })
    }

    fn bump_generation(&mut self) {
        self.binding_generation = self.binding_generation.saturating_add(1);
    }

    pub fn state(&self) -> &MediaOwnerState {
        &self.trace.state
    }

    pub fn enqueue(&mut self, operation: &str, value: Value) -> (Option<Delta>, Transition) {
        self.trace.enqueue(operation, value)
    }

    pub fn replace_owner(&mut self, owner_id: &str) -> Result<Transition, String> {
        let transition = self.trace.replace_owner(owner_id)?;
        if transition.refused.is_none() {
            self.bump_generation();
        }
        Ok(transition)
    }

    pub fn bind_feedback_raw(
        &mut self,
        owner: Option<MediaBinding>,
        encoder: Option<MediaBinding>,
        destination: Option<MediaBinding>,
    ) -> Transition {
        let transition = self.trace.bind_feedback_raw(owner, encoder, destination);
        if transition.feedback_bound {
            self.bump_generation();
        }
        transition
    }

    pub fn remove_encoder(&mut self, fallback_id: Option<&str>) -> Transition {
        let transition = self.trace.remove_encoder(fallback_id);
        if transition.refused.is_none() {
            self.bump_generation();
        }
        transition
    }

    pub fn change_destination(&mut self, destination_id: &str) -> Result<Transition, String> {
        let transition = self.trace.change_destination(destination_id)?;
        if transition.refused.is_none() {
            self.bump_generation();
        }
        Ok(transition)
    }

    pub fn withdraw_feedback(&mut self) -> Transition {
        let transition = self.trace.withdraw_feedback();
        if transition.refused.is_none() {
            self.bump_generation();
        }
        transition
    }

    pub fn owner_receipt_raw(
        &mut self,
        delta: &Delta,
        owner: Option<MediaBinding>,
        encoder: Option<MediaBinding>,
        destination: Option<MediaBinding>,
        confirmed_state: &Value,
    ) -> Transition {
        let transition =
            self.trace
                .owner_receipt_raw(delta, owner, encoder, destination, confirmed_state);
        if transition.confirmed {
            self.bump_generation();
        }
        transition
    }

    pub fn evaluate(
        &self,
        options: &EvalOptions,
        intent: &Value,
        vocabulary: &Value,
    ) -> AdapterOutcome {
        evaluate_state(
            intent,
            vocabulary,
            &self.trace.state,
            self.binding_generation,
            options,
        )
    }

    pub fn resolve(
        &self,
        options: &EvalOptions,
        plans: &[PlanVariant],
        intent: &Value,
        vocabulary: &Value,
        budget_per_candidate: usize,
    ) -> ResolveObservation {
        resolve_plans(
            intent,
            vocabulary,
            &self.trace.state,
            self.binding_generation,
            plans,
            options,
            budget_per_candidate,
        )
    }
}

fn parse_plan_list(value: &Value) -> Result<Vec<PlanVariant>, String> {
    let array = value
        .as_array()
        .ok_or_else(|| "plans must be an array".to_owned())?;
    let mut plans = Vec::new();
    for item in array {
        let name = item
            .as_str()
            .ok_or_else(|| "plan variant must be a string".to_owned())?;
        plans.push(
            PlanVariant::parse(name).ok_or_else(|| format!("unknown plan variant {name:?}"))?,
        );
    }
    Ok(plans)
}

fn options_from_step(step: &Value) -> Result<(EvalOptions, usize), String> {
    let plan = match step.get("plan").and_then(Value::as_str) {
        Some(name) => {
            PlanVariant::parse(name).ok_or_else(|| format!("unknown plan variant {name:?}"))?
        }
        None => PlanVariant::Canonical,
    };
    let perceptible = match step.get("perceptible") {
        None => Some(true),
        Some(value) if value.is_null() => None,
        Some(value) => Some(
            value
                .as_bool()
                .ok_or_else(|| "perceptible must be bool or null".to_owned())?,
        ),
    };
    let budget = step.get("budget").and_then(Value::as_u64).unwrap_or(128) as usize;
    Ok((
        EvalOptions {
            plan,
            stop_actions: step
                .get("stop_actions")
                .and_then(Value::as_u64)
                .unwrap_or(0),
            stop_reachable_violated: step
                .get("stop_reachable_violated")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            stop_witness_missing: step
                .get("stop_witness_missing")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            perceptible,
            track_change_supported: step
                .get("track_change_supported")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            track_feedback_available: step
                .get("track_feedback_available")
                .and_then(Value::as_bool)
                .unwrap_or(true),
            track_guard_satisfied: step
                .get("track_guard_satisfied")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            modalities_array: step
                .get("modalities_array")
                .and_then(Value::as_bool)
                .unwrap_or(true),
            catalog_evidence: step
                .get("catalog_evidence")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            playback_feedback_missing: step
                .get("playback_feedback_missing")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            playback_feedback_violated: step
                .get("playback_feedback_violated")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            budget,
        },
        budget,
    ))
}

fn check_rule_expectations(
    expected: &Value,
    rules: &[RuleResult],
    prefix: &str,
    errors: &mut Vec<String>,
) {
    if let Some(expected_rules) = expected.get("rules").and_then(Value::as_object) {
        for (rule_id, expected_outcome) in expected_rules {
            let Some(rule) = rules.iter().find(|rule| rule.id == *rule_id) else {
                errors.push(format!("{prefix}: missing rule result {rule_id}"));
                continue;
            };
            let actual = outcome_name(rule.outcome);
            if expected_outcome.as_str() != Some(actual) {
                errors.push(format!(
                    "{prefix}: rule {rule_id} outcome {actual} != expected {expected_outcome}"
                ));
            }
        }
    }
    if let Some(expected_conditions) = expected.get("rule_conditions").and_then(Value::as_object) {
        for (rule_id, expected_condition) in expected_conditions {
            let Some(rule) = rules.iter().find(|rule| rule.id == *rule_id) else {
                errors.push(format!("{prefix}: missing rule result {rule_id}"));
                continue;
            };
            let actual = condition_label(rule.condition);
            if expected_condition.as_str() != Some(actual) {
                errors.push(format!(
                    "{prefix}: rule {rule_id} condition {actual} != expected {expected_condition}"
                ));
            }
        }
    }
}

fn check_reasons(expected: &Value, reasons: &[String], prefix: &str, errors: &mut Vec<String>) {
    if let Some(contains) = expected.get("reasons_contains").and_then(Value::as_array) {
        for wanted in contains.iter().filter_map(Value::as_str) {
            if !reasons.iter().any(|reason| reason.contains(wanted)) {
                errors.push(format!(
                    "{prefix}: reasons {reasons:?} do not contain {wanted:?}"
                ));
            }
        }
    }
    if let Some(absent) = expected
        .get("reasons_not_contains")
        .and_then(Value::as_array)
    {
        for unwanted in absent.iter().filter_map(Value::as_str) {
            if reasons.iter().any(|reason| reason.contains(unwanted)) {
                errors.push(format!(
                    "{prefix}: reasons {reasons:?} unexpectedly contain {unwanted:?}"
                ));
            }
        }
    }
}

fn check_adapter_transition(
    step_op: &str,
    expected: &Value,
    before: &MediaOwnerState,
    before_generation: u64,
    after: &MediaOwnerState,
    after_generation: u64,
    result: &Transition,
    receipt_delta_id: Option<u64>,
    receipt_owner_identity: Option<String>,
    prefix: &str,
    errors: &mut Vec<String>,
) {
    let expected_accepted: Vec<u64> = expected
        .get("accepted")
        .and_then(Value::as_array)
        .map(|items| items.iter().filter_map(Value::as_u64).collect())
        .unwrap_or_default();
    if result.accepted != expected_accepted {
        errors.push(format!(
            "{prefix}: accepted {:?} != expected {:?}",
            result.accepted, expected_accepted
        ));
    }
    let expected_cancelled: Vec<u64> = expected
        .get("cancelled")
        .and_then(Value::as_array)
        .map(|items| items.iter().filter_map(Value::as_u64).collect())
        .unwrap_or_default();
    if result.cancelled != expected_cancelled {
        errors.push(format!(
            "{prefix}: cancelled {:?} != expected {:?}",
            result.cancelled, expected_cancelled
        ));
    }
    let expected_refused = expected
        .get("refused")
        .and_then(Value::as_str)
        .map(str::to_owned);
    if result.refused != expected_refused {
        errors.push(format!(
            "{prefix}: refused {:?} != expected {:?}",
            result.refused, expected_refused
        ));
    }
    if step_op == "receipt" {
        let expected_confirmed = expected.get("refused").is_none();
        if result.confirmed != expected_confirmed {
            errors.push(format!(
                "{prefix}: confirmed {} != expected {}",
                result.confirmed, expected_confirmed
            ));
        }
        if result.confirmed && result.owner_receipt != receipt_owner_identity {
            errors.push(format!(
                "{prefix}: owner_receipt {:?} != expected {:?}",
                result.owner_receipt, receipt_owner_identity
            ));
        }
    }
    if step_op == "bind_feedback" {
        let expected_bound = expected.get("refused").is_none();
        if result.feedback_bound != expected_bound {
            errors.push(format!(
                "{prefix}: feedback_bound {} != expected {}",
                result.feedback_bound, expected_bound
            ));
        }
    }
    if result.refused.is_some() && (after != before || after_generation != before_generation) {
        errors.push(format!(
            "{prefix}: refused transition changed state or binding generation"
        ));
    }
    if let Some(expected_confirmed) = expected.get("confirmed") {
        if expected_confirmed.as_str() != Some(after.confirmed_state.as_str()) {
            errors.push(format!(
                "{prefix}: confirmed {:?} != expected {expected_confirmed}",
                after.confirmed_state
            ));
        }
    }
    if let Some(expected_playing) = expected.get("playing") {
        let actual = match after.playing {
            Some(value) => json!(value),
            None => Value::Null,
        };
        if &actual != expected_playing {
            errors.push(format!(
                "{prefix}: playing {actual} != expected {expected_playing}"
            ));
        }
    }
    if let Some(expected_feedback) = expected.get("feedback_available") {
        if expected_feedback.as_bool() != Some(after.feedback_available) {
            errors.push(format!(
                "{prefix}: feedback_available {} != expected {expected_feedback}",
                after.feedback_available
            ));
        }
    }
    if let Some(expected_encoder) = expected.get("encoder") {
        let actual = after
            .encoder
            .as_ref()
            .map(MediaBinding::to_json)
            .unwrap_or(Value::Null);
        if &actual != expected_encoder {
            errors.push(format!(
                "{prefix}: encoder {actual} != expected {expected_encoder}"
            ));
        }
    }
    if let Some(expected_owner) = expected.get("owner") {
        if &after.owner.to_json() != expected_owner {
            errors.push(format!(
                "{prefix}: owner {} != expected {expected_owner}",
                after.owner.to_json()
            ));
        }
    }
    if let Some(expected_destination) = expected.get("destination") {
        if &after.destination.to_json() != expected_destination {
            errors.push(format!(
                "{prefix}: destination {} != expected {expected_destination}",
                after.destination.to_json()
            ));
        }
    }
    if let Some(expected_pending) = expected.get("pending") {
        let actual = json!(after
            .pending
            .iter()
            .map(|delta| delta.delta_id)
            .collect::<Vec<_>>());
        if &actual != expected_pending {
            errors.push(format!(
                "{prefix}: pending {actual} != expected {expected_pending}"
            ));
        }
    }
    if let Some(expected_effects) = expected.get("effects") {
        if expected_effects.as_u64() != Some(after.effect_count) {
            errors.push(format!(
                "{prefix}: effects {} != expected {expected_effects}",
                after.effect_count
            ));
        }
    }
    if result.confirmed {
        if after.effect_count != before.effect_count + 1 {
            errors.push(format!(
                "{prefix}: confirmed receipt did not increment effect count once"
            ));
        }
        if let Some(delta_id) = receipt_delta_id {
            if after.pending.iter().any(|delta| delta.delta_id == delta_id) {
                errors.push(format!(
                    "{prefix}: confirmed receipt did not consume delta {delta_id}"
                ));
            }
        }
    } else if after.effect_count != before.effect_count {
        errors.push(format!(
            "{prefix}: non-confirmed transition changed effect count"
        ));
    }
    if let Some(expected_generation) = expected.get("generation") {
        if expected_generation.as_u64() != Some(after_generation) {
            errors.push(format!(
                "{prefix}: binding generation {after_generation} != expected {expected_generation}"
            ));
        }
    }
}

/// In-memory diagnostic declaration variants used by tests and fixtures.
///
/// Only the `"authored"` mode returns the exact pinned declaration. Other
/// modes are diagnostic projections that isolate verifier limitations. No
/// on-disk declaration is mutated.
pub fn fixture_intent(mode: &str) -> Result<Value, String> {
    let mut intent = real_intent();
    match mode {
        "authored" => Ok(intent),
        "unsupported-predicate" | "unsupported-predicate-any" => {
            if let Some(rules) = intent.get_mut("rules").and_then(Value::as_array_mut) {
                let expression = if mode == "unsupported-predicate" {
                    json!({
                        "name": "adjacency",
                        "subject": "control.play",
                        "arguments": {"paired_with": "control.pause"}
                    })
                } else {
                    json!({
                        "any": [
                            {
                                "name": "adjacency",
                                "subject": "control.stop",
                                "arguments": {}
                            },
                            {
                                "name": "reachable",
                                "subject": "control.stop",
                                "arguments": {"actions": 0}
                            }
                        ]
                    })
                };
                let subjects = if mode == "unsupported-predicate" {
                    json!(["control.play"])
                } else {
                    json!(["control.stop"])
                };
                rules.push(json!({
                    "id": "rule.diagnostic-unsupported-predicate",
                    "subjects": subjects,
                    "strength": "must",
                    "expression": expression,
                    "reason": "Diagnostic unsupported predicate probe."
                }));
            }
            Ok(intent)
        }
        "unsupported-group-relation" => {
            if let Some(groups) = intent.get_mut("groups").and_then(Value::as_array_mut) {
                for group in groups {
                    if group.get("id").and_then(Value::as_str) == Some("group.catalog-navigation") {
                        group["relations"] = json!(["same-surface", "mirroring"]);
                    }
                }
            }
            Ok(intent)
        }
        "declared-vocabulary-type-mismatch" => {
            if let Some(rules) = intent.get_mut("rules").and_then(Value::as_array_mut) {
                for rule in rules {
                    if rule.get("id").and_then(Value::as_str)
                        == Some("rule.stop-reachable-with-status")
                    {
                        rule["expression"]["all"][1]["arguments"]["modalities"] =
                            json!("visual,audible");
                    }
                }
            }
            Ok(intent)
        }
        "sdk-rule-subject-group" => {
            if let Some(rules) = intent.get_mut("rules").and_then(Value::as_array_mut) {
                for rule in rules {
                    if rule.get("id").and_then(Value::as_str)
                        == Some("rule.transport-single-surface-preference")
                    {
                        rule["subjects"] = json!(["group.transport"]);
                    }
                }
            }
            Ok(intent)
        }
        other => Err(format!("unknown diagnostic intent mode {other:?}")),
    }
}

/// Run adapter trace cases from a JSON document. Supports owner-state
/// operations plus `evaluate` and `resolve` SDK invocations with expected
/// verdicts, rule outcomes, selection indices and reason fragments.
pub fn run_adapter_cases(document: &Value) -> Result<usize, Vec<String>> {
    let vocabulary = real_vocabulary();
    let Some(cases) = document.get("cases").and_then(Value::as_array) else {
        return Err(vec!["adapter trace document has no cases array".to_owned()]);
    };
    let mut errors = Vec::new();
    for case in cases {
        let case_id = case
            .get("id")
            .and_then(Value::as_str)
            .unwrap_or("<unknown-case>");
        let intent_mode = case
            .get("intent")
            .and_then(Value::as_str)
            .unwrap_or("authored");
        let intent = match fixture_intent(intent_mode) {
            Ok(intent) => intent,
            Err(error) => {
                errors.push(format!("{case_id}: {error}"));
                continue;
            }
        };
        let Some(initial) = case.get("initial") else {
            errors.push(format!("{case_id}: missing initial"));
            continue;
        };
        let owner = initial.get("owner").and_then(parse_media_binding);
        let encoder = initial.get("encoder").and_then(parse_media_binding);
        let destination = initial.get("destination").and_then(parse_media_binding);
        let (Some(owner), Some(encoder), Some(destination)) = (owner, encoder, destination) else {
            errors.push(format!("{case_id}: malformed initial bindings"));
            continue;
        };
        let mut adapter =
            match MediaAdapter::new(&owner.identity, &encoder.identity, &destination.identity) {
                Ok(adapter) => adapter,
                Err(error) => {
                    errors.push(format!("{case_id}: {error}"));
                    continue;
                }
            };
        let mut deltas: BTreeMap<u64, Delta> = BTreeMap::new();
        let Some(steps) = case.get("steps").and_then(Value::as_array) else {
            errors.push(format!("{case_id}: missing steps"));
            continue;
        };
        for (index, step) in steps.iter().enumerate() {
            let step_no = index + 1;
            let op = step.get("op").and_then(Value::as_str).unwrap_or("");
            let prefix = format!("{case_id} step {step_no} ({op})");
            let expected = step.get("expect").cloned().unwrap_or(Value::Null);
            match op {
                "evaluate" => {
                    let (options, _) = match options_from_step(step) {
                        Ok(value) => value,
                        Err(error) => {
                            errors.push(format!("{prefix}: {error}"));
                            continue;
                        }
                    };
                    let outcome = adapter.evaluate(&options, &intent, &vocabulary);
                    if let Some(expected_verdict) =
                        expected.get("sdk_verdict").and_then(Value::as_str)
                    {
                        if expected_verdict != verdict_name(outcome.sdk_verdict) {
                            errors.push(format!(
                                "{prefix}: sdk verdict {} != expected {expected_verdict}",
                                verdict_name(outcome.sdk_verdict)
                            ));
                        }
                    }
                    if let Some(expected_decision) =
                        expected.get("decision").and_then(Value::as_str)
                    {
                        if expected_decision != outcome.verdict.as_str() {
                            errors.push(format!(
                                "{prefix}: decision {} != expected {expected_decision}",
                                outcome.verdict.as_str()
                            ));
                        }
                    }
                    if let Some(expected_writers) =
                        expected.get("writer_count").and_then(Value::as_u64)
                    {
                        if expected_writers as usize != outcome.writer_count {
                            errors.push(format!(
                                "{prefix}: writer_count {} != expected {expected_writers}",
                                outcome.writer_count
                            ));
                        }
                    }
                    check_rule_expectations(
                        &expected,
                        &outcome.resolution.rules,
                        &prefix,
                        &mut errors,
                    );
                    check_reasons(&expected, &outcome.reasons, &prefix, &mut errors);
                }
                "resolve" => {
                    let (options, budget) = match options_from_step(step) {
                        Ok(value) => value,
                        Err(error) => {
                            errors.push(format!("{prefix}: {error}"));
                            continue;
                        }
                    };
                    let plans = match parse_plan_list(step.get("plans").unwrap_or(&Value::Null)) {
                        Ok(plans) => plans,
                        Err(error) => {
                            errors.push(format!("{prefix}: {error}"));
                            continue;
                        }
                    };
                    let observation =
                        adapter.resolve(&options, &plans, &intent, &vocabulary, budget);
                    if let Some(expected_verdict) =
                        expected.get("sdk_verdict").and_then(Value::as_str)
                    {
                        if expected_verdict != verdict_name(observation.sdk_verdict) {
                            errors.push(format!(
                                "{prefix}: sdk verdict {} != expected {expected_verdict}",
                                verdict_name(observation.sdk_verdict)
                            ));
                        }
                    }
                    if let Some(expected_decision) =
                        expected.get("decision").and_then(Value::as_str)
                    {
                        if expected_decision != observation.verdict.as_str() {
                            errors.push(format!(
                                "{prefix}: decision {} != expected {expected_decision}",
                                observation.verdict.as_str()
                            ));
                        }
                    }
                    if let Some(expected_selected) = expected.get("selected_index") {
                        let actual = observation
                            .selected_index
                            .map(|index| json!(index))
                            .unwrap_or(Value::Null);
                        if &actual != expected_selected {
                            errors.push(format!(
                                "{prefix}: selected_index {actual} != expected {expected_selected}"
                            ));
                        }
                    }
                    check_reasons(&expected, &observation.reasons, &prefix, &mut errors);
                }
                _ => {
                    let before = adapter.state().clone();
                    let before_generation = adapter.binding_generation;
                    let mut receipt_delta_id = None;
                    let mut receipt_owner_identity = None;
                    let result = match op {
                        "enqueue" => {
                            let operation =
                                step.get("operation").and_then(Value::as_str).unwrap_or("");
                            let value = step.get("value").cloned().unwrap_or(Value::Null);
                            let (delta, result) = adapter.enqueue(operation, value);
                            if let Some(delta) = delta {
                                deltas.insert(delta.delta_id, delta);
                            }
                            result
                        }
                        "replace_owner" => {
                            let owner_id = step.get("owner").and_then(Value::as_str).unwrap_or("");
                            match adapter.replace_owner(owner_id) {
                                Ok(result) => result,
                                Err(error) => {
                                    errors.push(format!("{prefix}: {error}"));
                                    continue;
                                }
                            }
                        }
                        "bind_feedback" => {
                            let owner = step.get("owner").and_then(parse_media_binding);
                            let encoder = step.get("encoder").and_then(parse_media_binding);
                            let destination = step.get("destination").and_then(parse_media_binding);
                            adapter.bind_feedback_raw(owner, encoder, destination)
                        }
                        "remove_encoder" => {
                            let fallback = step.get("fallback").and_then(Value::as_str);
                            adapter.remove_encoder(fallback)
                        }
                        "change_destination" => {
                            let destination = step
                                .get("destination")
                                .and_then(Value::as_str)
                                .unwrap_or("");
                            match adapter.change_destination(destination) {
                                Ok(result) => result,
                                Err(error) => {
                                    errors.push(format!("{prefix}: {error}"));
                                    continue;
                                }
                            }
                        }
                        "withdraw_feedback" => adapter.withdraw_feedback(),
                        "receipt" => {
                            let Some(delta_id) = step.get("delta").and_then(Value::as_u64) else {
                                errors.push(format!("{prefix}: receipt missing delta id"));
                                continue;
                            };
                            let Some(original) = deltas.get(&delta_id).cloned() else {
                                errors.push(format!("{prefix}: unknown delta {delta_id}"));
                                continue;
                            };
                            let mut delta = original;
                            if let Some(operation) =
                                step.get("mutated_operation").and_then(Value::as_str)
                            {
                                delta.operation = operation.to_owned();
                            }
                            if let Some(value) = step.get("mutated_value") {
                                delta.value = value.clone();
                            }
                            receipt_delta_id = Some(delta_id);
                            let owner = match step.get("owner") {
                                Some(value) => parse_media_binding(value),
                                None => Some(adapter.state().owner.clone()),
                            };
                            let encoder = match step.get("encoder") {
                                Some(value) => parse_media_binding(value),
                                None => match adapter.state().encoder.clone() {
                                    Some(binding) => Some(binding),
                                    None => Some(delta.encoder_binding()),
                                },
                            };
                            let destination = match step.get("destination") {
                                Some(value) => parse_media_binding(value),
                                None => Some(adapter.state().destination.clone()),
                            };
                            receipt_owner_identity =
                                owner.as_ref().map(|binding| binding.identity.clone());
                            let confirmed_state = step
                                .get("confirmed_state")
                                .cloned()
                                .unwrap_or_else(|| json!("paused"));
                            adapter.owner_receipt_raw(
                                &delta,
                                owner,
                                encoder,
                                destination,
                                &confirmed_state,
                            )
                        }
                        _ => {
                            errors.push(format!("{prefix}: unsupported op {op:?}"));
                            continue;
                        }
                    };
                    check_adapter_transition(
                        op,
                        &expected,
                        &before,
                        before_generation,
                        adapter.state(),
                        adapter.binding_generation,
                        &result,
                        receipt_delta_id,
                        receipt_owner_identity,
                        &prefix,
                        &mut errors,
                    );
                }
            }
        }
    }
    if errors.is_empty() {
        Ok(cases.len())
    } else {
        Err(errors)
    }
}
