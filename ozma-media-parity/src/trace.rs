// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Deterministic trace drivers for the playback session registry and the I5
//! media-owner readiness vectors. The same trace JSON is executed by the
//! Python reference script in `scripts/` for live differential comparison.

use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use crate::error::HarnessError;
use crate::owner_trace::{binding_from_array, MediaOwnerState, MediaOwnerTrace, Transition};
use crate::playback::{
    validate_generation, validate_position_ms, validate_sequence, value_as_event,
    value_as_identifier, value_as_lease_token, value_as_u64, OpenedPlaybackSession, PlaybackError,
    PlaybackObservedState, PlaybackOwnerRegistry, PlaybackState,
};

#[derive(Debug, Clone)]
struct TraceHandle {
    session_id: String,
    generation: u64,
    lease_token: String,
    scope: String,
    user: String,
}

fn playback_error_value(error: &PlaybackError) -> Value {
    json!({
        "ok": false,
        "status": error.status_code(),
        "message": error.message,
    })
}

fn step_string(step: &Value, key: &str, default: Option<&str>) -> Result<String, HarnessError> {
    match step.get(key) {
        Some(Value::String(text)) => Ok(text.clone()),
        Some(_) => Err(HarnessError::new(format!("step {key} must be a string"))),
        None => default
            .map(|text| text.to_string())
            .ok_or_else(|| HarnessError::new(format!("step missing {key}"))),
    }
}

fn playback_event_result(
    registry: &mut PlaybackOwnerRegistry,
    step: &Value,
    handles: &HashMap<String, TraceHandle>,
) -> Value {
    let alias = match step_string(step, "handle", None) {
        Ok(alias) => alias,
        Err(error) => return json!({"ok": false, "status": 500, "message": error.0}),
    };
    let Some(handle) = handles.get(&alias) else {
        return json!({"ok": false, "status": 500, "message": format!("unknown trace handle {alias:?}")});
    };
    let raw_scope = step
        .get("scope")
        .cloned()
        .unwrap_or_else(|| Value::String(handle.scope.clone()));
    let raw_user = step
        .get("user")
        .cloned()
        .unwrap_or_else(|| Value::String(handle.user.clone()));
    let raw_sid = step
        .get("session_id")
        .cloned()
        .unwrap_or_else(|| Value::String(handle.session_id.clone()));
    let gen_val = step
        .get("generation")
        .cloned()
        .unwrap_or_else(|| json!(handle.generation));
    let token_val = step
        .get("lease_token")
        .cloned()
        .unwrap_or_else(|| Value::String(handle.lease_token.clone()));
    let result = (|| -> Result<Value, PlaybackError> {
        let scope = value_as_identifier(&raw_scope, "principal_scope")?;
        let user = value_as_identifier(&raw_user, "principal_user_id")?;
        let session_id = value_as_identifier(&raw_sid, "session_id")?;
        let generation_raw = value_as_u64(&gen_val, "generation")?;
        validate_generation(generation_raw)?;
        let token = value_as_lease_token(&token_val)?;
        let sequence_val = step.get("sequence").cloned().unwrap_or(Value::Null);
        let sequence = value_as_u64(&sequence_val, "sequence")?;
        validate_sequence(sequence)?;
        let event_val = step.get("event").cloned().unwrap_or(Value::Null);
        let event = value_as_event(&event_val)?;
        let position_val = step.get("position_ms").cloned().unwrap_or(Value::Null);
        let position = value_as_u64(&position_val, "position_ms")?;
        validate_position_ms(position)?;
        let observed = registry.record_event(
            &scope,
            &user,
            &session_id,
            generation_raw,
            &token,
            sequence,
            event,
            position,
        )?;
        Ok(json!({"ok": true, "response": observed.event_response()}))
    })();
    match result {
        Ok(value) => value,
        Err(error) => playback_error_value(&error),
    }
}

