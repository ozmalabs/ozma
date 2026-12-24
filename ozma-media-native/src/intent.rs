// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Thin owner-side wrapper around the shared `ozma-media-intent` reducer.
//!
//! Binding uses a strictly increasing generation with sequence 0. Every later
//! dispatch consumes the next local sequence number. Refused dispatches are
//! surfaced as errors and never confirm playback state.

use ozma_media_intent::{outcome, Op, Player};
use std::fmt;

pub const OP_BIND: u32 = 1;
pub const OP_UNBIND: u32 = 2;
pub const OP_REQUEST_PLAY: u32 = 3;
pub const OP_REQUEST_PAUSE: u32 = 4;
pub const OP_REQUEST_SEEK: u32 = 5;
pub const OP_REQUEST_STOP: u32 = 6;
pub const OP_OBSERVED_PLAYING: u32 = 7;
pub const OP_OBSERVED_PAUSED: u32 = 8;
pub const OP_OBSERVED_SEEKED: u32 = 9;
pub const OP_OBSERVED_ENDED: u32 = 10;
pub const OP_OBSERVED_FAILED: u32 = 11;

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Binding {
    pub offer_id: String,
    pub session_id: String,
    pub encoder_id: String,
    pub destination_id: String,
}

impl Binding {
    pub fn new(
        offer_id: impl Into<String>,
        session_id: impl Into<String>,
        encoder_id: impl Into<String>,
        destination_id: impl Into<String>,
    ) -> Self {
        Self {
            offer_id: offer_id.into(),
            session_id: session_id.into(),
            encoder_id: encoder_id.into(),
            destination_id: destination_id.into(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IntentError {
    Refused { op: u32, generation: u32, sequence: u32 },
    NotBound { op: u32 },
    GenerationOverflow,
    SequenceOverflow,
    InvalidOp(u32),
    GateRefused { operation: String },
}

impl fmt::Display for IntentError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            IntentError::Refused {
                op,
                generation,
                sequence,
            } => write!(
                f,
                "intent op {op} refused at generation {generation} sequence {sequence}"
            ),
            IntentError::NotBound { op } => write!(f, "intent op {op} refused: player is unbound"),
            IntentError::GenerationOverflow => f.write_str("intent binding generation overflow"),
            IntentError::SequenceOverflow => f.write_str("intent dispatch sequence overflow"),
            IntentError::InvalidOp(op) => write!(f, "unknown intent op {op}"),
            IntentError::GateRefused { operation } => {
                write!(f, "playback intent gate refused operation '{operation}'")
            }
        }
    }
}

impl std::error::Error for IntentError {}

#[derive(Debug)]
pub struct IntentClient {
    player: Player,
    generation: u32,
    sequence: u32,
    binding: Option<Binding>,
    bound: bool,
    last_dispatch: Option<u32>,
}

impl Default for IntentClient {
    fn default() -> Self {
        Self::new()
    }
}

impl IntentClient {
    pub fn new() -> Self {
        Self {
            player: Player::default(),
            generation: 0,
            sequence: 0,
            binding: None,
            bound: false,
            last_dispatch: None,
        }
    }

    /// Bind the current owner identity. The first bind succeeds with generation
    /// 1 and sequence 0; every owner/session/encoder/destination change consumes
    /// a strictly larger generation. Repeating the identical binding is a
    /// no-op that keeps the current generation and returns the binding outcome.
    pub fn bind(&mut self, binding: Binding) -> Result<u32, IntentError> {
        if self.bound && self.binding.as_ref() == Some(&binding) {
            return Ok(outcome::BINDING_CHANGE);
        }
        let generation = self
            .generation
            .checked_add(1)
            .ok_or(IntentError::GenerationOverflow)?;
        self.generation = generation;
        self.sequence = 0;
        let result = self.player.dispatch(OP_BIND, generation, 0);
        self.last_dispatch = Some(result);
        if result == outcome::REFUSED {
            self.bound = false;
            self.binding = None;
            return Err(IntentError::Refused {
                op: OP_BIND,
                generation,
                sequence: 0,
            });
        }
        self.bound = true;
        self.binding = Some(binding);
        Ok(result)
    }

