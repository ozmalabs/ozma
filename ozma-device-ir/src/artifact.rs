// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
use crate::{validate, DeviceSpec, ValidationLimits};
use serde::{Deserialize, Serialize};
use thiserror::Error;

pub const DEVICE_ARTIFACT_VERSION: u32 = 1;
/// Bump when runtime execution semantics or the serialized spec contract
/// changes incompatibly.
pub const DEVICE_RUNTIME_ABI: u32 = 1;
pub const MAX_ARTIFACT_BYTES: usize = 1_048_576;

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
pub struct CompiledArtifact {
    pub artifact_version: u32,
    pub runtime_abi: u32,
    pub device_id: String,
    /// BLAKE3 of the canonical JSON serialization of `spec`.
    pub spec_digest: String,
    pub spec: DeviceSpec,
}

#[derive(Debug, Error)]
pub enum ArtifactError {
    #[error("device specification is invalid: {0}")]
    InvalidSpec(String),
    #[error("device artifact exceeds {MAX_ARTIFACT_BYTES} bytes")]
    TooLarge,
    #[error("device artifact JSON is invalid: {0}")]
    Json(#[from] serde_json::Error),
    #[error("unsupported device artifact format version {0}")]
    FormatVersion(u32),
    #[error("device artifact runtime ABI {found} is incompatible with {expected}")]
    RuntimeAbi { found: u32, expected: u32 },
    #[error("device artifact spec digest does not match its payload")]
    DigestMismatch,
    #[error("device artifact device id does not match its spec")]
    DeviceIdMismatch,
}

pub fn compile(spec: &DeviceSpec) -> Result<Vec<u8>, ArtifactError> {
    validate(spec, ValidationLimits::default()).map_err(|ds| {
        ArtifactError::InvalidSpec(
            ds.into_iter()
                .map(|d| format!("{}: {}", d.path, d.message))
                .collect::<Vec<_>>()
                .join("; "),
        )
    })?;
    let canonical = serde_json::to_vec(spec)?;
    if canonical.len() > MAX_ARTIFACT_BYTES {
        return Err(ArtifactError::TooLarge);
    }
    let artifact = CompiledArtifact {
        artifact_version: DEVICE_ARTIFACT_VERSION,
        runtime_abi: DEVICE_RUNTIME_ABI,
        device_id: spec.id.clone(),
        spec_digest: blake3::hash(&canonical).to_hex().to_string(),
        spec: spec.clone(),
    };
    let bytes = serde_json::to_vec(&artifact)?;
    if bytes.len() > MAX_ARTIFACT_BYTES {
        return Err(ArtifactError::TooLarge);
    }
    Ok(bytes)
}

pub fn decode_artifact(bytes: &[u8]) -> Result<CompiledArtifact, ArtifactError> {
    if bytes.len() > MAX_ARTIFACT_BYTES {
        return Err(ArtifactError::TooLarge);
    }
    let artifact: CompiledArtifact = serde_json::from_slice(bytes)?;
    if artifact.artifact_version != DEVICE_ARTIFACT_VERSION {
        return Err(ArtifactError::FormatVersion(artifact.artifact_version));
    }
    if artifact.runtime_abi != DEVICE_RUNTIME_ABI {
        return Err(ArtifactError::RuntimeAbi {
            found: artifact.runtime_abi,
            expected: DEVICE_RUNTIME_ABI,
        });
    }
    if artifact.device_id != artifact.spec.id {
        return Err(ArtifactError::DeviceIdMismatch);
    }
    validate(&artifact.spec, ValidationLimits::default()).map_err(|ds| {
        ArtifactError::InvalidSpec(
            ds.into_iter()
                .map(|d| format!("{}: {}", d.path, d.message))
                .collect::<Vec<_>>()
                .join("; "),
        )
    })?;
    let canonical = serde_json::to_vec(&artifact.spec)?;
    if blake3::hash(&canonical).to_hex().as_str() != artifact.spec_digest {
        return Err(ArtifactError::DigestMismatch);
    }
    Ok(artifact)
}
