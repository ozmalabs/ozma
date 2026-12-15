// SPDX-License-Identifier: AGPL-3.0-only
//! Focus switching (C3): `AppState.set_active_node` / `get_active_node`,
//! `POST /api/v1/nodes/{id}/activate`, and the focus half of
//! `ScenarioManager.activate` (RES-03: `scenarios.activate` becomes core
//! `focus.activate`; scenario definitions stay in automation).
//!
//! A focus switch is a routing change only. USB never moves: the switch
//! updates focus, publishes `focus.changed` and hands the new destination
//! address to the [`InputRouting`] hook. Nothing here, nor in the crate,
//! reaches a USB gadget, configfs or a node's USB state.
//!
//! [`FocusOwner`] is the single writer of focus. Focus is stored with the
//! node registry in one persisted state (D4), so focus and the node list are
//! always consistent, and `nodes.remove` clearing the active node goes
//! through the same transitions ([`state`]).
//!
//! ## Persistence: route first, write after (C3.1)
//!
//! Decision (plan item C3.1, reversible). With the C3 rule (persist, then
//! install and deliver) a persisted switch took p50 7.5 ms, p99 19.7 ms,
//! max 42.5 ms in a release build, nearly all of it fsync, against p50 6 µs
//! and p99 22 µs in memory. So:
//!
//! * **Focus-only changes** (`focus.activate`, [`FocusOwner::set_unbound_scenario`])
//!   are installed, `focus.changed` is published and the input route is
//!   delivered at once; the state file is written afterwards by the
//!   registry's single writer thread. The writer coalesces bursts: the
//!   latest state wins, at most one write is in flight, and the next write
//!   starts right after the current one when focus changed meanwhile. A burst
//!   of 1000 switches costs a handful of writes.
//! * **Registry changes** (registration, upsert, tokens, removal, node
//!   fields) keep the C2 rule: written, then installed; memory never runs
//!   ahead of disk. A change that touches focus and anything else follows
//!   this stricter rule. Removing the active node is one, so its cleared
//!   focus is on disk before `nodes.remove` returns.
//! * **Crash**: the last switches before a crash may be lost. Focus
//!   recovers to the node of the last completed write (the file is replaced
//!   by atomic rename, so it is never torn), and the input hook gets that
//!   route when it attaches. Every registry change acknowledged before the
//!   crash is in the file.
//! * **Shutdown**: [`crate::nodes::NodeRegistry::flush`] (and dropping the
//!   registry) writes the pending focus, so a clean restart keeps the last
//!   switch.
//!
//! How the two writers stay ordered: one state snapshot in one file with a
//! generation counter ([`crate::nodes::store::PersistedState::generation`]),
//! not separate files. Every change takes the next generation under the
//! registry lock, and every write, from either path, goes through one file
//! lock that skips a snapshot not newer than the file. A registry commit is
//! built on the in-memory state, which already holds the newest focus, so it
//! cannot write an older focus; a focus snapshot taken before a registry
//! commit is older than that commit's file, so it is skipped and cannot
//! clobber it. Separate files (focus in its own file) were rejected: focus
//! refers to nodes, so after a crash the two files could disagree (focus on
//! a node whose removal was saved), recovery would need a cross-file
//! consistency rule, and the Python-layout export and D4 tests would read
//! two sources. The cost of one file is that a focus write rewrites the
//! whole registry state, which coalescing keeps to a few writes per burst,
//! and that a registry commit can wait for an in-flight focus write (one
//! fsync) before its own.
//!
//! A failed asynchronous write is logged and retried with backoff (100 ms up
//! to 5 s); memory keeps the new focus, and `flush` returns the error.
//!
//! | ID | Python | Here |
//! |---|---|---|
//! | D5 | a scenario bound to an offline node returns 200 and becomes the active scenario without moving focus; a direct activation leaves `active_scenario_id` stale | `focus.activate` with an unregistered node fails with [`FocusError::NotFound`] and changes nothing (automation answers its route with a typed 409); every activation sets or clears the scenario together with the node |
//! | D9 | removing the active node publishes no focus event | `focus.changed` is published, and a scenario bound to the removed node is cleared with it |
//!
//! ## Contract interactions
//!
//! The core never calls automation or input.
//!
//! * automation -> core (`scenarios.activate`, RES-03): automation looks up
//!   the scenario and its bound node, then calls `focus.activate {node_id,
//!   scenario_id}`. On `not_found` it answers its route with 409
//!   `scenario_node_offline` and publishes nothing (D5). On success it runs
//!   its own side effects (RES-04: audio, RGB, motion and Bluetooth
//!   subscribe to `scenario.activated`) and publishes `scenario.transitioning`
//!   and `scenario.activated`. A scenario without a bound node has no node to
//!   pass; automation records it with [`FocusOwner::set_unbound_scenario`],
//!   which the core contract does not have yet (proposed `focus.set_scenario
//!   {scenario_id}`, additive). `scenarios.active_id` readers use
//!   `focus.active.scenario_id`. The core stores the scenario ID only, never
//!   the definition, and does not check that the ID exists in automation.
//! * core -> input: the input capability (or the in-process HID path)
//!   implements [`InputRouting`] and gets the active node's address after
//!   each route change. Out of process, it subscribes to `focus.changed` and
//!   reads `focus.active` (node view with `host`, `port`, `vnc_*`) instead.