fn playback_read_result(
    registry: &PlaybackOwnerRegistry,
    step: &Value,
    handles: &HashMap<String, TraceHandle>,
) -> Value {
    let alias = match step_string(step, "handle", None) {
        Ok(alias) => alias,
        Err(error) => return json!({"ok": false, "status": 500, "message": error.0}),
    };
    let Some(handle) = handles.get(&alias) else {
        return json!({"ok": false, "status": 500, "message": format!("unknown trace handle {alias:?}")});
    };
    let raw_scope = step
        .get("scope")
        .cloned()
        .unwrap_or_else(|| Value::String(handle.scope.clone()));
    let raw_user = step
        .get("user")
        .cloned()
        .unwrap_or_else(|| Value::String(handle.user.clone()));
    let raw_sid = step
        .get("session_id")
        .cloned()
        .unwrap_or_else(|| Value::String(handle.session_id.clone()));
    let result = (|| -> Result<Value, PlaybackError> {
        let scope = value_as_identifier(&raw_scope, "principal_scope")?;
        let user = value_as_identifier(&raw_user, "principal_user_id")?;
        let session_id = value_as_identifier(&raw_sid, "session_id")?;
        let observed = registry.read_session(&scope, &user, &session_id)?;
        Ok(json!({
            "ok": true,
            "state": observed.state,
            "generation": observed.generation,
            "sequence": observed.sequence,
            "position_ms": observed.position_ms,
            "active": observed.active,
            "expired": observed.expired,
            "offer_id": observed.offer_id,
            "owner_id": observed.owner_id,
            "encoder_id": observed.encoder_id,
            "destination_id": observed.destination_id,
            "session_nonempty": !observed.session_id.is_empty(),
        }))
    })();
    match result {
        Ok(value) => value,
        Err(error) => playback_error_value(&error),
    }
}

fn playback_open_result(
    registry: &mut PlaybackOwnerRegistry,
    step: &Value,
    handles: &mut HashMap<String, TraceHandle>,
) -> Value {
    let scope_raw = step
        .get("scope")
        .cloned()
        .unwrap_or_else(|| Value::String("viewer:user-1".to_string()));
    let user_raw = step
        .get("user")
        .cloned()
        .unwrap_or_else(|| Value::String("user-1".to_string()));
    let result = (|| -> Result<(OpenedPlaybackSession, String, String), PlaybackError> {
        let scope = value_as_identifier(&scope_raw, "principal_scope")?;
        let user = value_as_identifier(&user_raw, "principal_user_id")?;
        let offer_raw = step.get("offer_id").cloned().unwrap_or(Value::Null);
        let owner_raw = step.get("owner_id").cloned().unwrap_or(Value::Null);
        let encoder_raw = step.get("encoder_id").cloned().unwrap_or(Value::Null);
        let destination_raw = step.get("destination_id").cloned().unwrap_or(Value::Null);
        let offer_id = value_as_identifier(&offer_raw, "offer_id")?;
        let owner_id = value_as_identifier(&owner_raw, "owner_id")?;
        let encoder_id = value_as_identifier(&encoder_raw, "encoder_id")?;
        let destination_id = value_as_identifier(&destination_raw, "destination_id")?;
        let opened = registry.open_session(
            &scope,
            &user,
            &offer_id,
            &owner_id,
            &encoder_id,
            &destination_id,
        )?;
        Ok((opened, scope, user))
    })();
    match result {
        Ok((opened, scope, user)) => {
            if let Some(alias) = step.get("as").and_then(Value::as_str) {
                handles.insert(
                    alias.to_string(),
                    TraceHandle {
                        session_id: opened.session_id.clone(),
                        generation: opened.generation,
                        lease_token: opened.lease_token.clone(),
                        scope,
                        user,
                    },
                );
            }
            json!({
                "ok": true,
                "generation": opened.generation,
                "session_nonempty": !opened.session_id.is_empty(),
                "token_nonempty": !opened.lease_token.is_empty(),
                "distinct_session_token": opened.session_id != opened.lease_token,
            })
        }
        Err(error) => playback_error_value(&error),
    }
}

