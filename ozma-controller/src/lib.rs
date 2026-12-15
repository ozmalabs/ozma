// SPDX-License-Identifier: AGPL-3.0-only
//! Ozma controller core, plan node B3.
//!
//! An axum edge on the controller API address that forwards every route,
//! HTTP and WebSocket, to the unchanged Python controller, run as one
//! capability with ID `legacy` through [`ozma_capability`]:
//!
//! * [`legacy`]: the legacy manifest, local route policy and core table;
//! * [`devkey`]: the development manifest-signing key (development only);
//! * worker supervision: `ozma-capability-workload` (B4's `Supervisor`
//!   over `NativeProcessBackend`);
//! * [`edge`]: tunnel paths and the transitional credential pass-through
//!   (off with `--core-auth`);
//! * [`core_auth`]: `--core-auth` (C1): the core's auth state, from
//!   `ozma-controller-auth`, and the key store (C4);
//! * [`server`]: startup, serving and ordered shutdown;
//! * [`selection`] (B6, generalising P1): per-capability selection of
//!   `legacy`, `python`, `rust-process` or `rust-inproc`, one switch
//!   procedure (gate, drain, fence, lease hand-off, start, open);
//!   [`catalog`]: what can be started for each capability ([`grid`],
//!   discovery); [`delivery`]: lease plans and their delivery;
//!   [`cors`]: CORS at the edge; [`auth`]: the legacy JWT shim for
//!   split-out routes; [`core_service`]: the core's `settings.get` and the
//!   bridged `nodes.*`.

pub mod auth;
pub mod catalog;
pub mod config;
pub mod core_auth;
pub mod core_service;
pub mod cors;
pub mod delivery;
pub mod devkey;
pub mod edge;
pub mod grid;
pub mod legacy;
pub mod selection;
pub mod server;

pub use config::Config;
pub use server::{start, Controller, ReloadHandle};
