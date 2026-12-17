// SPDX-License-Identifier: AGPL-3.0-only
//! Rust controller core state (plan `docs/controller-capability-migration-plan.md`,
//! Lane C, "What stays in the core").
//!
//! * [`nodes`] (C2): node registry, direct registration with protocol
//!   negotiation, heartbeat, removal, per-node tokens with revocation
//!   tombstones, the controller-wide fallback token, friendly names,
//!   persistence, core node events and the core node HTTP routes.
//! * [`focus`] (C3): the single focus owner (`focus.activate`,
//!   `focus.active`, `focus.changed`, `POST /nodes/{id}/activate`), persisted
//!   with the registry, and the input-routing hook. A focus switch is a
//!   routing change only; USB never moves. Focus-only changes are delivered
//!   first and persisted asynchronously (C3.1).
//!
//! The core never calls a capability. Node events are published on the
//! `ozma_capability` host bus (or any [`nodes::CoreEventSink`]).

pub mod focus;
pub mod nodes;
