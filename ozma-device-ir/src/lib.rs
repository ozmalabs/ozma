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
pub mod trace_import;
mod validate;

pub use artifact::{
    catalog_signing_payload, compile, decode_artifact, decode_catalog_manifest,
    is_valid_signer_key_id, parse_revoked_key, parse_revoked_signature, parse_signing_seed,
    parse_trusted_key, sign_artifact, sign_catalog_manifest, signing_public_key, ArtifactError,
    ArtifactSignature, CatalogEntry, CatalogManifest, CatalogSignature, CompiledArtifact,
    SignatureProfile, TrustedKey, ARTIFACT_SIGNATURE_DOMAIN, CATALOG_MANIFEST_VERSION,
    CATALOG_SIGNATURE_DOMAIN, DEVICE_ARTIFACT_VERSION, DEVICE_RUNTIME_ABI, MAX_ARTIFACT_BYTES,
    MAX_SIGNER_KEY_ID_BYTES, SIGNATURE_BYTES, SIGNING_PUBLIC_KEY_BYTES,
};
pub use execute::{
    execute_control, execute_init, execute_sample, BusAction, DeviceInstance, DeviceIo,
    ExecutionError, ExecutionResult, Value,
};
pub use model::*;
pub use validate::{firmware_warnings, validate, Diagnostic, ValidationLimits};
