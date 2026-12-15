// SPDX-License-Identifier: AGPL-3.0-only
//! Lifecycle phase order (A4.1 phase table) and generation fencing.

use std::collections::HashMap;

use crate::fault::{Fault, FaultError};
use crate::wire::{Operation, Phase};

/// State of one generation on one connection, as the capability end sees it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LifecycleState {
    Bound,
    Registered,
    Serving,
    Draining,
    Unregistered,
}

impl LifecycleState {
    pub fn as_str(self) -> &'static str {
        match self {
            LifecycleState::Bound => "bound",
            LifecycleState::Registered => "registered",
            LifecycleState::Serving => "serving",
            LifecycleState::Draining => "draining",
            LifecycleState::Unregistered => "unregistered",
        }
    }
}

/// `(states a phase may arrive in, state after it)`; `None` keeps the state.
pub fn phase_rule(phase: Phase) -> (&'static [LifecycleState], Option<LifecycleState>) {
    use LifecycleState::*;
    match phase {
        Phase::Register => (&[Bound], Some(Registered)),
        Phase::Health => (&[Registered, Serving, Draining], None),
        Phase::Serve => (&[Registered], Some(Serving)),
        Phase::Drain => (&[Registered, Serving], Some(Draining)),
        Phase::Unregister => (&[Bound, Registered, Serving, Draining], Some(Unregistered)),
        Phase::Ping => (&[Bound, Registered, Serving, Draining], None),
    }
}

/// The capability-side lifecycle of one generation.
#[derive(Debug, Clone)]
pub struct Lifecycle {
    generation: u64,
    state: LifecycleState,
}

impl Lifecycle {
    pub fn new(generation: u64) -> Self {
        Self {
            generation,
            state: LifecycleState::Bound,
        }
    }

    pub fn generation(&self) -> u64 {
        self.generation
    }

    pub fn state(&self) -> LifecycleState {
        self.state
    }

    /// Check a lifecycle frame without applying it.
    pub fn check(&self, phase: Phase, generation: u64) -> Result<(), FaultError> {
        if generation != self.generation {
            return Err(FaultError::new(
                Fault::Conflict,
                format!(
                    "lifecycle for generation {generation}, bound to {}",
                    self.generation
                ),
            ));
        }
        let (allowed, _) = phase_rule(phase);
        if !allowed.contains(&self.state) {
            return Err(FaultError::new(
                Fault::Conflict,
                format!("{phase:?} while {}", self.state.as_str()),
            ));
        }
        Ok(())
    }

    /// Apply a lifecycle frame: `conflict` for another generation or a phase
    /// not accepted in the current state.
    pub fn apply(&mut self, phase: Phase, generation: u64) -> Result<(), FaultError> {
        self.check(phase, generation)?;
        if let (_, Some(after)) = phase_rule(phase) {
            self.state = after;
        }
        Ok(())
    }

    /// ABI 1.1: the generation was re-adopted on a new connection after a
    /// controller restart. It continues in `registered` whatever state it
    /// was in (`registered`, `serving`, `draining`); its instance receipts
    /// stay. `conflict` from any other state.
    pub fn readmit(&mut self) -> Result<(), FaultError> {
        if !matches!(self.state, LifecycleState::Registered | LifecycleState::Serving | LifecycleState::Draining) {
            return Err(FaultError::new(Fault::Conflict, format!("readmit while {}", self.state.as_str())));
        }
        self.state = LifecycleState::Registered;
        Ok(())
    }

    /// A lifecycle at `state` (a reconnecting worker's last state).
    pub fn at(generation: u64, state: LifecycleState) -> Self {
        Self { generation, state }
    }

    /// New `http`, `rpc` and `event` requests run only while serving.
    pub fn admit(&self, operation: Operation) -> Result<(), FaultError> {
        if matches!(operation, Operation::Http | Operation::Rpc | Operation::Event)
            && self.state != LifecycleState::Serving
        {
            return Err(FaultError::new(
                Fault::Unavailable,
                format!("{} while {}", operation.as_str(), self.state.as_str()),
            ));
        }
        Ok(())
    }
}

/// Outcome of a reply under fencing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FenceVerdict {
    Accept,
    Discard,
}

