// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Versioned declarative device program model and static validation.
//!
//! This crate deliberately contains no host I/O. A validated [`DeviceSpec`]
//! describes bounded operations which a later executor maps onto Ozma's
//! allowlisted bus backends.

mod artifact;
pub mod dbc_import;
pub mod ddsl_import;
pub mod devicetree_import;
mod execute;
mod model;
pub mod svd_import;
pub mod timed_io;
mod validate;

pub use artifact::{
    compile, decode_artifact, is_valid_signer_key_id, parse_trusted_key, sign_artifact,
    signing_public_key, ArtifactError, ArtifactSignature, CompiledArtifact,
    ARTIFACT_SIGNATURE_DOMAIN, DEVICE_ARTIFACT_VERSION, DEVICE_RUNTIME_ABI, MAX_ARTIFACT_BYTES,
    MAX_SIGNER_KEY_ID_BYTES,
};
pub use execute::{
    execute_control, execute_init, execute_sample, BusAction, DeviceInstance, DeviceIo,
    ExecutionError, ExecutionResult, Value,
};
pub use model::*;
pub use validate::{validate, Diagnostic, ValidationLimits};