fn playback_invalidate_result(
    registry: &mut PlaybackOwnerRegistry,
    step: &Value,
    handles: &HashMap<String, TraceHandle>,
) -> Value {
    let alias = match step_string(step, "handle", None) {
        Ok(alias) => alias,
        Err(error) => return json!({"ok": false, "status": 500, "message": error.0}),
    };
    let Some(handle) = handles.get(&alias) else {
        return json!({"ok": false, "status": 500, "message": format!("unknown trace handle {alias:?}")});
    };
    let raw_scope = step
        .get("scope")
        .cloned()
        .unwrap_or_else(|| Value::String(handle.scope.clone()));
    let raw_user = step
        .get("user")
        .cloned()
        .unwrap_or_else(|| Value::String(handle.user.clone()));
    let raw_sid = step
        .get("session_id")
        .cloned()
        .unwrap_or_else(|| Value::String(handle.session_id.clone()));
    let result = (|| -> Result<Value, PlaybackError> {
        let scope = value_as_identifier(&raw_scope, "principal_scope")?;
        let user = value_as_identifier(&raw_user, "principal_user_id")?;
        let session_id = value_as_identifier(&raw_sid, "session_id")?;
        let generation = match step.get("generation") {
            None | Some(Value::Null) => None,
            Some(value) => {
                let generation = value_as_u64(value, "generation")?;
                validate_generation(generation)?;
                Some(generation)
            }
        };
        let token = match step.get("lease_token") {
            None | Some(Value::Null) => None,
            Some(value) => Some(value_as_lease_token(value)?),
        };
        let invalidated = registry.invalidate_session(
            &scope,
            &user,
            &session_id,
            generation,
            token.as_deref(),
        )?;
        Ok(json!({"ok": true, "invalidated": invalidated}))
    })();
    match result {
        Ok(value) => value,
        Err(error) => playback_error_value(&error),
    }
}

/// Run a playback lifecycle trace whose schema is shared with the Python
/// reference runner.
pub fn run_playback_trace(trace: &Value) -> Result<Value, HarnessError> {
    let cases = trace
        .get("cases")
        .and_then(Value::as_array)
        .ok_or_else(|| HarnessError::new("trace.cases must be an array"))?;
    let mut output_cases = Vec::new();
    for case in cases {
        let id = case
            .get("id")
            .and_then(Value::as_str)
            .ok_or_else(|| HarnessError::new("trace case needs id"))?;
        let ttl = case
            .get("ttl_seconds")
            .and_then(Value::as_f64)
            .unwrap_or(60.0);
        let max_sessions = case
            .get("max_sessions")
            .and_then(Value::as_u64)
            .unwrap_or(4096) as usize;
        let initial_clock = case
            .get("initial_clock")
            .and_then(Value::as_f64)
            .unwrap_or(1000.0);
        let clock = Arc::new(Mutex::new(initial_clock));
        let clock_for_registry = clock.clone();
        let mut registry = PlaybackOwnerRegistry::with_clock(
            ttl,
            max_sessions,
            Arc::new(move || *clock_for_registry.lock().expect("clock lock")),
        )
        .map_err(|error| HarnessError::new(error.message))?;
        let mut handles: HashMap<String, TraceHandle> = HashMap::new();
        let steps = case
            .get("steps")
            .and_then(Value::as_array)
            .ok_or_else(|| HarnessError::new("trace case needs steps"))?;
        let mut step_results = Vec::new();
        for step in steps {
            let op = step
                .get("op")
                .and_then(Value::as_str)
                .ok_or_else(|| HarnessError::new("trace step needs op"))?;
            let result = match op {
                "open" => playback_open_result(&mut registry, step, &mut handles),
                "event" => playback_event_result(&mut registry, step, &handles),
                "read" => playback_read_result(&registry, step, &handles),
                "invalidate" => playback_invalidate_result(&mut registry, step, &handles),
                "advance" => {
                    let seconds = step
                        .get("seconds")
                        .and_then(Value::as_f64)
                        .ok_or_else(|| HarnessError::new("advance needs seconds"))?;
                    let mut guard = clock.lock().expect("clock lock");
                    *guard += seconds;
                    json!({"ok": true, "clock": *guard})
                }
                other => {
                    return Err(HarnessError::new(format!(
                        "unsupported playback trace op {other}"
                    )))
                }
            };
            step_results.push(result);
        }
        output_cases.push(json!({"id": id, "steps": step_results}));
    }
    Ok(json!({"cases": output_cases}))
}

