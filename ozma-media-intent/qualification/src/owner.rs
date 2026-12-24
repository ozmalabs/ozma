// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Rust port of the I5 media-owner reference state machine plus the
//! machine-executable readiness-vector runner.
//!
//! This module models owner, encoder and destination bindings as distinct
//! identity/generation pairs. It performs no media I/O, opens no device and
//! claims no physical playback or encoding outcome. It is a deterministic
//! transition model used for native/WASM parity against the provided corpus.

use serde_json::{json, Value};
use std::collections::BTreeMap;

/// Stable identity plus positive integer generation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MediaBinding {
    pub identity: String,
    pub generation: u64,
}

impl MediaBinding {
    pub fn new(identity: impl Into<String>, generation: u64) -> Self {
        Self {
            identity: identity.into(),
            generation,
        }
    }

    pub fn next(&self, identity: Option<&str>) -> Self {
        Self {
            identity: identity.unwrap_or(&self.identity).to_owned(),
            generation: self.generation.saturating_add(1),
        }
    }

    pub fn to_json(&self) -> Value {
        json!([self.identity, self.generation])
    }
}

/// Parse `[identity, generation]`; booleans, zero, negative or non-integer
/// generations and empty identities are rejected.
pub fn parse_media_binding(value: &Value) -> Option<MediaBinding> {
    let pair = value.as_array()?;
    if pair.len() != 2 {
        return None;
    }
    let identity = pair[0].as_str()?;
    if identity.trim().is_empty() {
        return None;
    }
    let generation_value = &pair[1];
    if generation_value.is_boolean() {
        return None;
    }
    let generation = generation_value.as_u64()?;
    if generation == 0 {
        return None;
    }
    Some(MediaBinding {
        identity: identity.to_owned(),
        generation,
    })
}

#[derive(Debug, Clone, PartialEq)]
pub struct Delta {
    pub delta_id: u64,
    pub owner_id: String,
    pub owner_generation: u64,
    pub encoder_id: String,
    pub encoder_generation: u64,
    pub destination_id: String,
    pub destination_generation: u64,
    pub operation: String,
    pub value: Value,
}

impl Delta {
    pub fn owner_binding(&self) -> MediaBinding {
        MediaBinding::new(self.owner_id.clone(), self.owner_generation)
    }

    pub fn encoder_binding(&self) -> MediaBinding {
        MediaBinding::new(self.encoder_id.clone(), self.encoder_generation)
    }

    pub fn destination_binding(&self) -> MediaBinding {
        MediaBinding::new(self.destination_id.clone(), self.destination_generation)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct MediaOwnerState {
    pub owner: MediaBinding,
    pub encoder: Option<MediaBinding>,
    pub destination: MediaBinding,
    pub playing: Option<bool>,
    pub feedback_available: bool,
    pub confirmed_state: String,
    pub confirmed_encoder: MediaBinding,
    pub confirmed_destination: MediaBinding,
    pub feedback_binding: Option<(MediaBinding, MediaBinding, MediaBinding)>,
    pub pending: Vec<Delta>,
    pub cancelled: Vec<u64>,
    pub effect_count: u64,
}

/// One transition outcome, matching the Python reference fixture vocabulary.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Transition {
    pub accepted: Vec<u64>,
    pub cancelled: Vec<u64>,
    pub refused: Option<String>,
    pub owner_receipt: Option<String>,
    pub confirmed: bool,
    pub feedback_bound: bool,
}

impl Transition {
    fn empty() -> Self {
        Self {
            accepted: Vec::new(),
            cancelled: Vec::new(),
            refused: None,
            owner_receipt: None,
            confirmed: false,
            feedback_bound: false,
        }
    }