/// Generation fencing for one capability across a hot update. Times are
/// milliseconds on the caller's clock.
#[derive(Debug, Clone)]
pub struct Fence {
    current: u64,
    draining: Option<u64>,
    deadline: Option<u64>,
    inflight: HashMap<String, u64>,
}

impl Fence {
    pub fn new(generation: u64) -> Self {
        Self {
            current: generation,
            draining: None,
            deadline: None,
            inflight: HashMap::new(),
        }
    }

    pub fn current(&self) -> u64 {
        self.current
    }

    pub fn draining(&self) -> Option<u64> {
        self.draining
    }

    /// Bind a request to the current generation.
    pub fn dispatch(&mut self, request_id: &str) -> u64 {
        self.inflight.insert(request_id.to_string(), self.current);
        self.current
    }

    /// Swap to a newer generation; the old one drains until
    /// `now + drain_timeout_ms`. Generations only increase.
    pub fn swap(&mut self, generation: u64, now_ms: u64, drain_timeout_ms: u64) -> Result<(), FaultError> {
        if generation <= self.current {
            return Err(FaultError::new(Fault::Conflict, "generations only increase"));
        }
        self.draining = Some(self.current);
        self.deadline = Some(now_ms + drain_timeout_ms);
        self.current = generation;
        Ok(())
    }

    /// Requests still held by a draining generation past its deadline.
    pub fn expire(&mut self, now_ms: u64) -> Vec<String> {
        match self.deadline {
            Some(d) if now_ms >= d => self.drained(),
            _ => Vec::new(),
        }
    }

    /// The draining generation answered `drain`: what it still holds was
    /// fenced and resolves as `uncertain` now.
    pub fn drained(&mut self) -> Vec<String> {
        let Some(draining) = self.draining.take() else {
            return Vec::new();
        };
        self.deadline = None;
        let mut lost: Vec<String> = self
            .inflight
            .iter()
            .filter(|(_, g)| **g == draining)
            .map(|(r, _)| r.clone())
            .collect();
        lost.sort();
        for r in &lost {
            self.inflight.remove(r);
        }
        lost
    }

    /// A reply is accepted only from the generation the request went to.
    pub fn reply(&mut self, generation: u64, request_id: &str, now_ms: u64) -> FenceVerdict {
        self.expire(now_ms);
        if self.inflight.get(request_id) != Some(&generation) {
            return FenceVerdict::Discard;
        }
        self.inflight.remove(request_id);
        FenceVerdict::Accept
    }

    /// Forget a request that resolved without a reply (deadline, close).
    pub fn forget(&mut self, request_id: &str) {
        self.inflight.remove(request_id);
    }
}

/// What a liveness check finds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Liveness {
    Ok,
    /// A probe passed its deadline without a reply.
    Miss,
    /// [`crate::wire::PING_MISSES`] consecutive misses: the connection is hung.
    Hung,
}

/// The core's liveness probe of one connection (ABI 1.1): `ping`, or
/// `health` on a 1.0 connection, every interval with a deadline; a reply
/// before the deadline clears the miss count. Times are milliseconds.
#[derive(Debug, Clone)]
pub struct LivenessProbe {
    pub phase: crate::wire::Phase,
    pub timeout_ms: u64,
    limit: u32,
    misses: u32,
    pending: Option<u64>,
}

impl LivenessProbe {
    pub fn new(minor: u32, timeout_ms: u64) -> Self {
        Self {
            phase: if minor >= 1 { crate::wire::Phase::Ping } else { crate::wire::Phase::Health },
            timeout_ms,
            limit: crate::wire::PING_MISSES,
            misses: 0,
            pending: None,
        }
    }

    /// A probe goes out now.
    pub fn send(&mut self, now_ms: u64) {
        self.pending = Some(now_ms + self.timeout_ms);
    }

    /// Its reply arrived.
    pub fn reply(&mut self, now_ms: u64) {
        if self.pending.is_some_and(|d| now_ms < d) {
            self.misses = 0;
            self.pending = None;
        }
    }

    pub fn check(&mut self, now_ms: u64) -> Liveness {
        if self.pending.is_some_and(|d| now_ms >= d) {
            self.pending = None;
            self.misses += 1;
            return if self.misses >= self.limit { Liveness::Hung } else { Liveness::Miss };
        }
        if self.misses >= self.limit {
            Liveness::Hung
        } else {
            Liveness::Ok
        }
    }
}
