// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Versioned declarative device program model and static validation.
//!
//! This crate deliberately contains no host I/O. A validated [`DeviceSpec`]
//! describes bounded operations which a later executor maps onto Ozma's
//! allowlisted bus backends.

mod model;
mod validate;

pub use model::*;
pub use validate::{validate, Diagnostic, ValidationLimits};