    fn dispatch_raw(&mut self, op: u32) -> Result<u32, IntentError> {
        if !self.bound {
            return Err(IntentError::NotBound { op });
        }
        let sequence = self
            .sequence
            .checked_add(1)
            .ok_or(IntentError::SequenceOverflow)?;
        self.sequence = sequence;
        let result = self.player.dispatch(op, self.generation, sequence);
        self.last_dispatch = Some(result);
        if result == outcome::REFUSED {
            return Err(IntentError::Refused {
                op,
                generation: self.generation,
                sequence,
            });
        }
        Ok(result)
    }

    pub fn request(&mut self, op: u32) -> Result<u32, IntentError> {
        if !matches!(
            op,
            OP_REQUEST_PLAY | OP_REQUEST_PAUSE | OP_REQUEST_SEEK | OP_REQUEST_STOP
        ) {
            return Err(IntentError::InvalidOp(op));
        }
        self.dispatch_raw(op)
    }

    pub fn observe(&mut self, op: u32) -> Result<u32, IntentError> {
        if !matches!(
            op,
            OP_OBSERVED_PLAYING
                | OP_OBSERVED_PAUSED
                | OP_OBSERVED_SEEKED
                | OP_OBSERVED_ENDED
                | OP_OBSERVED_FAILED
        ) {
            return Err(IntentError::InvalidOp(op));
        }
        self.dispatch_raw(op)
    }

    /// Notify the reducer that owner feedback was lost (lease loss, teardown,
    /// or transport failure). The local side becomes unbound even if the
    /// reducer refuses the unbind, so no further request can be accepted.
    pub fn loss(&mut self) -> Result<Option<u32>, IntentError> {
        let result = if self.bound {
            let sequence = self
                .sequence
                .checked_add(1)
                .ok_or(IntentError::SequenceOverflow)?;
            self.sequence = sequence;
            let result = self.player.dispatch(OP_UNBIND, self.generation, sequence);
            self.last_dispatch = Some(result);
            Some(result)
        } else {
            None
        };
        self.bound = false;
        self.binding = None;
        match result {
            Some(outcome::REFUSED) => Err(IntentError::Refused {
                op: OP_UNBIND,
                generation: self.generation,
                sequence: self.sequence,
            }),
            Some(value) => Ok(Some(value)),
            None => Ok(None),
        }
    }

    pub fn is_bound(&self) -> bool {
        self.bound
    }

    pub fn binding(&self) -> Option<&Binding> {
        self.binding.as_ref()
    }

    pub fn generation(&self) -> u32 {
        self.generation
    }

    pub fn sequence(&self) -> u32 {
        self.sequence
    }

    /// Sequence number of the last accepted owner observation (confirmed
    /// receipt), or 0 after a fresh bind / before any confirmed feedback.
    pub fn confirmed_sequence(&self) -> u32 {
        self.player.receipt().map(|receipt| receipt.sequence).unwrap_or(0)
    }

    pub fn last_dispatch(&self) -> Option<u32> {
        self.last_dispatch
    }

    /// Shared reducer state numeric value (`0` unknown, `1` ready, `2` playing,
    /// `3` paused, `4` ended, `5` failed).
    pub fn state(&self) -> u32 {
        u32::from(self.player.state())
    }

    pub fn state_known(&self) -> Option<&'static str> {
        match self.state() {
            0 => Some("unknown"),
            1 => Some("ready"),
            2 => Some("playing"),
            3 => Some("paused"),
            4 => Some("ended"),
            5 => Some("failed"),
            _ => None,
        }
    }
}

// Keep the raw op constants consistent with the shared crate.
const _: () = {
    assert!(OP_BIND == Op::Bind as u32);
    assert!(OP_UNBIND == Op::Unbind as u32);
    assert!(OP_REQUEST_PLAY == Op::RequestPlay as u32);
    assert!(OP_REQUEST_PAUSE == Op::RequestPause as u32);
    assert!(OP_REQUEST_SEEK == Op::RequestSeek as u32);
    assert!(OP_REQUEST_STOP == Op::RequestStop as u32);
    assert!(OP_OBSERVED_PLAYING == Op::ObservedPlaying as u32);
    assert!(OP_OBSERVED_PAUSED == Op::ObservedPaused as u32);
    assert!(OP_OBSERVED_SEEKED == Op::ObservedSeeked as u32);
    assert!(OP_OBSERVED_ENDED == Op::ObservedEnded as u32);
    assert!(OP_OBSERVED_FAILED == Op::ObservedFailed as u32);
};