fn transition_value(transition: &Transition) -> Value {
    json!({
        "accepted": transition.accepted,
        "cancelled": transition.cancelled,
        "refused": transition.refused,
        "owner_receipt": transition.owner_receipt,
        "confirmed": transition.confirmed,
        "feedback_bound": transition.feedback_bound,
    })
}

fn binding_value(binding: &crate::owner_trace::Binding) -> Value {
    json!([binding.identity, binding.generation])
}

fn owner_state_value(state: &MediaOwnerState) -> Value {
    json!({
        "owner": binding_value(&state.owner),
        "encoder": state.encoder.as_ref().map(binding_value),
        "destination": binding_value(&state.destination),
        "playing": state.playing,
        "feedback_available": state.feedback_available,
        "confirmed_state": state.confirmed_state,
        "confirmed_encoder": binding_value(&state.confirmed_encoder),
        "confirmed_destination": binding_value(&state.confirmed_destination),
        "feedback_binding": state.feedback_binding.as_ref().map(|(owner, encoder, destination)| {
            vec![binding_value(owner), binding_value(encoder), binding_value(destination)]
        }),
        "pending": state.pending.iter().map(|delta| delta.delta_id).collect::<Vec<_>>(),
        "cancelled": state.cancelled,
        "effect_count": state.effect_count,
    })
}

fn owner_step_result(
    trace: &mut MediaOwnerTrace,
    step: &Value,
    deltas: &mut HashMap<u64, crate::owner_trace::Delta>,
) -> Result<Value, HarnessError> {
    let op = step
        .get("op")
        .and_then(Value::as_str)
        .ok_or_else(|| HarnessError::new("owner trace step needs op"))?;
    let transition = match op {
        "enqueue" => {
            let operation = step
                .get("operation")
                .and_then(Value::as_str)
                .ok_or_else(|| HarnessError::new("enqueue needs operation"))?;
            let value = step.get("value").cloned().unwrap_or(Value::Null);
            let (delta, transition) = trace.enqueue(operation, value);
            if let Some(delta) = delta {
                deltas.insert(delta.delta_id, delta);
            }
            transition
        }
        "replace_owner" => {
            let owner = step
                .get("owner")
                .and_then(Value::as_str)
                .ok_or_else(|| HarnessError::new("replace_owner needs owner"))?;
            trace.replace_owner(owner).map_err(HarnessError::new)?
        }
        "bind_feedback" => {
            let owner = step
                .get("owner")
                .and_then(binding_from_array)
                .ok_or_else(|| HarnessError::new("bind_feedback needs owner binding"))?;
            let encoder = step
                .get("encoder")
                .and_then(binding_from_array)
                .ok_or_else(|| HarnessError::new("bind_feedback needs encoder binding"))?;
            let destination = step
                .get("destination")
                .and_then(binding_from_array)
                .ok_or_else(|| HarnessError::new("bind_feedback needs destination binding"))?;
            trace.bind_owner_feedback(
                &owner.0,
                owner.1,
                &encoder.0,
                encoder.1,
                &destination.0,
                destination.1,
            )
        }
        "remove_encoder" => {
            let fallback = match step.get("fallback") {
                None | Some(Value::Null) => None,
                Some(Value::String(text)) => Some(text.as_str()),
                Some(_) => {
                    return Err(HarnessError::new(
                        "remove_encoder fallback must be string or null",
                    ))
                }
            };
            trace.remove_encoder(fallback)
        }
        "change_destination" => {
            let destination = step
                .get("destination")
                .and_then(Value::as_str)
                .ok_or_else(|| HarnessError::new("change_destination needs destination"))?;
            trace
                .change_destination(destination)
                .map_err(HarnessError::new)?
        }
        "withdraw_feedback" => trace.withdraw_feedback(),
        "receipt" => {
            let delta_id = step
                .get("delta")
                .and_then(Value::as_u64)
                .ok_or_else(|| HarnessError::new("receipt needs delta id"))?;
            let delta = deltas
                .get(&delta_id)
                .cloned()
                .ok_or_else(|| HarnessError::new(format!("unknown delta id {delta_id}")))?;
            let owner = match step.get("owner") {
                Some(value) => binding_from_array(value)
                    .ok_or_else(|| HarnessError::new("receipt owner binding invalid"))?,
                None => (
                    trace.state.owner.identity.clone(),
                    Some(trace.state.owner.generation),
                ),
            };
            let encoder = match step.get("encoder") {
                Some(value) => binding_from_array(value)
                    .ok_or_else(|| HarnessError::new("receipt encoder binding invalid"))?,
                None => match &trace.state.encoder {
                    Some(encoder) => (encoder.identity.clone(), Some(encoder.generation)),
                    None => (delta.encoder_id.clone(), Some(delta.encoder_generation)),
                },
            };
            let destination = match step.get("destination") {
                Some(value) => binding_from_array(value)
                    .ok_or_else(|| HarnessError::new("receipt destination binding invalid"))?,
                None => (
                    trace.state.destination.identity.clone(),
                    Some(trace.state.destination.generation),
                ),
            };
            let confirmed_state = match step.get("confirmed_state") {
                None => Some("paused"),
                Some(Value::String(text)) => Some(text.as_str()),
                Some(_) => None,
            };
            trace.owner_receipt(
                &delta,
                &owner.0,
                owner.1,
                &encoder.0,
                encoder.1,
                &destination.0,
                destination.1,
                confirmed_state,
            )
        }
        other => {
            return Err(HarnessError::new(format!(
                "unsupported owner trace op {other}"
            )))
        }
    };
    Ok(json!({
        "result": transition_value(&transition),
        "state": owner_state_value(&trace.state),
    }))
}