pub mod http;
pub mod latency;
pub mod routing;
pub mod state;

use std::sync::Arc;
use std::time::Instant;

use ozma_capability::fault::Fault;
use serde_json::{json, Value};

use crate::nodes::{NodeError, NodeInfo, NodeRegistry};
pub use latency::{LatencyRecorder, LatencySummary};
pub use routing::{InputRouting, InputTarget, NoRouting, RecordingRouting};
pub use state::Switched;

/// A typed `focus.*` failure.
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum FocusError {
    /// The node is not registered (offline or unknown). Focus is unchanged.
    #[error("node not registered: {0}")]
    NotFound(String),
    #[error("invalid request: {0}")]
    InvalidRequest(String),
    /// The change could not be persisted; nothing changed. Only changes
    /// that are written before they are installed (a combined focus and
    /// registry change) can fail this way; focus-only changes are written
    /// asynchronously (C3.1).
    #[error("focus not persisted")]
    NotPersisted,
}

impl FocusError {
    /// The contract fault.
    pub fn fault(&self) -> Fault {
        match self {
            FocusError::NotFound(_) => Fault::NotFound,
            FocusError::InvalidRequest(_) => Fault::InvalidRequest,
            FocusError::NotPersisted => Fault::Unavailable,
        }
    }

    /// The HTTP error for the core route (`/nodes/{id}/activate`), with
    /// Python's bodies.
    pub fn to_node_error(&self) -> NodeError {
        match self {
            FocusError::NotFound(_) => NodeError::not_found(),
            FocusError::InvalidRequest(m) => NodeError::coded(400, "invalid_request", m),
            FocusError::NotPersisted => {
                NodeError::coded(500, "state_not_persisted", "the focus change could not be persisted")
            }
        }
    }
}

/// `focus.active`.
#[derive(Debug, Clone, PartialEq)]
pub struct ActiveFocus {
    pub active_node_id: Option<String>,
    pub scenario_id: Option<String>,
    pub node: Option<NodeInfo>,
}

impl ActiveFocus {
    /// `rpc.focus.active.response`.
    pub fn to_json(&self) -> Value {
        let mut v = json!({"active_node_id": self.active_node_id, "scenario_id": self.scenario_id});
        if let Some(n) = &self.node {
            v["node"] = Value::Object(n.view(self.active_node_id.as_deref()));
        }
        v
    }
}

impl Switched {
    /// `rpc.focus.activate.response`.
    pub fn to_json(&self) -> Value {
        json!({
            "active_node_id": self.active_node_id,
            "previous_node_id": self.previous_node_id,
            "scenario_id": self.scenario_id,
        })
    }
}

/// The single focus owner.
pub struct FocusOwner {
    registry: Arc<NodeRegistry>,
    latency: LatencyRecorder,
}

impl FocusOwner {
    /// Own focus in `registry`, routing input through `routing`. The hook
    /// gets the persisted route at once.
    pub fn new(registry: Arc<NodeRegistry>, routing: Arc<dyn InputRouting>) -> Self {
        if registry.set_input_routing(routing).is_err() {
            tracing::warn!("input routing already attached to the node registry; keeping the first");
        }
        FocusOwner {
            registry,
            latency: LatencyRecorder::default(),
        }
    }

    pub fn registry(&self) -> &Arc<NodeRegistry> {
        &self.registry
    }

    /// `focus.activate`: switch focus to a registered node. `scenario_id` is
    /// the automation scenario that asked for it; `None` (a direct
    /// activation) clears the active scenario (D5).
    pub fn activate(&self, node_id: &str, scenario_id: Option<&str>) -> Result<Switched, FocusError> {
        let started = Instant::now();
        let scenario = scenario_id.map(str::to_string);
        let r = self.registry.commit(
            |st, out| {
                let (switched, ev) = state::switch(st, node_id, scenario)?;
                out.push(ev);
                Ok(switched)
            },
            |e| {
                tracing::error!(error = %e, "focus change not persisted");
                FocusError::NotPersisted
            },
        );
        if r.is_ok() {
            self.latency.record(started.elapsed());
        }
        r
    }

    /// Record a scenario that has no bound node: focus stays, the scenario
    /// becomes the active one. Publishes `focus.changed`.
    pub fn set_unbound_scenario(&self, scenario_id: &str) -> Result<ActiveFocus, FocusError> {
        self.registry.commit(
            |st, out| {
                out.push(state::unbound_scenario(st, scenario_id.to_string())?);
                Ok(())
            },
            |e| {
                tracing::error!(error = %e, "focus change not persisted");
                FocusError::NotPersisted
            },
        )?;
        Ok(self.active())
    }

    /// `focus.active`.
    pub fn active(&self) -> ActiveFocus {
        let f = self.registry.focus();
        let node = f.active_node_id.as_deref().and_then(|id| self.registry.get(id));
        ActiveFocus {
            active_node_id: f.active_node_id,
            scenario_id: f.scenario_id,
            node,
        }
    }

    /// Switch-path latency of successful `activate` calls.
    pub fn latency(&self) -> LatencySummary {
        self.latency.summary()
    }
}
