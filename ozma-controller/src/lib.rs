// SPDX-License-Identifier: AGPL-3.0-only
//! Ozma controller core, plan node B3.
//!
//! An axum edge on the controller API address that forwards every route,
//! HTTP and WebSocket, to the unchanged Python controller, run as one
//! capability with ID `legacy` through [`ozma_capability`]:
//!
//! * [`legacy`]: the legacy manifest, local route policy and core table;
//! * [`devkey`]: the development manifest-signing key (development only);
//! * [`launcher`]: a minimal process launcher behind `WorkloadBackend`,
//!   replaced by B4's backend;
//! * [`edge`]: tunnel paths and the transitional credential pass-through
//!   (removed at C1);
//! * [`server`]: startup, serving and ordered shutdown.

pub mod config;
pub mod devkey;
pub mod edge;
pub mod launcher;
pub mod legacy;
pub mod server;

pub use config::Config;
pub use server::{start, Controller};