/// Run the I5 media-owner readiness trace vectors.
pub fn run_owner_trace(fixture: &Value) -> Result<Value, HarnessError> {
    let cases = fixture
        .get("cases")
        .and_then(Value::as_array)
        .ok_or_else(|| HarnessError::new("owner fixture.cases must be an array"))?;
    let mut output_cases = Vec::new();
    for case in cases {
        let id = case
            .get("id")
            .and_then(Value::as_str)
            .ok_or_else(|| HarnessError::new("owner case needs id"))?;
        let initial = case
            .get("initial")
            .ok_or_else(|| HarnessError::new("owner case needs initial"))?;
        let owner = initial
            .get("owner")
            .and_then(Value::as_array)
            .and_then(|pair| pair.first())
            .and_then(Value::as_str)
            .ok_or_else(|| HarnessError::new("initial.owner missing"))?;
        let encoder = initial
            .get("encoder")
            .and_then(Value::as_array)
            .and_then(|pair| pair.first())
            .and_then(Value::as_str)
            .ok_or_else(|| HarnessError::new("initial.encoder missing"))?;
        let destination = initial
            .get("destination")
            .and_then(Value::as_array)
            .and_then(|pair| pair.first())
            .and_then(Value::as_str)
            .ok_or_else(|| HarnessError::new("initial.destination missing"))?;
        let mut trace =
            MediaOwnerTrace::new(owner, encoder, destination).map_err(HarnessError::new)?;
        let mut deltas = HashMap::new();
        let steps = case
            .get("steps")
            .and_then(Value::as_array)
            .ok_or_else(|| HarnessError::new("owner case needs steps"))?;
        let mut step_results = Vec::new();
        for step in steps {
            step_results.push(owner_step_result(&mut trace, step, &mut deltas)?);
        }
        output_cases.push(json!({"id": id, "steps": step_results}));
    }
    Ok(json!({"cases": output_cases}))
}

/// Normalized event-response helper used by tests.
pub fn event_response_value(observed: &PlaybackObservedState) -> Value {
    json!(observed.event_response())
}

/// Normalized state value helper used by tests.
pub fn state_name(state: PlaybackState) -> &'static str {
    match state {
        PlaybackState::Opening => "opening",
        PlaybackState::Playing => "playing",
        PlaybackState::Paused => "paused",
        PlaybackState::Closed => "closed",
        PlaybackState::Lost => "lost",
        PlaybackState::Ended => "ended",
        PlaybackState::Failed => "failed",
    }
}
