// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Portable playback intent core shared by native and browser players.
//!
//! The reducer owns no media and performs no I/O. It validates local binding
//! generations and ordered sequence numbers, records pending effect requests
//! and owner observations, and refuses stale or unbound input. Only an
//! observation from the currently bound owner confirms playback state.
//!
//! Raw wasm exports (no wasm-bindgen required) drive one process-local
//! [`Player`]: `dispatch(op, generation, sequence) -> u32`, `state() -> u32`
//! and `reset()`.
//!
//! [`admission`] adds a separate live-input playback admission gate backed by
//! the pinned SDK I2 verifier shared with the qualification crate. Its public
//! native function is [`admit_playback`]; the raw wasm exports
//! `admission_buffer()` and `admit_playback_json(len)` are compiled only for
//! `wasm32` targets.

pub mod admission;
#[cfg(target_arch = "wasm32")]
pub use admission::{admission_buffer, admit_playback_json};
pub use admission::{admit_playback, ADMISSION_BUFFER_LEN};

use std::sync::Mutex;

/// Return value from [`Player::dispatch`] and the wasm `dispatch` export.
pub mod outcome {
    /// Refused, unbound, wrong generation, stale sequence or unknown op.
    pub const REFUSED: u32 = 0;
    /// Accepted effect request; recorded as the pending action.
    pub const PENDING_ACTION: u32 = 1;
    /// Accepted owner observation; confirms state and receipt.
    pub const OBSERVATION: u32 = 2;
    /// Accepted binding change (`bind` or `unbind`).
    pub const BINDING_CHANGE: u32 = 3;
}

/// Confirmed playback state. Requests never change this value.
#[repr(u32)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    /// Unbound, feedback lost, or no authorized observation.
    Unknown = 0,
    /// Bound with no confirming transport state (new binding or post-seek).
    Ready = 1,
    /// Confirmed playing by an observation from the bound owner.
    Playing = 2,
    /// Confirmed paused by an observation from the bound owner.
    Paused = 3,
    /// Confirmed ended by an observation from the bound owner.
    Ended = 4,
    /// Confirmed failed by an observation from the bound owner.
    Failed = 5,
}

impl State {
    pub const fn as_u32(self) -> u32 {
        self as u32
    }
}

impl From<State> for u32 {
    fn from(state: State) -> Self {
        state.as_u32()
    }
}

/// Playback operations accepted by [`Player::dispatch`].
#[repr(u32)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Op {
    Bind = 1,
    Unbind = 2,
    RequestPlay = 3,
    RequestPause = 4,
    RequestSeek = 5,
    RequestStop = 6,
    ObservedPlaying = 7,
    ObservedPaused = 8,
    ObservedSeeked = 9,
    ObservedEnded = 10,
    ObservedFailed = 11,
}

impl Op {
    pub fn from_u32(value: u32) -> Option<Self> {
        Some(match value {
            1 => Self::Bind,
            2 => Self::Unbind,
            3 => Self::RequestPlay,
            4 => Self::RequestPause,
            5 => Self::RequestSeek,
            6 => Self::RequestStop,
            7 => Self::ObservedPlaying,
            8 => Self::ObservedPaused,
            9 => Self::ObservedSeeked,
            10 => Self::ObservedEnded,
            11 => Self::ObservedFailed,
            _ => return None,
        })
    }

    pub const fn is_request(self) -> bool {
        matches!(
            self,
            Self::RequestPlay | Self::RequestPause | Self::RequestSeek | Self::RequestStop
        )
    }

    pub const fn is_observation(self) -> bool {
        matches!(
            self,
            Self::ObservedPlaying
                | Self::ObservedPaused
                | Self::ObservedSeeked
                | Self::ObservedEnded
                | Self::ObservedFailed
        )
    }
}

/// An accepted effect request awaiting owner evidence.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PendingEffect {
    pub op: Op,
    pub generation: u32,
    pub sequence: u32,
}

impl PendingEffect {
    /// Whether `observation` directly acknowledges this pending effect.
    ///
    /// A stop may be acknowledged by a confirmed paused or ended state. An
    /// unrelated observation (for example `seeked` while play is pending)
    /// never acknowledges the request.
    pub const fn matches_observation(self, observation: Op) -> bool {
        matches!(
            (self.op, observation),
            (Op::RequestPlay, Op::ObservedPlaying)
                | (Op::RequestPause, Op::ObservedPaused)
                | (Op::RequestSeek, Op::ObservedSeeked)
                | (Op::RequestStop, Op::ObservedPaused | Op::ObservedEnded)
        )
    }
}

/// The most recent accepted owner observation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Receipt {
    pub op: Op,
    pub generation: u32,
    pub sequence: u32,
    pub state: State,
}