#[cfg(test)]
mod tests {
    use super::*;

    fn binding(n: u32) -> Binding {
        Binding::new("offer", format!("session-{n}"), "direct", "local")
    }

    #[test]
    fn bind_and_full_transport_sequence_uses_real_reducer() {
        let mut client = IntentClient::default();
        assert_eq!(client.state(), 0);
        assert_eq!(client.bind(binding(1)).unwrap(), outcome::BINDING_CHANGE);
        assert_eq!(client.generation(), 1);
        assert_eq!(client.sequence(), 0);
        assert_eq!(client.state(), 1);

        assert_eq!(client.request(OP_REQUEST_PLAY).unwrap(), outcome::PENDING_ACTION);
        assert_eq!(client.observe(OP_OBSERVED_PLAYING).unwrap(), outcome::OBSERVATION);
        assert_eq!(client.state(), 2);
        assert_eq!(client.request(OP_REQUEST_PAUSE).unwrap(), outcome::PENDING_ACTION);
        assert_eq!(client.observe(OP_OBSERVED_PAUSED).unwrap(), outcome::OBSERVATION);
        assert_eq!(client.state(), 3);
        assert_eq!(client.request(OP_REQUEST_SEEK).unwrap(), outcome::PENDING_ACTION);
        assert_eq!(client.observe(OP_OBSERVED_SEEKED).unwrap(), outcome::OBSERVATION);
        assert_eq!(client.state(), 3);
        assert_eq!(client.request(OP_REQUEST_PLAY).unwrap(), outcome::PENDING_ACTION);
        assert_eq!(client.observe(OP_OBSERVED_PLAYING).unwrap(), outcome::OBSERVATION);
        assert_eq!(client.request(OP_REQUEST_STOP).unwrap(), outcome::PENDING_ACTION);
        assert_eq!(client.observe(OP_OBSERVED_ENDED).unwrap(), outcome::OBSERVATION);
        assert_eq!(client.state(), 4);
        assert_eq!(client.loss().unwrap(), Some(outcome::BINDING_CHANGE));
        assert_eq!(client.state(), 0);
        assert_eq!(client.sequence(), 11);
    }

    #[test]
    fn rebinding_uses_strictly_increasing_generation_and_resets_sequence() {
        let mut client = IntentClient::default();
        client.bind(binding(1)).unwrap();
        client.request(OP_REQUEST_PLAY).unwrap();
        assert_eq!(client.sequence(), 1);
        // Same binding is a no-op.
        client.bind(binding(1)).unwrap();
        assert_eq!(client.generation(), 1);
        assert_eq!(client.sequence(), 1);
        // Different session => new generation, sequence reset to 0.
        client.bind(binding(2)).unwrap();
        assert_eq!(client.generation(), 2);
        assert_eq!(client.sequence(), 0);
        assert_eq!(client.state(), 1);
        assert_eq!(client.request(OP_REQUEST_PLAY).unwrap(), outcome::PENDING_ACTION);
        assert_eq!(client.sequence(), 1);
        client.loss().unwrap();
        assert!(matches!(
            client.request(OP_REQUEST_PLAY),
            Err(IntentError::NotBound { .. })
        ));
        client.bind(binding(3)).unwrap();
        assert_eq!(client.generation(), 3);
    }

    #[test]
    fn invalid_ops_are_rejected_without_consuming_sequence() {
        let mut client = IntentClient::default();
        client.bind(binding(1)).unwrap();
        assert!(matches!(
            client.request(OP_OBSERVED_PLAYING),
            Err(IntentError::InvalidOp(_))
        ));
        assert!(matches!(
            client.observe(OP_REQUEST_PLAY),
            Err(IntentError::InvalidOp(_))
        ));
        assert_eq!(client.sequence(), 0);
    }
}
