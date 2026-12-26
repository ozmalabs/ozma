// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Adapt a Display channel to renderer snapshots and generation-bound input.
use crate::{Action, Event, Snapshot};
use ozma_display_protocol::{proto, DisplayEvent, DisplayMessage, DisplaySession};
use ring::rand::{SecureRandom, SystemRandom};
use std::sync::atomic::{AtomicU64, Ordering};

#[cfg(test)]
mod tests;

// Input can outlive the connection that produced its snapshot.
static NEXT_GENERATION: AtomicU64 = AtomicU64::new(1);

#[derive(Default)]
pub(super) struct Display {
    session: DisplaySession,
    generation: u64,
    before_patch: Option<u64>,
}

impl Display {
    // Err means discard this connection and obtain a fresh definition.
    pub(super) fn receive(&mut self, frame: &[u8]) -> Result<Option<Event>, ()> {
        let message = DisplayMessage::decode(frame).map_err(|_| ())?;
        let last = self.session.last_data_sequence();
        if let DisplayMessage::DataUpdate(update) = &message {
            // Sequence is optional. Once numbering starts, require continuity.
            // A patch may restart at one or continue the Python sender's counter.
            let previous = last.or(self.before_patch);
            let valid = match update.sequence {
                None => previous.is_none(),
                Some(1) if last.is_none() => true,
                Some(n) => previous.and_then(|p| p.checked_add(1)) == Some(n),
            };
            if !valid {
                return Err(());
            }
        }

        let event = self.session.apply(message).map_err(|_| ())?;
        match event {
            DisplayEvent::DefinitionApplied { .. } | DisplayEvent::DefinitionPatched { .. } => {
                if matches!(event, DisplayEvent::DefinitionPatched { .. }) {
                    self.before_patch = last.or(self.before_patch);
                } else {
                    self.before_patch = None;
                }
                self.generation = NEXT_GENERATION
                    .try_update(Ordering::Relaxed, Ordering::Relaxed, |n| n.checked_add(1))
                    .map_err(|_| ())?;
            }
            DisplayEvent::DefinitionCacheHit { .. } => return Ok(None),
            DisplayEvent::DataUpdated { .. } => self.before_patch = None,
            // A cache miss, rejected definition or unsupported channel message
            // requires resynchronization before accepting further deltas.
            _ => return Err(()),
        }

        let document = self.session.definition().ok_or(())?;
        let values = self.session.field_values();
        let snapshot = Snapshot {
            definition: document.raw_document().clone(),
            values: document
                .fields()
                .iter()
                .filter_map(|field| {
                    let value = values.get(&field.id)?;
                    Some((field.key.clone(), value.clone()))
                })
                .collect(),
            generation: self.generation,
        };
        Ok(Some(Event::Display(snapshot)))
    }

    pub(super) fn invoke(&self, action: Action) -> Option<Vec<u8>> {
        let Action::Invoke {
            id,
            generation,
            params,
        } = action
        else {
            return None;
        };
        let document = self.session.definition()?;
        if generation != self.generation || document.action(id).is_none() {
            return None;
        }
        let mut random = [0; 8];
        SystemRandom::new().fill(&mut random).ok()?;
        let invoke = proto::ActionInvoke {
            action_id: id,
            idempotency_key: u64::from_le_bytes(random).max(1),
            params_json: Some(serde_json::to_vec(&params).ok()?),
            ..Default::default()
        };
        DisplayMessage::InteractionEvent(proto::InteractionEvent {
            node_id: id.into(),
            target_id: Some(document.id().to_owned()),
            event: Some(proto::interaction_event::Event::Action(invoke)),
            ..Default::default()
        })
        .encode()
        .ok()
    }
}