/// A request task compiled from the shared Application IR and InterfaceIntent.
///
/// The build script validates both declarations and generates the binding
/// table included below. Only declared transport tasks are dispatchable by
/// stable task id; every other task remains a host implementation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TaskBinding {
    pub task_id: &'static str,
    pub contract: &'static str,
    pub revision: &'static str,
    pub operation: &'static str,
    pub request_op: u32,
    pub permissions: &'static [&'static str],
    pub confirmation: bool,
    pub updates: &'static str,
    pub intent_task_id: &'static str,
    pub phase: &'static str,
    pub mode: &'static str,
    pub role: &'static str,
    pub control_id: &'static str,
    pub activation: &'static str,
    pub cadence: &'static str,
    pub feedback_source: &'static str,
    pub feedback_kind: &'static str,
    pub feedback_deadline_ms: u32,
    pub feedback_clock: &'static str,
}

include!(concat!(env!("OUT_DIR"), "/task_bindings.rs"));

/// Look up a compiled task binding by its stable application task id.
pub fn task_binding(task_id: &str) -> Option<&'static TaskBinding> {
    TASK_BINDINGS
        .iter()
        .find(|binding| binding.task_id == task_id)
}

/// Request op code declared for a stable task id, if that task is bound to the
/// local reducer. Unmapped host tasks return `None`.
pub fn request_op_for_task(task_id: &str) -> Option<u32> {
    task_binding(task_id).map(|binding| binding.request_op)
}

/// All compiled task bindings in deterministic spec order.
pub fn task_bindings() -> &'static [TaskBinding] {
    TASK_BINDINGS
}

/// Request op codes made available by the compiled task mapping.
pub fn declared_request_ops() -> &'static [u32] {
    DECLARED_REQUEST_OPS
}

/// One local playback writer's intent reducer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Player {
    binding: Option<u32>,
    highest_binding: u32,
    sequence: u32,
    state: State,
    pending: Option<PendingEffect>,
    receipt: Option<Receipt>,
    effects: u32,
    cancellations: u32,
    observations: u32,
}

impl Default for Player {
    fn default() -> Self {
        Self::new()
    }
}

impl Player {
    pub const fn new() -> Self {
        Self {
            binding: None,
            highest_binding: 0,
            sequence: 0,
            state: State::Unknown,
            pending: None,
            receipt: None,
            effects: 0,
            cancellations: 0,
            observations: 0,
        }
    }

    /// Dispatch one operation and return an [`outcome`] code.
    ///
    /// * `bind`: requires `generation > 0` and strictly greater than every
    ///   previously bound generation. Cancels pending work, clears receipts,
    ///   resets sequence to 0 and confirms `Ready`. `sequence` is ignored.
    /// * `unbind`: requires the current binding generation. Cancels pending
    ///   work, clears receipts and becomes `Unknown` until a newer bind.
    ///   It remains allowed after a terminal observation.
    /// * requests/observations: require the current binding generation, a
    ///   non-terminal state, and a sequence strictly greater than the last
    ///   accepted one. `ended` and `failed` are terminal for that generation;
    ///   only `unbind` or a newer `bind` leaves them.
    pub fn dispatch(&mut self, op: u32, generation: u32, sequence: u32) -> u32 {
        let Some(op) = Op::from_u32(op) else {
            return outcome::REFUSED;
        };
        match op {
            Op::Bind => self.bind(generation),
            Op::Unbind => self.unbind(generation),
            _ if op.is_request() => self.request(op, generation, sequence),
            _ => self.observe(op, generation, sequence),
        }
    }

    /// Dispatch a reducer request by stable application task id (for example
    /// [`TASK_PLAY`]). The op code and availability come from the compiled
    /// Application IR / InterfaceIntent declaration binding. Unknown or
    /// host-only task ids (including library, browse, search, details, track
    /// selection and resume) are refused with `0` and change no state.
    pub fn dispatch_task(&mut self, task_id: &str, generation: u32, sequence: u32) -> u32 {
        match task_binding(task_id) {
            Some(binding) => self.dispatch(binding.request_op, generation, sequence),
            None => outcome::REFUSED,
        }
    }

    fn bind(&mut self, generation: u32) -> u32 {
        if generation == 0 || generation <= self.highest_binding {
            return outcome::REFUSED;
        }
        if self.pending.take().is_some() {
            self.cancellations += 1;
        }
        self.highest_binding = generation;
        self.binding = Some(generation);
        self.sequence = 0;
        self.state = State::Ready;
        self.receipt = None;
        outcome::BINDING_CHANGE
    }

    fn unbind(&mut self, generation: u32) -> u32 {
        if self.binding != Some(generation) {
            return outcome::REFUSED;
        }
        if self.pending.take().is_some() {
            self.cancellations += 1;
        }
        self.binding = None;
        self.state = State::Unknown;
        self.receipt = None;
        outcome::BINDING_CHANGE
    }

