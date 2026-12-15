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
//! * [`core_auth`]: `--core-auth` (C1, experimental): the core's auth
//!   state, from `ozma-controller-auth`;
//! * [`server`]: startup, serving and ordered shutdown.

pub mod config;
pub mod core_auth;
pub mod devkey;
pub mod edge;
pub mod legacy;
pub mod server;

pub use config::Config;
pub use server::{start, Controller};
