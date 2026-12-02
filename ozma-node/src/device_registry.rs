// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Build-time validated device IR artifacts embedded in the node binary.

use ozma_device_ir::{decode_artifact, ArtifactError, CompiledArtifact};

const SI7021: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/si7021.device-artifact.json"));

/// Load and verify the embedded declarative device catalog. No hardware is
/// opened; callers may select a definition only after bus capabilities and
/// addresses have been explicitly configured.
pub fn embedded_catalog() -> Result<Vec<CompiledArtifact>, ArtifactError> {
    Ok(vec![decode_artifact(SI7021)?])
}
