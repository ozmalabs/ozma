// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Isolated Rust port of `controller/media_owner_trace.py` for differential
//! playback-owner lifecycle traces. This is a local reducer model only.

use serde_json::Value;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Binding {
    pub identity: String,
    pub generation: u64,
}

impl Binding {
    pub fn next(&self, identity: Option<&str>) -> Self {
        Self {
            identity: identity.unwrap_or(&self.identity).to_string(),
            generation: self.generation + 1,
        }
    }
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

#[derive(Debug, Clone, PartialEq)]
pub struct MediaOwnerState {
    pub owner: Binding,
    pub encoder: Option<Binding>,
    pub destination: Binding,
    pub playing: Option<bool>,
    pub feedback_available: bool,
    pub confirmed_state: String,
    pub confirmed_encoder: Binding,
    pub confirmed_destination: Binding,
    pub feedback_binding: Option<(Binding, Binding, Binding)>,
    pub pending: Vec<Delta>,
    pub cancelled: Vec<u64>,
    pub effect_count: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Transition {
    pub accepted: Vec<u64>,
    pub cancelled: Vec<u64>,
    pub refused: Option<String>,
    pub owner_receipt: Option<String>,
    pub confirmed: bool,
    pub feedback_bound: bool,
}

impl Transition {
    fn refused(reason: &str) -> Self {
        Self {
            refused: Some(reason.to_string()),
            ..Self::default()
        }
    }
}

/// Strict positive integer (not boolean) parsed from a trace value.
pub fn positive_generation(value: &Value) -> Option<u64> {
    match value {
        Value::Number(number) => number.as_u64().filter(|value| *value > 0),
        _ => None,
    }
}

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
            return Err(
                "media owner, encoder, and destination identities are required".to_string(),
            );
        }
        let owner = Binding {
            identity: owner_id.to_string(),
            generation: 1,
        };
        let encoder = Binding {
            identity: encoder_id.to_string(),
            generation: 1,
        };
        let destination = Binding {
            identity: destination_id.to_string(),
            generation: 1,
        };
        Ok(Self {
            state: MediaOwnerState {
                owner: owner.clone(),
                encoder: Some(encoder.clone()),
                destination: destination.clone(),
                playing: Some(true),
                feedback_available: true,
                confirmed_state: "playing".to_string(),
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

    pub fn enqueue(&mut self, operation: &str, value: Value) -> (Option<Delta>, Transition) {
        let state = &self.state;
        if state.encoder.is_none() {
            return (None, Transition::refused("encoder_unavailable"));
        }
        let Some(encoder) = &state.encoder else {
            return (None, Transition::refused("encoder_unavailable"));
        };
        let current_binding = Some((
            state.owner.clone(),
            encoder.clone(),
            state.destination.clone(),
        ));
        if !state.feedback_available || state.feedback_binding != current_binding {
            return (
                None,
                Transition::refused("required_owner_feedback_unavailable"),
            );
        }
        let delta = Delta {
            delta_id: self.next_delta_id,
            owner_id: state.owner.identity.clone(),
            owner_generation: state.owner.generation,
            encoder_id: encoder.identity.clone(),
            encoder_generation: encoder.generation,
            destination_id: state.destination.identity.clone(),
            destination_generation: state.destination.generation,
            operation: operation.to_string(),
            value,
        };
        self.next_delta_id += 1;
        self.state.pending.push(delta.clone());
        (
            Some(delta.clone()),
            Transition {
                accepted: vec![delta.delta_id],
                ..Transition::default()
            },
        )
    }

    pub fn replace_owner(&mut self, owner_id: &str) -> Result<Transition, String> {
        if owner_id.trim().is_empty() {
            return Err("playback owner identity is required".to_string());
        }
        let state = &mut self.state;
        let cancelled: Vec<u64> = state.pending.iter().map(|delta| delta.delta_id).collect();
        state.owner = state.owner.next(Some(owner_id));
        state.feedback_available = false;
        state.feedback_binding = None;
        state.playing = None;
        state.confirmed_state = "unknown".to_string();
        state.pending.clear();
        state.cancelled.extend(cancelled.iter().copied());
        Ok(Transition {
            cancelled,
            ..Transition::default()
        })
    }

    pub fn bind_owner_feedback(
        &mut self,
        owner_id: &str,
        owner_generation: Option<u64>,
        encoder_id: &str,
        encoder_generation: Option<u64>,
        destination_id: &str,
        destination_generation: Option<u64>,
    ) -> Transition {
        let state = &self.state;
        let Some(encoder) = &state.encoder else {
            return Transition::refused("stale_or_unbound_owner_feedback");
        };
        if !state.pending.is_empty() {
            return Transition::refused("stale_or_unbound_owner_feedback");
        }
        let (Some(owner_generation), Some(encoder_generation), Some(destination_generation)) =
            (owner_generation, encoder_generation, destination_generation)
        else {
            return Transition::refused("stale_or_unbound_owner_feedback");
        };
        if (owner_id, owner_generation) != (state.owner.identity.as_str(), state.owner.generation)
            || (encoder_id, encoder_generation) != (encoder.identity.as_str(), encoder.generation)
            || (destination_id, destination_generation)
                != (
                    state.destination.identity.as_str(),
                    state.destination.generation,
                )
        {
            return Transition::refused("stale_or_unbound_owner_feedback");
        }
        let binding = (
            state.owner.clone(),
            encoder.clone(),
            state.destination.clone(),
        );
        if state.feedback_available && state.feedback_binding.as_ref() == Some(&binding) {
            return Transition::refused("feedback_binding_already_current");
        }
        self.state.feedback_available = true;
        self.state.feedback_binding = Some(binding);
        Transition {
            feedback_bound: true,
            ..Transition::default()
        }
    }

    pub fn remove_encoder(&mut self, fallback_id: Option<&str>) -> Transition {
        let state = &self.state;
        let Some(old) = state.encoder.clone() else {
            return Transition::refused("encoder_already_unavailable");
        };
        let cancelled: Vec<u64> = state
            .pending
            .iter()
            .filter(|delta| {
                delta.encoder_id == old.identity && delta.encoder_generation == old.generation
            })
            .map(|delta| delta.delta_id)
            .collect();
        let encoder = fallback_id.map(|id| Binding {
            identity: id.to_string(),
            generation: old.generation + 1,
        });
        let state = &mut self.state;
        state.encoder = encoder;
        state.feedback_available = false;
        state.feedback_binding = None;
        state.playing = None;
        state.confirmed_state = "unknown".to_string();
        let cancelled_set = &cancelled;
        state
            .pending
            .retain(|delta| !cancelled_set.contains(&delta.delta_id));
        state.cancelled.extend(cancelled.iter().copied());
        Transition {
            cancelled,
            ..Transition::default()
        }
    }

    pub fn change_destination(&mut self, destination_id: &str) -> Result<Transition, String> {
        if destination_id.trim().is_empty() {
            return Err("audio destination identity is required".to_string());
        }
        let state = &self.state;
        let cancelled: Vec<u64> = state
            .pending
            .iter()
            .filter(|delta| {
                (delta.destination_id.as_str(), delta.destination_generation)
                    == (
                        state.destination.identity.as_str(),
                        state.destination.generation,
                    )
            })
            .map(|delta| delta.delta_id)
            .collect();
        let state = &mut self.state;
        state.destination = state.destination.next(Some(destination_id));
        state.feedback_available = false;
        state.feedback_binding = None;
        state.playing = None;
        state.confirmed_state = "unknown".to_string();
        let cancelled_set = &cancelled;
        state
            .pending
            .retain(|delta| !cancelled_set.contains(&delta.delta_id));
        state.cancelled.extend(cancelled.iter().copied());
        Ok(Transition {
            cancelled,
            ..Transition::default()
        })
    }

    pub fn withdraw_feedback(&mut self) -> Transition {
        let state = &mut self.state;
        let cancelled: Vec<u64> = state.pending.iter().map(|delta| delta.delta_id).collect();
        state.feedback_available = false;
        state.feedback_binding = None;
        state.pending.clear();
        state.cancelled.extend(cancelled.iter().copied());
        Transition {
            cancelled,
            ..Transition::default()
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn owner_receipt(
        &mut self,
        delta: &Delta,
        owner_id: &str,
        owner_generation: Option<u64>,
        encoder_id: &str,
        encoder_generation: Option<u64>,
        destination_id: &str,
        destination_generation: Option<u64>,
        confirmed_state: Option<&str>,
    ) -> Transition {
        let Some(confirmed_state) = confirmed_state else {
            return Transition::refused("invalid_owner_receipt_state");
        };
        if !matches!(confirmed_state, "playing" | "paused" | "stopped") {
            return Transition::refused("invalid_owner_receipt_state");
        }
        let (Some(owner_generation), Some(encoder_generation), Some(destination_generation)) =
            (owner_generation, encoder_generation, destination_generation)
        else {
            return Transition::refused("stale_or_unbound_owner_receipt");
        };
        let state = &self.state;
        let Some(encoder) = &state.encoder else {
            return Transition::refused("stale_or_unbound_owner_receipt");
        };
        let current_binding = Some((
            state.owner.clone(),
            encoder.clone(),
            state.destination.clone(),
        ));
        let queued_delta = state
            .pending
            .iter()
            .find(|item| item.delta_id == delta.delta_id);
        let binding_matches = state.feedback_available
            && state.feedback_binding == current_binding
            && queued_delta == Some(delta)
            && (delta.owner_id.as_str(), delta.owner_generation)
                == (state.owner.identity.as_str(), state.owner.generation)
            && (delta.encoder_id.as_str(), delta.encoder_generation)
                == (encoder.identity.as_str(), encoder.generation)
            && (delta.destination_id.as_str(), delta.destination_generation)
                == (
                    state.destination.identity.as_str(),
                    state.destination.generation,
                );
        if !binding_matches
            || (owner_id, owner_generation)
                != (state.owner.identity.as_str(), state.owner.generation)
            || (encoder_id, encoder_generation) != (encoder.identity.as_str(), encoder.generation)
            || (destination_id, destination_generation)
                != (
                    state.destination.identity.as_str(),
                    state.destination.generation,
                )
        {
            return Transition::refused("stale_or_unbound_owner_receipt");
        }
        let state = &mut self.state;
        state.pending.retain(|item| item.delta_id != delta.delta_id);
        state.confirmed_state = confirmed_state.to_string();
        state.confirmed_encoder = Binding {
            identity: encoder_id.to_string(),
            generation: encoder_generation,
        };
        state.confirmed_destination = Binding {
            identity: destination_id.to_string(),
            generation: destination_generation,
        };
        state.playing = Some(confirmed_state == "playing");
        state.effect_count += 1;
        Transition {
            owner_receipt: Some(owner_id.to_string()),
            confirmed: true,
            ..Transition::default()
        }
    }
}

/// Convert a trace binding array `[identity, generation]` into a valid
/// binding. Non-positive/invalid generations return `None`.
pub fn binding_from_array(value: &Value) -> Option<(String, Option<u64>)> {
    let pair = value.as_array()?;
    if pair.len() != 2 {
        return None;
    }
    let identity = pair[0].as_str()?.to_string();
    Some((identity, positive_generation(&pair[1])))
}