    fn refused(reason: &str) -> Self {
        Self {
            refused: Some(reason.to_owned()),
            ..Self::empty()
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct MediaOwnerTrace {
    pub state: MediaOwnerState,
    next_delta_id: u64,
}

impl MediaOwnerTrace {
    pub fn new(owner_id: &str, encoder_id: &str, destination_id: &str) -> Result<Self, String> {
        if [owner_id, encoder_id, destination_id]
            .iter()
            .any(|value| value.trim().is_empty())
        {
            return Err("media owner, encoder, and destination identities are required".to_owned());
        }
        let owner = MediaBinding::new(owner_id, 1);
        let encoder = MediaBinding::new(encoder_id, 1);
        let destination = MediaBinding::new(destination_id, 1);
        Ok(Self {
            state: MediaOwnerState {
                owner: owner.clone(),
                encoder: Some(encoder.clone()),
                destination: destination.clone(),
                playing: Some(true),
                feedback_available: true,
                confirmed_state: "playing".to_owned(),
                confirmed_encoder: encoder.clone(),
                confirmed_destination: destination.clone(),
                feedback_binding: Some((owner, encoder, destination)),
                pending: Vec::new(),
                cancelled: Vec::new(),
                effect_count: 0,
            },
            next_delta_id: 1,
        })
    }

    pub fn current_triple(&self) -> Option<(MediaBinding, MediaBinding, MediaBinding)> {
        let encoder = self.state.encoder.clone()?;
        Some((
            self.state.owner.clone(),
            encoder,
            self.state.destination.clone(),
        ))
    }

    /// True only when feedback is available and bound to the exact current
    /// owner, encoder and destination generations.
    pub fn feedback_matches_current(&self) -> bool {
        self.state.feedback_available
            && self.state.encoder.is_some()
            && self.state.feedback_binding == self.current_triple()
    }

    pub fn enqueue(&mut self, operation: &str, value: Value) -> (Option<Delta>, Transition) {
        if self.state.encoder.is_none() {
            return (None, Transition::refused("encoder_unavailable"));
        }
        if !self.feedback_matches_current() {
            return (
                None,
                Transition::refused("required_owner_feedback_unavailable"),
            );
        }
        let encoder = self.state.encoder.clone().expect("checked above");
        let delta = Delta {
            delta_id: self.next_delta_id,
            owner_id: self.state.owner.identity.clone(),
            owner_generation: self.state.owner.generation,
            encoder_id: encoder.identity,
            encoder_generation: encoder.generation,
            destination_id: self.state.destination.identity.clone(),
            destination_generation: self.state.destination.generation,
            operation: operation.to_owned(),
            value,
        };
        self.next_delta_id = self.next_delta_id.saturating_add(1);
        self.state.pending.push(delta.clone());
        let mut transition = Transition::empty();
        transition.accepted.push(delta.delta_id);
        (Some(delta), transition)
    }

    pub fn replace_owner(&mut self, owner_id: &str) -> Result<Transition, String> {
        if owner_id.trim().is_empty() {
            return Err("playback owner identity is required".to_owned());
        }
        let cancelled: Vec<u64> = self
            .state
            .pending
            .iter()
            .map(|delta| delta.delta_id)
            .collect();
        self.state.owner = self.state.owner.next(Some(owner_id));
        self.state.feedback_available = false;
        self.state.feedback_binding = None;
        self.state.playing = None;
        self.state.confirmed_state = "unknown".to_owned();
        self.state.pending.clear();
        self.state.cancelled.extend(cancelled.iter().copied());
        Ok(Transition {
            cancelled,
            ..Transition::empty()
        })
    }

    pub fn bind_feedback_raw(
        &mut self,
        owner: Option<MediaBinding>,
        encoder: Option<MediaBinding>,
        destination: Option<MediaBinding>,
    ) -> Transition {
        let current = self.current_triple();
        let generations = match (&owner, &encoder, &destination) {
            (Some(owner), Some(encoder), Some(destination)) => {
                (owner.generation, encoder.generation, destination.generation)
            }
            _ => (0, 0, 0),
        };
        let malformed = owner.is_none()
            || encoder.is_none()
            || destination.is_none()
            || generations.0 == 0
            || generations.1 == 0
            || generations.2 == 0;
        let matches = !malformed
            && match (&current, &owner, &encoder, &destination) {
                (
                    Some((current_owner, current_encoder, current_destination)),
                    Some(owner),
                    Some(encoder),
                    Some(destination),
                ) => {
                    owner == current_owner
                        && encoder == current_encoder
                        && destination == current_destination
                }
                _ => false,
            };
        if self.state.encoder.is_none() || !self.state.pending.is_empty() || !matches {
            return Transition::refused("stale_or_unbound_owner_feedback");
        }
        if self.state.feedback_available && self.state.feedback_binding == current {
            return Transition::refused("feedback_binding_already_current");
        }
        self.state.feedback_available = true;
        self.state.feedback_binding = current;
        Transition {
            feedback_bound: true,
            ..Transition::empty()
        }
    }

    pub fn remove_encoder(&mut self, fallback_id: Option<&str>) -> Transition {
        let Some(old) = self.state.encoder.clone() else {
            return Transition::refused("encoder_already_unavailable");
        };
        let cancelled: Vec<u64> = self
            .state
            .pending
            .iter()
            .filter(|delta| {
                delta.encoder_id == old.identity && delta.encoder_generation == old.generation
            })
            .map(|delta| delta.delta_id)
            .collect();
        self.state.encoder = fallback_id
            .map(|identity| MediaBinding::new(identity, old.generation.saturating_add(1)));
        self.state.feedback_available = false;
        self.state.feedback_binding = None;
        self.state.playing = None;
        self.state.confirmed_state = "unknown".to_owned();
        self.state
            .pending
            .retain(|delta| !cancelled.contains(&delta.delta_id));
        self.state.cancelled.extend(cancelled.iter().copied());
        Transition {
            cancelled,
            ..Transition::empty()
        }
    }

    pub fn change_destination(&mut self, destination_id: &str) -> Result<Transition, String> {
        if destination_id.trim().is_empty() {
            return Err("audio destination identity is required".to_owned());
        }
        let cancelled: Vec<u64> = self
            .state
            .pending
            .iter()
            .filter(|delta| {
                delta.destination_id == self.state.destination.identity
                    && delta.destination_generation == self.state.destination.generation
            })
            .map(|delta| delta.delta_id)
            .collect();
        self.state.destination = self.state.destination.next(Some(destination_id));
        self.state.feedback_available = false;
        self.state.feedback_binding = None;
        self.state.playing = None;
        self.state.confirmed_state = "unknown".to_owned();
        self.state
            .pending
            .retain(|delta| !cancelled.contains(&delta.delta_id));
        self.state.cancelled.extend(cancelled.iter().copied());
        Ok(Transition {
            cancelled,
            ..Transition::empty()
        })
    }

    pub fn withdraw_feedback(&mut self) -> Transition {
        let cancelled: Vec<u64> = self
            .state
            .pending
            .iter()
            .map(|delta| delta.delta_id)
            .collect();
        self.state.feedback_available = false;
        self.state.feedback_binding = None;
        self.state.pending.clear();
        self.state.cancelled.extend(cancelled.iter().copied());
        Transition {
            cancelled,
            ..Transition::empty()
        }
    }

    /// Raw receipt application. `confirmed_state` is checked before binding
    /// generations and queued-delta identity, matching the Python oracle.
    pub fn owner_receipt_raw(
        &mut self,
        delta: &Delta,
        owner: Option<MediaBinding>,
        encoder: Option<MediaBinding>,
        destination: Option<MediaBinding>,
        confirmed_state: &Value,
    ) -> Transition {
        let Some(confirmed_state) = confirmed_state.as_str() else {
            return Transition::refused("invalid_owner_receipt_state");
        };
        if !matches!(confirmed_state, "playing" | "paused" | "stopped") {
            return Transition::refused("invalid_owner_receipt_state");
        }
        let (Some(owner), Some(encoder), Some(destination)) = (owner, encoder, destination) else {
            return Transition::refused("stale_or_unbound_owner_receipt");
        };
        if owner.generation == 0 || encoder.generation == 0 || destination.generation == 0 {
            return Transition::refused("stale_or_unbound_owner_receipt");
        }
        let state = &self.state;
        let queued_delta = state
            .pending
            .iter()
            .find(|item| item.delta_id == delta.delta_id);
        let current_triple = match &state.encoder {
            Some(encoder) => Some((
                state.owner.clone(),
                encoder.clone(),
                state.destination.clone(),
            )),
            None => None,
        };
        let binding_matches = state.feedback_available
            && current_triple.is_some()
            && state.feedback_binding == current_triple
            && queued_delta == Some(delta)
            && state.encoder.as_ref().is_some_and(|bound_encoder| {
                delta.owner_id == state.owner.identity
                    && delta.owner_generation == state.owner.generation
                    && delta.encoder_id == bound_encoder.identity
                    && delta.encoder_generation == bound_encoder.generation
                    && delta.destination_id == state.destination.identity
                    && delta.destination_generation == state.destination.generation
            });
        let receipt_owner = &owner;
        if !binding_matches
            || receipt_owner.identity != state.owner.identity
            || receipt_owner.generation != state.owner.generation
            || encoder.identity
                != state
                    .encoder
                    .as_ref()
                    .map(|b| b.identity.as_str())
                    .unwrap_or("")
            || encoder.generation != state.encoder.as_ref().map(|b| b.generation).unwrap_or(0)
            || destination.identity != state.destination.identity
            || destination.generation != state.destination.generation
        {
            return Transition::refused("stale_or_unbound_owner_receipt");
        }
        let delta_id = delta.delta_id;
        let owner_identity = owner.identity.clone();
        self.state.pending.retain(|item| item.delta_id != delta_id);
        self.state.confirmed_state = confirmed_state.to_owned();
        self.state.confirmed_encoder = encoder;
        self.state.confirmed_destination = destination;
        self.state.playing = Some(confirmed_state == "playing");
        self.state.effect_count = self.state.effect_count.saturating_add(1);
        Transition {
            owner_receipt: Some(owner_identity),
            confirmed: true,
            ..Transition::empty()
        }
    }

    /// Typed convenience wrapper for native tests.
    pub fn owner_receipt_typed(
        &mut self,
        delta: &Delta,
        owner: &MediaBinding,
        encoder: &MediaBinding,
        destination: &MediaBinding,
        confirmed_state: &str,
    ) -> Transition {
        self.owner_receipt_raw(
            delta,
            Some(owner.clone()),
            Some(encoder.clone()),
            Some(destination.clone()),
            &json!(confirmed_state),
        )
    }
}

fn expected_u64_list(expected: &Value, key: &str) -> Option<Vec<u64>> {
    let array = expected.get(key)?.as_array()?;
    let mut out = Vec::with_capacity(array.len());
    for item in array {
        out.push(item.as_u64()?);
    }
    Some(out)
}

fn expected_ids(expected: &Value, key: &str) -> Vec<u64> {
    expected_u64_list(expected, key).unwrap_or_default()
}

fn check_binding_expected(
    actual: &MediaBinding,
    expected: &Value,
    label: &str,
    errors: &mut Vec<String>,
) {
    let expected_value = json!([actual.identity, actual.generation]);
    if &expected_value != expected {
        errors.push(format!(
            "{label}: binding {expected_value} != expected {expected}"
        ));
    }
}

/// Execute one readiness-vector document (`cases` array) against the Rust
/// owner trace. Returns the number of cases or all mismatches.
pub fn run_owner_cases(document: &Value) -> Result<usize, Vec<String>> {
    let Some(cases) = document.get("cases").and_then(Value::as_array) else {
        return Err(vec!["owner vector document has no cases array".to_owned()]);
    };
    let mut errors = Vec::new();
    for case in cases {
        let case_id = case
            .get("id")
            .and_then(Value::as_str)
            .unwrap_or("<unknown-case>");
        let Some(initial) = case.get("initial") else {
            errors.push(format!("{case_id}: missing initial state"));
            continue;
        };
        let owner = initial.get("owner").and_then(parse_media_binding);
        let encoder = initial.get("encoder").and_then(parse_media_binding);
        let destination = initial.get("destination").and_then(parse_media_binding);
        let (Some(owner), Some(encoder), Some(destination)) = (owner, encoder, destination) else {
            errors.push(format!("{case_id}: malformed initial bindings"));
            continue;
        };
        let mut trace =
            match MediaOwnerTrace::new(&owner.identity, &encoder.identity, &destination.identity) {
                Ok(trace) => trace,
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
            let before = trace.state.clone();
            let op = step.get("op").and_then(Value::as_str).unwrap_or("");
            let mut receipt_delta_id: Option<u64> = None;
            let mut receipt_owner_identity: Option<String> = None;
            let result = match op {
                "enqueue" => {
                    let operation = step.get("operation").and_then(Value::as_str).unwrap_or("");
                    let value = step.get("value").cloned().unwrap_or(Value::Null);
                    let (delta, result) = trace.enqueue(operation, value);
                    if let Some(delta) = delta {
                        deltas.insert(delta.delta_id, delta);
                    }
                    result
                }
                "replace_owner" => {
                    let owner_id = step.get("owner").and_then(Value::as_str).unwrap_or("");
                    match trace.replace_owner(owner_id) {
                        Ok(result) => result,
                        Err(error) => {
                            errors.push(format!("{case_id} step {step_no}: {error}"));
                            continue;
                        }
                    }
                }
                "bind_feedback" => {
                    let owner = step.get("owner").and_then(parse_media_binding);
                    let encoder = step.get("encoder").and_then(parse_media_binding);
                    let destination = step.get("destination").and_then(parse_media_binding);
                    trace.bind_feedback_raw(owner, encoder, destination)
                }
                "remove_encoder" => {
                    let fallback = step.get("fallback").and_then(Value::as_str);
                    trace.remove_encoder(fallback)
                }
                "change_destination" => {
                    let destination = step
                        .get("destination")
                        .and_then(Value::as_str)
                        .unwrap_or("");
                    match trace.change_destination(destination) {
                        Ok(result) => result,
                        Err(error) => {
                            errors.push(format!("{case_id} step {step_no}: {error}"));
                            continue;
                        }
                    }
                }
                "withdraw_feedback" => trace.withdraw_feedback(),
                "receipt" => {
                    let Some(delta_id) = step.get("delta").and_then(Value::as_u64) else {
                        errors.push(format!(
                            "{case_id} step {step_no}: receipt missing delta id"
                        ));
                        continue;
                    };
                    let Some(original) = deltas.get(&delta_id).cloned() else {
                        errors.push(format!(
                            "{case_id} step {step_no}: unknown delta {delta_id}"
                        ));
                        continue;
                    };
                    let mut delta = original;
                    if let Some(operation) = step.get("mutated_operation").and_then(Value::as_str) {
                        delta.operation = operation.to_owned();
                    }
                    if let Some(value) = step.get("mutated_value") {
                        delta.value = value.clone();
                    }
                    receipt_delta_id = Some(delta_id);
                    let owner = match step.get("owner") {
                        Some(value) => parse_media_binding(value),
                        None => Some(trace.state.owner.clone()),
                    };
                    let encoder = match step.get("encoder") {
                        Some(value) => parse_media_binding(value),
                        None => match trace.state.encoder.clone() {
                            Some(binding) => Some(binding),
                            None => Some(delta.encoder_binding()),
                        },
                    };
                    let destination = match step.get("destination") {
                        Some(value) => parse_media_binding(value),
                        None => Some(trace.state.destination.clone()),
                    };
                    receipt_owner_identity = owner.as_ref().map(|binding| binding.identity.clone());
                    let confirmed_state = step
                        .get("confirmed_state")
                        .cloned()
                        .unwrap_or_else(|| json!("paused"));
                    trace.owner_receipt_raw(&delta, owner, encoder, destination, &confirmed_state)
                }
                _ => {
                    errors.push(format!("{case_id} step {step_no}: unsupported op {op:?}"));
                    continue;
                }
            };
            let expected = step.get("expected").cloned().unwrap_or(Value::Null);
            let prefix = format!("{case_id} step {step_no} ({op})");
            let expected_accepted = expected_ids(&expected, "accepted");
            if result.accepted != expected_accepted {
                errors.push(format!(
                    "{prefix}: accepted {:?} != expected {:?}",
                    result.accepted, expected_accepted
                ));
            }
            let expected_cancelled = expected_ids(&expected, "cancelled");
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
            if op == "receipt" {
                let expected_confirmed = expected.get("refused").is_none();
                if result.confirmed != expected_confirmed {
                    errors.push(format!(
                        "{prefix}: confirmed {} != expected {}",
                        result.confirmed, expected_confirmed
                    ));
                }
                if result.confirmed {
                    if result.owner_receipt != receipt_owner_identity {
                        errors.push(format!(
                            "{prefix}: owner_receipt {:?} != expected {:?}",
                            result.owner_receipt, receipt_owner_identity
                        ));
                    }
                }
                let _ = receipt_delta_id;
            }
            if op == "bind_feedback" {
                let expected_bound = expected.get("refused").is_none();
                if result.feedback_bound != expected_bound {
                    errors.push(format!(
                        "{prefix}: feedback_bound {} != expected {}",
                        result.feedback_bound, expected_bound
                    ));
                }
            }
            if let Some(expected_confirmed) = expected.get("confirmed") {
                if expected_confirmed.as_str() != Some(trace.state.confirmed_state.as_str()) {
                    errors.push(format!(
                        "{prefix}: confirmed state {:?} != expected {}",
                        trace.state.confirmed_state, expected_confirmed
                    ));
                }
            }
            if let Some(expected_owner) = expected.get("owner") {
                check_binding_expected(&trace.state.owner, expected_owner, &prefix, &mut errors);
            }
            if let Some(expected_playing) = expected.get("playing") {
                let actual = match trace.state.playing {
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
                if expected_feedback.as_bool() != Some(trace.state.feedback_available) {
                    errors.push(format!(
                        "{prefix}: feedback_available {} != expected {}",
                        trace.state.feedback_available, expected_feedback
                    ));
                }
            }
            if let Some(expected_binding) = expected.get("feedback_bound") {
                let actual = trace
                    .state
                    .feedback_binding
                    .as_ref()
                    .map(|(owner, encoder, destination)| {
                        json!([owner.to_json(), encoder.to_json(), destination.to_json()])
                    })
                    .unwrap_or(Value::Null);
                if &actual != expected_binding {
                    errors.push(format!(
                        "{prefix}: feedback_bound {actual} != expected {expected_binding}"
                    ));
                }
            }
            if let Some(expected_encoder) = expected.get("encoder") {
                let actual = trace
                    .state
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
            if let Some(expected_destination) = expected.get("destination") {
                check_binding_expected(
                    &trace.state.destination,
                    expected_destination,
                    &prefix,
                    &mut errors,
                );
            }
            if let Some(expected_pending) = expected.get("pending") {
                let actual = json!(trace
                    .state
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
            if result.refused.is_some() && trace.state != before {
                errors.push(format!("{prefix}: refused transition changed full state"));
            }
            if !result.cancelled.is_empty() {
                let expected_suffix = &result.cancelled;
                let len = expected_suffix.len();
                if trace.state.cancelled.len() < len
                    || &trace.state.cancelled[trace.state.cancelled.len() - len..]
                        != expected_suffix.as_slice()
                {
                    errors.push(format!(
                        "{prefix}: cancellation ledger suffix {:?} != {:?}",
                        trace.state.cancelled, expected_suffix
                    ));
                }
            }
            if !result.accepted.is_empty() {
                if trace.state.pending.len() != before.pending.len() + 1
                    || trace.state.pending[..before.pending.len()] != before.pending[..]
                    || trace.state.pending.last().map(|delta| delta.delta_id)
                        != result.accepted.last().copied()
                {
                    errors.push(format!(
                        "{prefix}: accepted delta did not append to pending"
                    ));
                }
            }
            if result.confirmed {
                if trace.state.effect_count != before.effect_count + 1 {
                    errors.push(format!(
                        "{prefix}: confirmed receipt did not increment effect count once"
                    ));
                }
                if let Some(delta_id) = receipt_delta_id {
                    if trace
                        .state
                        .pending
                        .iter()
                        .any(|delta| delta.delta_id == delta_id)
                    {
                        errors.push(format!(
                            "{prefix}: confirmed receipt did not consume delta {delta_id}"
                        ));
                    }
                }
                if trace.state.encoder.as_ref() != Some(&trace.state.confirmed_encoder)
                    || trace.state.confirmed_destination != trace.state.destination
                {
                    errors.push(format!(
                        "{prefix}: confirmed encoder/destination do not match bound current"
                    ));
                }
            } else if trace.state.effect_count != before.effect_count {
                errors.push(format!(
                    "{prefix}: non-confirmed transition changed effect count"
                ));
            }
            if let Some(expected_effects) = expected.get("effects") {
                if expected_effects.as_u64() != Some(trace.state.effect_count) {
                    errors.push(format!(
                        "{prefix}: effects {} != expected {}",
                        trace.state.effect_count, expected_effects
                    ));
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
