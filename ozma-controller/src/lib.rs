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
//!   (removed at C1);
//! * [`server`]: startup, serving and ordered shutdown;
//! * [`grid`] (P1): grid served by the legacy, Python or Rust capability,
//!   switched with drain and fencing; [`auth`]: the legacy JWT shim for
//!   split-out routes; [`core_service`]: the core's `settings.get`.

pub mod auth;
pub mod config;
pub mod core_service;
pub mod devkey;
pub mod edge;
pub mod grid;
pub mod legacy;
pub mod server;

pub use config::Config;
pub use server::{start, Controller, ReloadHandle};
