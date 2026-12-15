// SPDX-License-Identifier: AGPL-3.0-only
//! Rust controller core state (plan `docs/controller-capability-migration-plan.md`,
//! Lane C, "What stays in the core").
//!
//! * [`nodes`] (C2): node registry, direct registration with protocol
//!   negotiation, heartbeat, removal, per-node tokens with revocation
//!   tombstones, the controller-wide fallback token, friendly names,
//!   persistence, core node events and the core node HTTP routes.
//!
//! The core never calls a capability. Node events are published on the
//! `ozma_capability` host bus (or any [`nodes::CoreEventSink`]).

pub mod nodes;