    fn request(&mut self, op: Op, generation: u32, sequence: u32) -> u32 {
        if self.is_terminal() || self.binding != Some(generation) || sequence <= self.sequence {
            return outcome::REFUSED;
        }
        // A later request supersedes the still-unconfirmed earlier one.
        if self.pending.take().is_some() {
            self.cancellations += 1;
        }
        self.sequence = sequence;
        self.pending = Some(PendingEffect {
            op,
            generation,
            sequence,
        });
        self.effects += 1;
        outcome::PENDING_ACTION
    }

    fn observe(&mut self, op: Op, generation: u32, sequence: u32) -> u32 {
        if self.is_terminal() || self.binding != Some(generation) || sequence <= self.sequence {
            return outcome::REFUSED;
        }
        self.sequence = sequence;
        let state = match op {
            Op::ObservedPlaying => State::Playing,
            Op::ObservedPaused => State::Paused,
            Op::ObservedEnded => State::Ended,
            Op::ObservedFailed => State::Failed,
            Op::ObservedSeeked => match self.state {
                // A seek preserves transport when it is already confirmed;
                // otherwise the owner has confirmed only position readiness.
                State::Playing | State::Paused => self.state,
                _ => State::Ready,
            },
            _ => return outcome::REFUSED,
        };
        let terminal_event = matches!(op, Op::ObservedEnded | Op::ObservedFailed);
        if let Some(pending) = self.pending {
            if pending.matches_observation(op) {
                // Matching owner feedback fulfils the pending effect.
                self.pending = None;
            } else if terminal_event {
                // The service released before acknowledging the request:
                // discard it as cancelled rather than confirmed.
                self.pending = None;
                self.cancellations += 1;
            }
            // Unrelated non-terminal observations leave the pending request
            // outstanding; they neither confirm nor cancel it.
        }
        self.state = state;
        self.observations += 1;
        self.receipt = Some(Receipt {
            op,
            generation,
            sequence,
            state,
        });
        outcome::OBSERVATION
    }

    /// Clears every local field, including the highest accepted generation.
    pub fn reset(&mut self) {
        *self = Self::new();
    }

    pub const fn state(&self) -> State {
        self.state
    }

    /// Active binding generation, if feedback is currently available.
    pub const fn binding(&self) -> Option<u32> {
        self.binding
    }

    /// Highest generation ever accepted by `bind`; survives unbind.
    pub const fn highest_binding(&self) -> u32 {
        self.highest_binding
    }

    /// Last accepted request or observation sequence for the current binding.
    pub const fn sequence(&self) -> u32 {
        self.sequence
    }

    /// Pending effect request not yet answered by matching owner feedback or
    /// cancelled by a terminal release/binding loss.
    pub const fn pending(&self) -> Option<PendingEffect> {
        self.pending
    }

    /// Whether `ended` or `failed` has released the current generation.
    /// Requests and observations are refused until unbind or a newer bind.
    pub const fn is_terminal(&self) -> bool {
        matches!(self.state, State::Ended | State::Failed)
    }

    /// Last accepted owner observation.
    pub const fn receipt(&self) -> Option<Receipt> {
        self.receipt
    }

    /// Number of accepted effect requests (not observations).
    pub const fn effect_count(&self) -> u32 {
        self.effects
    }

    /// Number of pending requests cancelled by a newer request, binding loss,
    /// or an unmatched terminal release (not by matching feedback).
    pub const fn cancellation_count(&self) -> u32 {
        self.cancellations
    }

    /// Number of accepted owner observations.
    pub const fn observation_count(&self) -> u32 {
        self.observations
    }
}

// Single process-local player used by the raw wasm ABI and the native ABI.
// Mutex keeps the exports memory-safe when native tests exercise them; the
// wasm32-unknown-unknown build is single-threaded.
static PLAYER: Mutex<Player> = Mutex::new(Player::new());

fn with_player<T>(f: impl FnOnce(&mut Player) -> T) -> T {
    let mut player = PLAYER
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    f(&mut player)
}

/// Raw ABI export: dispatch one operation on the process-local player.
#[no_mangle]
pub extern "C" fn dispatch(op: u32, generation: u32, sequence: u32) -> u32 {
    with_player(|player| player.dispatch(op, generation, sequence))
}

/// Raw ABI export: confirmed state of the process-local player.
#[no_mangle]
pub extern "C" fn state() -> u32 {
    with_player(|player| player.state().as_u32())
}

/// Raw ABI export: reset the process-local player to its default.
#[no_mangle]
pub extern "C" fn reset() {
    with_player(|player| player.reset());
}
