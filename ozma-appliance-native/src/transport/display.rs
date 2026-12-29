// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Adapt a Display channel to renderer snapshots and generation-bound input.
use crate::{Action, Event, Snapshot};
use ozma_display_protocol::{proto, DisplayEvent, DisplayMessage, DisplaySession};
use std::sync::atomic::{AtomicU64, Ordering};

#[cfg(test)]
mod tests;

// Input can outlive the connection that produced its snapshot.
static NEXT_GENERATION: AtomicU64 = AtomicU64::new(1);

#[derive(Default)]
pub(super) struct Display {
    session: DisplaySession,
    scene: crate::scene::Scene,
    generation: u64,
    before_patch: Option<u64>,
}

impl Display {
    pub(super) fn fingerprint(&self) -> Option<[u8; 32]> {
        self.session.applied_hash()?.try_into().ok()
    }

    /// Bulk-channel payload: big-endian resource ID followed by PNG bytes.
    pub(super) fn receive_resource(&mut self, payload: &[u8]) -> Result<Option<Event>, ()> {
        Ok(self.scene.resource(payload)?.map(Event::Scene))
    }

    /// The decoder supplies a 1280x720 ARGB background, before overlays.
    #[allow(dead_code)]
    pub(super) fn receive_video(&mut self, argb: &[u32]) -> Result<Event, ()> {
        self.scene.video(argb).map(Event::Scene)
    }

    // Err means discard this connection and obtain a fresh definition.
    pub(super) fn receive(&mut self, frame: &[u8]) -> Result<Option<Event>, ()> {
        // Screen WebSocket resource IDs reserve a zero first byte so they
        // can never be mistaken for a tagged Display message.
        if frame.first() == Some(&0) {
            return self.receive_resource(frame);
        }
        let message = match DisplayMessage::decode(frame) {
            Ok(DisplayMessage::SceneSnapshot(graph)) => {
                return Ok(self.scene.snapshot(graph)?.map(Event::Scene));
            }
            Ok(DisplayMessage::SceneCommit(delta)) => {
                return Ok(self.scene.commit(delta)?.map(Event::Scene));
            }
            Ok(message) => message,
            Err(_) => return Err(()),
        };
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
        let (action, key) = match action {
            Action::Tracked(inner, key) => (*inner, key),
            other => (other, crate::new_key()?),
        };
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
        let invoke = proto::ActionInvoke {
            action_id: id,
            idempotency_key: key,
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
