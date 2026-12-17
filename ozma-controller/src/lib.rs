// SPDX-License-Identifier: AGPL-3.0-only
//! Ozma controller core: plan nodes B3, P1, B6 and the core integration
//! INT-1 (C1 auth, C2 node registry, C3 focus, C4 key store).
//!
//! An axum edge on the controller API address. The core authenticates every
//! request, serves auth, users, nodes, tokens and focus itself, and
//! forwards every other route, HTTP and WebSocket, to the unchanged Python
//! controller, run as one capability with ID `legacy` through
//! [`ozma_capability`], or to a split-out capability:
//!
//! * [`legacy`]: the legacy manifest, local route policy and core table;
//! * [`devkey`]: the development manifest-signing key (development only);
//! * worker supervision: `ozma-capability-workload` (B4's `Supervisor`
//!   over `NativeProcessBackend`);
//! * [`edge`]: tunnel paths, core routes, core authentication per route
//!   class (C1);
//! * [`core_auth`]: the core's state: auth (`ozma-controller-auth`), the key
//!   store with the X.509 mesh CA (C4, C4.1), and the core services;
//! * [`core_nodes`]: the node registry and focus owner
//!   (`ozma-controller-core`, C2, C3, N3) with node tokens sealed by the
//!   key store;
//! * [`server`]: startup, serving and ordered shutdown;
//! * [`selection`] (B6, generalising P1): per-capability selection of
//!   `legacy`, `python`, `rust-process` or `rust-inproc`, one switch
//!   procedure (gate, drain, fence, lease hand-off, start, open);
//!   [`catalog`]: what can be started for each capability ([`grid`],
//!   discovery); [`delivery`]: lease plans and their delivery;
//!   [`cors`]: CORS at the edge; [`auth`]: B6's legacy JWT shim (config
//!   parsing only since INT-1); [`core_service`]: the core's `settings.get`
//!   in front of the core services;
//! * [`state_migration`]: `ozma-controller state import|export` (C5), the
//!   Python controller's core state into `<state>/core` and back.

pub mod auth;
pub mod browser_session;
pub mod catalog;
pub mod config;
pub mod contract;
pub mod core_auth;
pub mod core_ext;
pub mod core_mdns;
pub mod core_nodes;
pub mod core_service;
pub mod core_settings;
pub mod cors;
pub mod delivery;
pub mod devkey;
pub mod edge;
pub mod grid;
pub mod legacy;
pub mod node_gateway;
pub mod selection;
pub mod server;
pub mod state_migration;

pub use config::Config;
pub use server::{start, Controller, ReloadHandle};
