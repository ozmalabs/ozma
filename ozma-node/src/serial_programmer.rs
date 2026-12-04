//! Target-neutral, target-bound programmer contract and adapter dispatch.
//!
//! This module provides the target lease, registration, dispatch, and signed
//! verification boundary for programming adapters. Protocol and image handling
//! stay in each target adapter; callers cannot write until release verification
//! succeeds.
use serde::{Deserialize, Serialize};
use std::collections::{BTreeSet, HashMap};
use std::sync::{Arc, Mutex, MutexGuard};

use ozma_component::update_contract::{
    check_identity_assurance, ArtifactType, IdentityAssurance, SignedUpdate, UpdateError,
    MAX_UPDATE_BYTES,
};
use ozma_component::SigningTrustStore;

pub const PROGRAM_CHUNK_BYTES: usize = 4096;
pub const MAX_BUILD_INPUT_BYTES: usize = 32 * 1024 * 1024;
pub const MAX_BUILD_MODULES: usize = 64;
pub const MAX_BUILD_MODULE_ID_BYTES: usize = 128;
pub const MAX_BUILD_CAPABILITIES: usize = 128;

/// Versioned SDK composition manifest, paired with the payload bytes in a
/// BuildRequest. Digests bind every payload to the declared identity.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FirmwareManifestV1 {
    pub format_version: u32,
    pub target: ManifestTarget,
    pub core: ManifestCore,
    pub hal: ManifestHal,
    pub modules: Vec<ManifestModule>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ManifestTarget {
    pub family: String,
    pub model: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ManifestCore {
    pub id: String,
    pub version: String,
    pub core_abi: u32,
    pub artifact_sha256: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ManifestHal {
    pub id: String,
    pub version: String,
    pub hal_abi: u32,
    pub target: ManifestTarget,
    pub capabilities: Vec<String>,
    pub artifact_sha256: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "format", rename_all = "snake_case", deny_unknown_fields)]
pub enum ManifestModule {
    OzmaIr {
        id: String,
        version: String,
        required_capabilities: Vec<String>,
        artifact_sha256: String,
        device_ir_abi: u32,
    },
    NativeLowering {
        id: String,
        version: String,
        required_capabilities: Vec<String>,
        artifact_sha256: String,
        source_ir_sha256: String,
        compiler: ManifestCompiler,
        target: ManifestTarget,
        runtime_abi: u32,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ManifestCompiler {
    pub id: String,
    pub version: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ObservedTarget {
    pub target_id: String,
    pub hardware: String,
    /// How the adapter established `target_id` and `hardware`.
    pub assurance: IdentityAssurance,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ProgramState {
    Identifying,
    Transferring { written: usize, total: usize },
    Verifying,
    Complete,
    RecoveryRequired { written: usize },
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum ProgramError {
    #[error("target is already leased")]
    Busy,
    #[error("signed update rejected: {0}")]
    Update(#[from] UpdateError),
    #[error("wrong physical target")]
    WrongTarget,
    #[error("adapter does not support this signed artifact type")]
    UnsupportedArtifact,
    #[error("signed release flash method does not match selected adapter")]
    WrongMethod,
    #[error("transfer cancelled")]
    Cancelled,
    #[error("bootloader operation failed: {0}")]
    Backend(String),
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum BuildPipelineError {
    #[error("unknown target family")]
    UnknownTarget,
    #[error("build request target family does not match selected adapters")]
    WrongFamily,
    #[error("builder or programmer does not support this artifact type")]
    UnsupportedArtifact,
    #[error("build input exceeds the bounded size limit")]
    InputTooLarge,
    #[error("build request has invalid core or module inputs: {0}")]
    InvalidInput(&'static str),
    #[error("built artifact exceeds the signed update size limit")]
    OutputTooLarge,
    #[error("target model is not declared by the signed release")]
    UnsupportedModel,
    #[error("builder returned an artifact for a different family or type")]
    MismatchedOutput,
    #[error("target programming failed: {0}")]
    Program(#[from] ProgramError),
    #[error("target build failed: {0}")]
    Build(String),
}

fn validate_build_output_size(size: u64) -> Result<(), BuildPipelineError> {
    if size > MAX_UPDATE_BYTES {
        Err(BuildPipelineError::OutputTooLarge)
    } else {
        Ok(())
    }
}

/// A module assembled into the target firmware image.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BuildModule {
    pub id: String,
    pub bytes: Vec<u8>,
    pub format: BuildModuleFormat,
    pub capabilities: BTreeSet<String>,
}

/// Target-specific executable hardware layer selected for the firmware.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BuildHal {
    pub bytes: Vec<u8>,
    pub target_family: String,
    pub target_model: String,
    pub capabilities: BTreeSet<String>,
}

/// Ozma IR is the portable source form. A native lowering records enough
/// provenance for the target builder to enforce its runtime/module contract.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BuildModuleFormat {
    OzmaIr,
    CompiledOzmaIr {
        source_ir: Vec<u8>,
        source_ir_sha256: String,
        compiler_id: String,
        compiler_version: String,
        target_family: String,
        target_model: String,
        runtime_abi: u32,
        capabilities: BTreeSet<String>,
    },
}

/// Bounded core-plus-feature bundle passed to a target-specific builder.
/// Inputs are data, never command lines; adapters choose and validate their
/// own fixed toolchain invocation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BuildRequest {
    pub target_family: String,
    pub target_model: String,
    pub artifact_type: ArtifactType,
    pub core_firmware: Vec<u8>,
    pub hal: BuildHal,
    pub modules: Vec<BuildModule>,
    /// SDK manifest v1 describing the exact payloads and composition above.
    pub manifest: FirmwareManifestV1,
}

fn valid_build_identifier(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= MAX_BUILD_MODULE_ID_BYTES
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

fn sha256_hex(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

impl BuildRequest {
    fn validate(&self) -> Result<(), BuildPipelineError> {
        if !valid_build_identifier(&self.target_family)
            || !valid_build_identifier(&self.target_model)
        {
            return Err(BuildPipelineError::InvalidInput(
                "target family or model is invalid",
            ));
        }
        if self.core_firmware.is_empty() {
            return Err(BuildPipelineError::InvalidInput("core firmware is empty"));
        }
        if self.hal.bytes.is_empty()
            || self.hal.target_family != self.target_family
            || self.hal.target_model != self.target_model
            || self.hal.capabilities.len() > MAX_BUILD_CAPABILITIES
            || self
                .hal
                .capabilities
                .iter()
                .any(|capability| !valid_build_identifier(capability))
        {
            return Err(BuildPipelineError::InvalidInput(
                "HAL bytes, target binding, or capabilities are invalid",
            ));
        }
        if self.modules.len() > MAX_BUILD_MODULES {
            return Err(BuildPipelineError::InvalidInput("too many feature modules"));
        }
        let mut total_bytes = self
            .core_firmware
            .len()
            .checked_add(self.hal.bytes.len())
            .ok_or(BuildPipelineError::InputTooLarge)?;
        let mut module_ids = BTreeSet::new();
        for module in &self.modules {
            if !valid_build_identifier(&module.id) || !module_ids.insert(module.id.as_str()) {
                return Err(BuildPipelineError::InvalidInput(
                    "empty, oversized, malformed, or duplicate module id",
                ));
            }
            if module.bytes.is_empty() {
                return Err(BuildPipelineError::InvalidInput("feature module is empty"));
            }
            if module.capabilities.len() > MAX_BUILD_CAPABILITIES
                || module
                    .capabilities
                    .iter()
                    .any(|capability| !valid_build_identifier(capability))
            {
                return Err(BuildPipelineError::InvalidInput(
                    "feature module capabilities are invalid",
                ));
            }
            if !module.capabilities.is_subset(&self.hal.capabilities) {
                return Err(BuildPipelineError::InvalidInput(
                    "feature module requests unavailable HAL capability",
                ));
            }
            total_bytes = total_bytes
                .checked_add(module.bytes.len())
                .ok_or(BuildPipelineError::InputTooLarge)?;
            match &module.format {
                BuildModuleFormat::OzmaIr => {}
                BuildModuleFormat::CompiledOzmaIr {
                    source_ir,
                    source_ir_sha256,
                    compiler_id,
                    compiler_version,
                    target_family,
                    target_model,
                    runtime_abi,
                    capabilities,
                } => {
                    total_bytes = total_bytes
                        .checked_add(source_ir.len())
                        .ok_or(BuildPipelineError::InputTooLarge)?;
                    if source_ir.is_empty()
                        || source_ir_sha256 != &sha256_hex(source_ir)
                        || compiler_id.is_empty()
                        || compiler_id.len() > MAX_BUILD_MODULE_ID_BYTES
                        || compiler_version.is_empty()
                        || compiler_version.len() > MAX_BUILD_MODULE_ID_BYTES
                        || compiler_id.chars().any(char::is_control)
                        || compiler_version.chars().any(char::is_control)
                        || !valid_build_identifier(target_family)
                        || !valid_build_identifier(target_model)
                        || target_family != &self.target_family
                        || target_model != &self.target_model
                        || *runtime_abi == 0
                        || capabilities.len() > MAX_BUILD_CAPABILITIES
                        || capabilities
                            .iter()
                            .any(|capability| !valid_build_identifier(capability))
                        || capabilities != &module.capabilities
                        || !capabilities.is_subset(&self.hal.capabilities)
                    {
                        return Err(BuildPipelineError::InvalidInput(
                            "compiled module provenance or target metadata is invalid",
                        ));
                    }
                }
            }
            if total_bytes > MAX_BUILD_INPUT_BYTES {
                return Err(BuildPipelineError::InputTooLarge);
            }
        }
        if total_bytes > MAX_BUILD_INPUT_BYTES {
            return Err(BuildPipelineError::InputTooLarge);
        }
        self.validate_manifest()?;
        Ok(())
    }

    /// Serialize the validated, versioned SDK manifest for a target builder.
    /// The compact JSON representation is deterministic because capabilities
    /// are required to be sorted and module order is significant.
    pub fn manifest_json(&self) -> Result<Vec<u8>, BuildPipelineError> {
        self.validate()?;
        serde_json::to_vec(&self.manifest)
            .map_err(|_| BuildPipelineError::InvalidInput("manifest serialization failed"))
    }

    fn validate_manifest(&self) -> Result<(), BuildPipelineError> {
        let invalid = |message| BuildPipelineError::InvalidInput(message);
        let m = &self.manifest;
        if m.format_version != 1
            || m.target.family != self.target_family
            || m.target.model != self.target_model
            || !valid_build_identifier(&m.core.id)
            || !valid_manifest_version(&m.core.version)
            || m.core.core_abi == 0
            || m.core.artifact_sha256 != sha256_hex(&self.core_firmware)
            || !valid_build_identifier(&m.hal.id)
            || !valid_manifest_version(&m.hal.version)
            || m.hal.hal_abi == 0
            || m.hal.target != m.target
            || m.hal.artifact_sha256 != sha256_hex(&self.hal.bytes)
            || !canonical_capabilities(&m.hal.capabilities)
            || m.hal.capabilities.iter().cloned().collect::<BTreeSet<_>>() != self.hal.capabilities
            || m.modules.len() != self.modules.len()
        {
            return Err(invalid(
                "manifest identity, ABI, target, digest, or HAL capabilities mismatch",
            ));
        }
        for (declared, payload) in m.modules.iter().zip(&self.modules) {
            let (id, version, capabilities, artifact_digest) = match declared {
                ManifestModule::OzmaIr {
                    id,
                    version,
                    required_capabilities,
                    artifact_sha256,
                    device_ir_abi,
                } => {
                    if *device_ir_abi == 0 || !matches!(payload.format, BuildModuleFormat::OzmaIr) {
                        return Err(invalid("manifest module format or Device IR ABI mismatch"));
                    }
                    (id, version, required_capabilities, artifact_sha256)
                }
                ManifestModule::NativeLowering {
                    id,
                    version,
                    required_capabilities,
                    artifact_sha256,
                    source_ir_sha256,
                    compiler,
                    target,
                    runtime_abi,
                } => {
                    let BuildModuleFormat::CompiledOzmaIr {
                        source_ir,
                        source_ir_sha256: payload_source_digest,
                        compiler_id,
                        compiler_version,
                        target_family,
                        target_model,
                        runtime_abi: payload_abi,
                        capabilities,
                    } = &payload.format
                    else {
                        return Err(invalid(
                            "manifest module format or native provenance mismatch",
                        ));
                    };
                    if source_ir_sha256 != payload_source_digest
                        || source_ir_sha256 != &sha256_hex(source_ir)
                        || compiler.id != *compiler_id
                        || compiler.version != *compiler_version
                        || target.family != *target_family
                        || target.model != *target_model
                        || target != &m.target
                        || runtime_abi != payload_abi
                        || capabilities.iter().cloned().collect::<Vec<_>>()
                            != *required_capabilities
                    {
                        return Err(invalid("manifest native-lowering provenance mismatch"));
                    }
                    (id, version, required_capabilities, artifact_sha256)
                }
            };
            if id != &payload.id
                || !valid_manifest_version(version)
                || !canonical_capabilities(capabilities)
                || capabilities.iter().cloned().collect::<BTreeSet<_>>() != payload.capabilities
                || artifact_digest != &sha256_hex(&payload.bytes)
            {
                return Err(invalid(
                    "manifest module identity, capability, or payload digest mismatch",
                ));
            }
        }
        Ok(())
    }
}

fn valid_manifest_version(value: &str) -> bool {
    !value.is_empty() && value.len() <= 128 && !value.chars().any(char::is_control)
}

fn canonical_capabilities(values: &[String]) -> bool {
    values.len() <= MAX_BUILD_CAPABILITIES
        && values.iter().all(|v| valid_build_identifier(v))
        && values.windows(2).all(|w| w[0] < w[1])
}

/// Output of a target-specific build adapter, checked against the selected
/// family and signed artifact type before it can reach a programmer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BuildArtifact {
    pub target_family: String,
    pub target_model: String,
    pub artifact_type: ArtifactType,
    pub bytes: Vec<u8>,
}

pub trait TargetBuildAdapter: Send + Sync {
    fn target_family(&self) -> &'static str;
    fn supports_model(&self, model: &str) -> bool;
    fn supports_artifact(&self, artifact: ArtifactType) -> bool;
    /// ABIs must be explicitly implemented by each registered builder.
    fn supports_core_abi(&self, abi: u32) -> bool;
    fn supports_hal_abi(&self, abi: u32) -> bool;
    fn supports_device_ir_abi(&self, abi: u32) -> bool;
    fn supports_runtime_abi(&self, abi: u32) -> bool;
    fn build(&self, request: &BuildRequest) -> Result<BuildArtifact, String>;
}

/// A backend owns the exclusive serial stream and ESP bootloader protocol.
/// Implementations must not offer the same port to the interactive console
/// while this lease is held.
pub trait EspSerialBootloader: Send + Sync {
    fn identify(&self) -> Result<ObservedTarget, String>;
    /// Begin a new image transfer after the signed release has been verified.
    /// Backends may erase storage here, so this must never be called earlier.
    fn begin_flash(&self, _image_size: usize) -> Result<(), String> {
        Ok(())
    }
    fn write_chunk(&self, offset: usize, data: &[u8]) -> Result<(), String>;
    fn verify_written_image(&self, expected_sha256: &str) -> Result<(), String>;
}

/// One concrete target programming adapter. `target_family` is a stable
/// operator-facing dispatch key; protocol details stay inside this adapter.
pub trait TargetProgrammerAdapter: Send + Sync {
    fn target_family(&self) -> &'static str;
    fn supports_artifact(&self, artifact: ArtifactType) -> bool;
    fn supports_hardware(&self, hardware: &str) -> bool;
    fn flash_method_id(&self) -> &'static str;
    fn identify(&self) -> Result<ObservedTarget, String>;
    fn begin_flash(&self, image_size: usize) -> Result<(), String>;
    fn write_chunk(&self, offset: usize, data: &[u8]) -> Result<(), String>;
    fn verify_written_image(&self, expected_sha256: &str) -> Result<(), String>;
}

// Existing ESP bootloader implementations become the first concrete adapter.
impl<T: EspSerialBootloader> TargetProgrammerAdapter for T {
    fn target_family(&self) -> &'static str {
        "esp32"
    }
    fn supports_artifact(&self, artifact: ArtifactType) -> bool {
        artifact == ArtifactType::FirmwareImage
    }
    fn supports_hardware(&self, hardware: &str) -> bool {
        hardware == "esp32"
    }
    fn flash_method_id(&self) -> &'static str {
        "serial_bootloader"
    }
    fn identify(&self) -> Result<ObservedTarget, String> {
        EspSerialBootloader::identify(self)
    }
    fn begin_flash(&self, size: usize) -> Result<(), String> {
        EspSerialBootloader::begin_flash(self, size)
    }
    fn write_chunk(&self, offset: usize, data: &[u8]) -> Result<(), String> {
        EspSerialBootloader::write_chunk(self, offset, data)
    }
    fn verify_written_image(&self, sha: &str) -> Result<(), String> {
        EspSerialBootloader::verify_written_image(self, sha)
    }
}

impl TargetProgrammerAdapter for Box<dyn TargetProgrammerAdapter> {
    fn target_family(&self) -> &'static str {
        (**self).target_family()
    }
    fn supports_artifact(&self, artifact: ArtifactType) -> bool {
        (**self).supports_artifact(artifact)
    }
    fn supports_hardware(&self, hardware: &str) -> bool {
        (**self).supports_hardware(hardware)
    }
    fn flash_method_id(&self) -> &'static str {
        (**self).flash_method_id()
    }
    fn identify(&self) -> Result<ObservedTarget, String> {
        (**self).identify()
    }
    fn begin_flash(&self, size: usize) -> Result<(), String> {
        (**self).begin_flash(size)
    }
    fn write_chunk(&self, offset: usize, data: &[u8]) -> Result<(), String> {
        (**self).write_chunk(offset, data)
    }
    fn verify_written_image(&self, sha: &str) -> Result<(), String> {
        (**self).verify_written_image(sha)
    }
}

#[derive(Clone, Default)]
pub struct TargetLease(Arc<Mutex<()>>);

impl TargetLease {
    fn acquire(&self) -> Result<MutexGuard<'_, ()>, ProgramError> {
        self.0.try_lock().map_err(|_| ProgramError::Busy)
    }
}

pub struct TargetProgrammer<B> {
    backend: B,
    lease: TargetLease,
}

/// Compatibility alias for the original serial-focused name.
pub type SerialProgrammer<B> = TargetProgrammer<B>;

/// Registration table for independently implemented target adapters.
#[derive(Default)]
pub struct ProgrammerRegistry {
    adapters: HashMap<String, (Box<dyn TargetProgrammerAdapter>, TargetLease)>,
}

impl ProgrammerRegistry {
    pub fn register(
        &mut self,
        adapter: Box<dyn TargetProgrammerAdapter>,
        lease: TargetLease,
    ) -> Result<(), &'static str> {
        let family = adapter.target_family().to_owned();
        if family.is_empty() || self.adapters.contains_key(&family) {
            return Err("empty or duplicate target family");
        }
        self.adapters.insert(family, (adapter, lease));
        Ok(())
    }

    pub fn adapter(&self, family: &str) -> Option<TargetProgrammer<&dyn TargetProgrammerAdapter>> {
        self.adapters
            .get(family)
            .map(|(adapter, lease)| TargetProgrammer {
                backend: adapter.as_ref(),
                lease: lease.clone(),
            })
    }
}

/// A family-keyed pair of build and programming adapters. It deliberately
/// stores adapter implementations, not tool names or shell commands.
#[derive(Default)]
pub struct BuildProgramRegistry {
    targets: HashMap<
        String,
        (
            Box<dyn TargetBuildAdapter>,
            Box<dyn TargetProgrammerAdapter>,
            TargetLease,
        ),
    >,
}

impl BuildProgramRegistry {
    pub fn register(
        &mut self,
        builder: Box<dyn TargetBuildAdapter>,
        programmer: Box<dyn TargetProgrammerAdapter>,
        lease: TargetLease,
    ) -> Result<(), &'static str> {
        let family = builder.target_family();
        if family.is_empty()
            || family != programmer.target_family()
            || self.targets.contains_key(family)
        {
            return Err("empty, duplicate, or mismatched target family");
        }
        self.targets
            .insert(family.to_owned(), (builder, programmer, lease));
        Ok(())
    }

    pub fn select(&self, family: &str) -> Option<BuildProgramPipeline<'_>> {
        self.targets
            .get(family)
            .map(|(builder, programmer, lease)| BuildProgramPipeline {
                builder: builder.as_ref(),
                programmer: programmer.as_ref(),
                lease: lease.clone(),
                family: family.to_owned(),
            })
    }
}

pub struct BuildProgramPipeline<'a> {
    builder: &'a dyn TargetBuildAdapter,
    programmer: &'a dyn TargetProgrammerAdapter,
    lease: TargetLease,
    family: String,
}

impl BuildProgramPipeline<'_> {
    pub fn build(&self, request: &BuildRequest) -> Result<BuildArtifact, BuildPipelineError> {
        if request.target_family != self.family {
            return Err(BuildPipelineError::WrongFamily);
        }
        request.validate()?;
        if !self.builder.supports_model(&request.target_model) {
            return Err(BuildPipelineError::UnsupportedModel);
        }
        if !self
            .builder
            .supports_core_abi(request.manifest.core.core_abi)
            || !self.builder.supports_hal_abi(request.manifest.hal.hal_abi)
            || request.manifest.modules.iter().any(|module| match module {
                ManifestModule::OzmaIr { device_ir_abi, .. } => {
                    !self.builder.supports_device_ir_abi(*device_ir_abi)
                }
                ManifestModule::NativeLowering { runtime_abi, .. } => {
                    !self.builder.supports_runtime_abi(*runtime_abi)
                }
            })
        {
            return Err(BuildPipelineError::InvalidInput(
                "builder does not support manifest Core, HAL, or module ABI",
            ));
        }
        if !self.builder.supports_artifact(request.artifact_type)
            || !self.programmer.supports_artifact(request.artifact_type)
        {
            return Err(BuildPipelineError::UnsupportedArtifact);
        }
        let output = self
            .builder
            .build(request)
            .map_err(BuildPipelineError::Build)?;
        if output.target_family != self.family
            || output.target_model != request.target_model
            || output.artifact_type != request.artifact_type
        {
            return Err(BuildPipelineError::MismatchedOutput);
        }
        validate_build_output_size(output.bytes.len() as u64)?;
        Ok(output)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn build_and_flash(
        &self,
        request: &BuildRequest,
        release: &SignedUpdate,
        keys: &SigningTrustStore,
        now: u64,
        grants: &BTreeSet<String>,
        revoked: &BTreeSet<String>,
        cancelled: &std::sync::atomic::AtomicBool,
        progress: impl FnMut(ProgramState),
    ) -> Result<(), BuildPipelineError> {
        if release.payload.artifact_type != request.artifact_type {
            return Err(BuildPipelineError::UnsupportedArtifact);
        }
        if !release
            .payload
            .compatible_hardware
            .iter()
            .any(|model| model == &request.target_model)
        {
            return Err(BuildPipelineError::UnsupportedModel);
        }
        let artifact = self.build(request)?;
        TargetProgrammer::new(self.programmer, self.lease.clone()).flash(
            release,
            keys,
            now,
            grants,
            revoked,
            &artifact.bytes,
            cancelled,
            progress,
        )?;
        Ok(())
    }
}

impl TargetProgrammerAdapter for &dyn TargetProgrammerAdapter {
    fn target_family(&self) -> &'static str {
        (**self).target_family()
    }
    fn supports_artifact(&self, artifact: ArtifactType) -> bool {
        (**self).supports_artifact(artifact)
    }
    fn supports_hardware(&self, hardware: &str) -> bool {
        (**self).supports_hardware(hardware)
    }
    fn flash_method_id(&self) -> &'static str {
        (**self).flash_method_id()
    }
    fn identify(&self) -> Result<ObservedTarget, String> {
        (**self).identify()
    }
    fn begin_flash(&self, size: usize) -> Result<(), String> {
        (**self).begin_flash(size)
    }
    fn write_chunk(&self, offset: usize, data: &[u8]) -> Result<(), String> {
        (**self).write_chunk(offset, data)
    }
    fn verify_written_image(&self, sha: &str) -> Result<(), String> {
        (**self).verify_written_image(sha)
    }
}

impl<B: TargetProgrammerAdapter> TargetProgrammer<B> {
    pub fn new(backend: B, lease: TargetLease) -> Self {
        Self { backend, lease }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn flash(
        &self,
        release: &SignedUpdate,
        keys: &SigningTrustStore,
        now: u64,
        grants: &BTreeSet<String>,
        revoked: &BTreeSet<String>,
        image: &[u8],
        cancelled: &std::sync::atomic::AtomicBool,
        mut progress: impl FnMut(ProgramState),
    ) -> Result<(), ProgramError> {
        let _lease = self.lease.acquire()?;
        progress(ProgramState::Identifying);
        let target = self.backend.identify().map_err(ProgramError::Backend)?;
        release.verify(
            keys,
            now,
            &target.target_id,
            &target.hardware,
            None,
            grants,
            revoked,
            image,
        )?;
        check_identity_assurance(&release.payload.operation, target.assurance)?;
        if release.payload.flash_method_id.as_deref() != Some(self.backend.flash_method_id()) {
            return Err(ProgramError::WrongMethod);
        }
        if !self.backend.supports_hardware(&target.hardware) {
            return Err(ProgramError::WrongTarget);
        }
        if !self
            .backend
            .supports_artifact(release.payload.artifact_type)
        {
            return Err(ProgramError::UnsupportedArtifact);
        }
        if let Err(error) = self.backend.begin_flash(image.len()) {
            // FLASH_BEGIN can erase storage before its response is lost or
            // reports an error; conservatively require recovery from offset 0.
            progress(ProgramState::RecoveryRequired { written: 0 });
            return Err(ProgramError::Backend(error));
        }
        let mut written = 0;
        while written < image.len() {
            if cancelled.load(std::sync::atomic::Ordering::Acquire) {
                progress(ProgramState::RecoveryRequired { written });
                return Err(ProgramError::Cancelled);
            }
            let end = (written + PROGRAM_CHUNK_BYTES).min(image.len());
            if let Err(err) = self.backend.write_chunk(written, &image[written..end]) {
                progress(ProgramState::RecoveryRequired { written });
                return Err(ProgramError::Backend(err));
            }
            written = end;
            progress(ProgramState::Transferring {
                written,
                total: image.len(),
            });
        }
        progress(ProgramState::Verifying);
        if let Err(err) = self.backend.verify_written_image(&release.payload.sha256) {
            progress(ProgramState::RecoveryRequired { written });
            return Err(ProgramError::Backend(err));
        }
        progress(ProgramState::Complete);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ozma_component::update_contract::{ArtifactType, UpdatePayload};
    use ozma_crypto::IdentityKeyPair;
    use std::sync::atomic::{AtomicBool, Ordering};

    #[derive(Default)]
    struct MockBootloader {
        target: ObservedTarget,
        identify_calls: std::sync::atomic::AtomicUsize,
        writes: Mutex<Vec<(usize, Vec<u8>)>>,
        verify_ok: bool,
        fail_begin: bool,
    }

    impl Default for ObservedTarget {
        fn default() -> Self {
            Self {
                target_id: "esp-01".into(),
                hardware: "esp32".into(),
                assurance: IdentityAssurance::HardwareMeasured,
            }
        }
    }

    impl EspSerialBootloader for MockBootloader {
        fn identify(&self) -> Result<ObservedTarget, String> {
            self.identify_calls.fetch_add(1, Ordering::SeqCst);
            Ok(self.target.clone())
        }
        fn begin_flash(&self, _: usize) -> Result<(), String> {
            if self.fail_begin {
                Err("begin response lost after possible erase".into())
            } else {
                Ok(())
            }
        }
        fn write_chunk(&self, offset: usize, data: &[u8]) -> Result<(), String> {
            self.writes.lock().unwrap().push((offset, data.to_vec()));
            Ok(())
        }
        fn verify_written_image(&self, _: &str) -> Result<(), String> {
            if self.verify_ok {
                Ok(())
            } else {
                Err("readback mismatch".into())
            }
        }
    }

    fn setup(
        target_id: &str,
        verify_ok: bool,
    ) -> (
        SerialProgrammer<MockBootloader>,
        SignedUpdate,
        SigningTrustStore,
        Vec<u8>,
    ) {
        let image = vec![0x5a; PROGRAM_CHUNK_BYTES + 9];
        let key = IdentityKeyPair::from_seed(&[7; 32]);
        let payload = UpdatePayload {
            contract_version: 1,
            release_id: "release-1".into(),
            operation: "initial_flash".into(),
            flash_method_id: Some("serial_bootloader".into()),
            artifact_type: ArtifactType::FirmwareImage,
            target_id: "esp-01".into(),
            compatible_hardware: vec!["esp32".into()],
            artifact_size: image.len() as u64,
            sha256: image.iter().map(|b| format!("{b:02x}")).collect::<String>(),
            expires_at: 100,
            required_permission: "firmware.flash".into(),
            runtime_abi: None,
            capabilities: BTreeSet::new(),
            resource_bindings: BTreeSet::new(),
            signature_algorithm: None,
        };
        // Recompute SHA-256 using the same digest as the update contract.
        use sha2::{Digest, Sha256};
        let payload = UpdatePayload {
            sha256: Sha256::digest(&image)
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect(),
            ..payload
        };
        let signed = SignedUpdate::sign(payload, "publisher".into(), &key);
        let mut trust = SigningTrustStore::new();
        trust.insert_ed25519("publisher", key.public_key()).unwrap();
        let backend = MockBootloader {
            target: ObservedTarget {
                target_id: target_id.into(),
                hardware: "esp32".into(),
                assurance: IdentityAssurance::HardwareMeasured,
            },
            identify_calls: std::sync::atomic::AtomicUsize::new(0),
            writes: Mutex::new(Vec::new()),
            verify_ok,
            fail_begin: false,
        };
        (
            SerialProgrammer::new(backend, TargetLease::default()),
            signed,
            trust,
            image,
        )
    }

    fn grants() -> BTreeSet<String> {
        BTreeSet::from(["firmware.flash".into()])
    }

    struct OtherTargetAdapter;
    impl TargetProgrammerAdapter for OtherTargetAdapter {
        fn target_family(&self) -> &'static str {
            "example-mcu"
        }
        fn supports_artifact(&self, artifact: ArtifactType) -> bool {
            artifact == ArtifactType::FirmwareImage
        }
        fn supports_hardware(&self, hardware: &str) -> bool {
            hardware == "example-mcu-v2"
        }
        fn flash_method_id(&self) -> &'static str {
            "serial_bootloader"
        }
        fn identify(&self) -> Result<ObservedTarget, String> {
            Ok(ObservedTarget {
                target_id: "board-9".into(),
                hardware: "example-mcu-v2".into(),
                assurance: IdentityAssurance::HardwareMeasured,
            })
        }
        fn begin_flash(&self, _: usize) -> Result<(), String> {
            Ok(())
        }
        fn write_chunk(&self, _: usize, _: &[u8]) -> Result<(), String> {
            Ok(())
        }
        fn verify_written_image(&self, _: &str) -> Result<(), String> {
            Ok(())
        }
    }

    struct MockBuilder {
        family: &'static str,
        output_family: &'static str,
        output_model: &'static str,
        build_calls: Arc<std::sync::atomic::AtomicUsize>,
    }
    impl TargetBuildAdapter for MockBuilder {
        fn target_family(&self) -> &'static str {
            self.family
        }
        fn supports_model(&self, model: &str) -> bool {
            model
                == if self.family == "esp32" {
                    "esp32"
                } else {
                    "example-mcu-v2"
                }
        }
        fn supports_artifact(&self, artifact: ArtifactType) -> bool {
            artifact == ArtifactType::FirmwareImage
        }
        fn supports_core_abi(&self, abi: u32) -> bool {
            abi == 1
        }
        fn supports_hal_abi(&self, abi: u32) -> bool {
            abi == 1
        }
        fn supports_device_ir_abi(&self, abi: u32) -> bool {
            abi == 1
        }
        fn supports_runtime_abi(&self, abi: u32) -> bool {
            abi == 1
        }
        fn build(&self, request: &BuildRequest) -> Result<BuildArtifact, String> {
            self.build_calls.fetch_add(1, Ordering::SeqCst);
            let mut bytes = request.core_firmware.clone();
            bytes.extend_from_slice(&request.hal.bytes);
            for module in &request.modules {
                bytes.extend_from_slice(&module.bytes);
            }
            Ok(BuildArtifact {
                target_family: self.output_family.into(),
                target_model: self.output_model.into(),
                artifact_type: request.artifact_type,
                bytes,
            })
        }
    }

    fn ir_module(id: &str, bytes: &[u8]) -> BuildModule {
        BuildModule {
            id: id.into(),
            bytes: bytes.to_vec(),
            format: BuildModuleFormat::OzmaIr,
            capabilities: BTreeSet::from(["i2c.read".into()]),
        }
    }

    fn build_request(
        family: &str,
        model: &str,
        core_firmware: &[u8],
        modules: Vec<BuildModule>,
    ) -> BuildRequest {
        let hal_bytes = vec![0xA0];
        let hal_capabilities = BTreeSet::from(["i2c.read".into(), "gpio.output".into()]);
        let target = ManifestTarget {
            family: family.into(),
            model: model.into(),
        };
        let manifest_modules = modules
            .iter()
            .map(|module| {
                let required_capabilities = module.capabilities.iter().cloned().collect();
                match &module.format {
                    BuildModuleFormat::OzmaIr => ManifestModule::OzmaIr {
                        id: module.id.clone(),
                        version: "1.0.0".into(),
                        required_capabilities,
                        artifact_sha256: sha256_hex(&module.bytes),
                        device_ir_abi: 1,
                    },
                    BuildModuleFormat::CompiledOzmaIr {
                        source_ir_sha256,
                        compiler_id,
                        compiler_version,
                        target_family,
                        target_model,
                        runtime_abi,
                        ..
                    } => ManifestModule::NativeLowering {
                        id: module.id.clone(),
                        version: "1.0.0".into(),
                        required_capabilities,
                        artifact_sha256: sha256_hex(&module.bytes),
                        source_ir_sha256: source_ir_sha256.clone(),
                        compiler: ManifestCompiler {
                            id: compiler_id.clone(),
                            version: compiler_version.clone(),
                        },
                        target: ManifestTarget {
                            family: target_family.clone(),
                            model: target_model.clone(),
                        },
                        runtime_abi: *runtime_abi,
                    },
                }
            })
            .collect();
        let manifest = FirmwareManifestV1 {
            format_version: 1,
            target: target.clone(),
            core: ManifestCore {
                id: "ozma.core.reference".into(),
                version: "0.1.0".into(),
                core_abi: 1,
                artifact_sha256: sha256_hex(core_firmware),
            },
            hal: ManifestHal {
                id: "ozma.hal.test".into(),
                version: "0.1.0".into(),
                hal_abi: 1,
                target,
                capabilities: hal_capabilities.iter().cloned().collect(),
                artifact_sha256: sha256_hex(&hal_bytes),
            },
            modules: manifest_modules,
        };
        BuildRequest {
            target_family: family.into(),
            target_model: model.into(),
            artifact_type: ArtifactType::FirmwareImage,
            core_firmware: core_firmware.to_vec(),
            hal: BuildHal {
                bytes: hal_bytes,
                target_family: family.into(),
                target_model: model.into(),
                capabilities: hal_capabilities,
            },
            modules,
            manifest,
        }
    }

    #[derive(Default)]
    struct ArtifactRejectingAdapter {
        begin_calls: std::sync::atomic::AtomicUsize,
    }
    impl TargetProgrammerAdapter for ArtifactRejectingAdapter {
        fn target_family(&self) -> &'static str {
            "artifact-rejecting"
        }
        fn supports_artifact(&self, _: ArtifactType) -> bool {
            false
        }
        fn supports_hardware(&self, hardware: &str) -> bool {
            hardware == "esp32"
        }
        fn flash_method_id(&self) -> &'static str {
            "serial_bootloader"
        }
        fn identify(&self) -> Result<ObservedTarget, String> {
            Ok(ObservedTarget {
                target_id: "esp-01".into(),
                hardware: "esp32".into(),
                assurance: IdentityAssurance::HardwareMeasured,
            })
        }
        fn begin_flash(&self, _: usize) -> Result<(), String> {
            self.begin_calls.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }
        fn write_chunk(&self, _: usize, _: &[u8]) -> Result<(), String> {
            Ok(())
        }
        fn verify_written_image(&self, _: &str) -> Result<(), String> {
            Ok(())
        }
    }

    #[test]
    fn registry_dispatches_arbitrary_registered_target_family() {
        let mut registry = ProgrammerRegistry::default();
        registry
            .register(Box::new(MockBootloader::default()), TargetLease::default())
            .unwrap();
        registry
            .register(Box::new(OtherTargetAdapter), TargetLease::default())
            .unwrap();
        let esp = registry.adapter("esp32").unwrap();
        assert_eq!(esp.backend.target_family(), "esp32");
        let programmer = registry.adapter("example-mcu").unwrap();
        assert_eq!(programmer.backend.target_family(), "example-mcu");
        assert_eq!(programmer.backend.identify().unwrap().target_id, "board-9");
    }

    #[test]
    fn sdk_manifest_vector_round_trips_and_build_request_binds_payloads() {
        let vector: serde_json::Value = serde_json::from_str(include_str!(
            "../../sdk/conformance/golden/device-firmware-manifest-v1.json"
        ))
        .unwrap();
        let accepted = vector["cases"]
            .as_array()
            .unwrap()
            .iter()
            .find(|case| case["expected"] == "accept")
            .unwrap();
        let manifest: FirmwareManifestV1 =
            serde_json::from_value(accepted["manifest"].clone()).unwrap();
        assert_eq!(manifest.format_version, 1);
        assert_eq!(
            serde_json::from_slice::<FirmwareManifestV1>(&serde_json::to_vec(&manifest).unwrap())
                .unwrap(),
            manifest
        );

        let request = build_request(
            "example-mcu",
            "example-mcu-v2",
            &[1, 2],
            vec![ir_module("sensor.temperature", &[3, 4])],
        );
        let serialized = request.manifest_json().unwrap();
        let encoded: serde_json::Value = serde_json::from_slice(&serialized).unwrap();
        assert_eq!(encoded["core"]["artifact_sha256"], sha256_hex(&[1, 2]));
        assert_eq!(encoded["hal"]["artifact_sha256"], sha256_hex(&[0xA0]));
        assert_eq!(
            encoded["modules"][0]["artifact_sha256"],
            sha256_hex(&[3, 4])
        );
    }

    #[test]
    fn manifest_mismatches_are_rejected_before_builder_dispatch() {
        let build_calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let mut registry = BuildProgramRegistry::default();
        registry
            .register(
                Box::new(MockBuilder {
                    family: "example-mcu",
                    output_family: "example-mcu",
                    output_model: "example-mcu-v2",
                    build_calls: build_calls.clone(),
                }),
                Box::new(OtherTargetAdapter),
                TargetLease::default(),
            )
            .unwrap();
        let pipeline = registry.select("example-mcu").unwrap();

        let mut wrong_core_digest = build_request("example-mcu", "example-mcu-v2", &[1], vec![]);
        wrong_core_digest.manifest.core.artifact_sha256 = "0".repeat(64);
        assert!(matches!(
            pipeline.build(&wrong_core_digest),
            Err(BuildPipelineError::InvalidInput(_))
        ));

        let mut wrong_hal_abi = build_request("example-mcu", "example-mcu-v2", &[1], vec![]);
        wrong_hal_abi.manifest.hal.hal_abi = 0;
        assert!(matches!(
            pipeline.build(&wrong_hal_abi),
            Err(BuildPipelineError::InvalidInput(_))
        ));

        let mut unsupported_hal_abi = build_request("example-mcu", "example-mcu-v2", &[1], vec![]);
        unsupported_hal_abi.manifest.hal.hal_abi = 2;
        assert_eq!(
            pipeline.build(&unsupported_hal_abi),
            Err(BuildPipelineError::InvalidInput(
                "builder does not support manifest Core, HAL, or module ABI"
            ))
        );

        let mut wrong_capabilities = build_request("example-mcu", "example-mcu-v2", &[1], vec![]);
        wrong_capabilities.manifest.hal.capabilities = vec!["gpio.output".into()];
        assert!(matches!(
            pipeline.build(&wrong_capabilities),
            Err(BuildPipelineError::InvalidInput(_))
        ));
        assert_eq!(build_calls.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn paired_build_program_selection_and_artifact_family_checks() {
        let mut registry = BuildProgramRegistry::default();
        registry
            .register(
                Box::new(MockBuilder {
                    family: "esp32",
                    output_family: "esp32",
                    output_model: "esp32",
                    build_calls: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
                }),
                Box::new(MockBootloader::default()),
                TargetLease::default(),
            )
            .unwrap();
        registry
            .register(
                Box::new(MockBuilder {
                    family: "example-mcu",
                    output_family: "example-mcu",
                    output_model: "example-mcu-v2",
                    build_calls: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
                }),
                Box::new(OtherTargetAdapter),
                TargetLease::default(),
            )
            .unwrap();

        for family in ["esp32", "example-mcu"] {
            let pipeline = registry.select(family).unwrap();
            let model = if family == "esp32" {
                "esp32"
            } else {
                "example-mcu-v2"
            };
            let artifact = pipeline
                .build(&build_request(
                    family,
                    model,
                    &[1, 2, 3],
                    vec![
                        ir_module("sensor.temperature", &[0x10]),
                        BuildModule {
                            id: "actuator.gpio".into(),
                            bytes: vec![0x20, 0x21],
                            format: BuildModuleFormat::CompiledOzmaIr {
                                source_ir: vec![0x30],
                                source_ir_sha256: sha256_hex(&[0x30]),
                                compiler_id: "ozma-irc".into(),
                                compiler_version: "0.1.0".into(),
                                target_family: family.into(),
                                target_model: model.into(),
                                runtime_abi: 1,
                                capabilities: BTreeSet::from(["gpio.output".into()]),
                            },
                            capabilities: BTreeSet::from(["gpio.output".into()]),
                        },
                    ],
                ))
                .unwrap();
            assert_eq!(artifact.target_family, family);
            assert_eq!(
                artifact.target_model,
                if family == "esp32" {
                    "esp32"
                } else {
                    "example-mcu-v2"
                }
            );
            assert_eq!(pipeline.programmer.target_family(), family);
            assert_eq!(artifact.bytes, [1, 2, 3, 0xA0, 0x10, 0x20, 0x21]);
        }
        let esp = registry.select("esp32").unwrap();
        assert_eq!(
            esp.build(&build_request(
                "example-mcu",
                "example-mcu-v2",
                &[1],
                vec![]
            )),
            Err(BuildPipelineError::WrongFamily)
        );
        let mut unsupported_artifact = build_request("esp32", "esp32", &[1], vec![]);
        unsupported_artifact.artifact_type = ArtifactType::DeviceIrBundle;
        assert_eq!(
            esp.build(&unsupported_artifact),
            Err(BuildPipelineError::UnsupportedArtifact)
        );

        assert_eq!(
            esp.build(&build_request("esp32", "unsupported-board", &[1], vec![])),
            Err(BuildPipelineError::UnsupportedModel)
        );

        let mut malformed = BuildProgramRegistry::default();
        malformed
            .register(
                Box::new(MockBuilder {
                    family: "example-mcu",
                    output_family: "example-mcu",
                    output_model: "esp32",
                    build_calls: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
                }),
                Box::new(OtherTargetAdapter),
                TargetLease::default(),
            )
            .unwrap();
        assert_eq!(
            malformed
                .select("example-mcu")
                .unwrap()
                .build(&build_request(
                    "example-mcu",
                    "example-mcu-v2",
                    &[1],
                    vec![]
                )),
            Err(BuildPipelineError::MismatchedOutput)
        );
    }

    #[test]
    fn combined_core_hal_and_modules_validate_before_builder_dispatch() {
        let build_calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let mut registry = BuildProgramRegistry::default();
        registry
            .register(
                Box::new(MockBuilder {
                    family: "example-mcu",
                    output_family: "example-mcu",
                    output_model: "example-mcu-v2",
                    build_calls: build_calls.clone(),
                }),
                Box::new(OtherTargetAdapter),
                TargetLease::default(),
            )
            .unwrap();
        let pipeline = registry.select("example-mcu").unwrap();

        let empty_id = build_request(
            "example-mcu",
            "example-mcu-v2",
            &[1],
            vec![ir_module("", &[2])],
        );
        assert_eq!(
            pipeline.build(&empty_id),
            Err(BuildPipelineError::InvalidInput(
                "empty, oversized, malformed, or duplicate module id"
            ))
        );

        let mut duplicate_ids = build_request(
            "example-mcu",
            "example-mcu-v2",
            &[1],
            vec![ir_module("feature", &[2]), ir_module("feature", &[3])],
        );
        assert_eq!(
            pipeline.build(&duplicate_ids),
            Err(BuildPipelineError::InvalidInput(
                "empty, oversized, malformed, or duplicate module id"
            ))
        );

        duplicate_ids.modules = vec![BuildModule {
            id: "native-feature".into(),
            bytes: vec![2],
            format: BuildModuleFormat::CompiledOzmaIr {
                source_ir: vec![0x31],
                source_ir_sha256: sha256_hex(&[0x31]),
                compiler_id: "ozma-irc".into(),
                compiler_version: "0.1.0".into(),
                target_family: "other-mcu".into(),
                target_model: "other-model".into(),
                runtime_abi: 1,
                capabilities: BTreeSet::from(["i2c.read".into()]),
            },
            capabilities: BTreeSet::from(["i2c.read".into()]),
        }];
        assert_eq!(
            pipeline.build(&duplicate_ids),
            Err(BuildPipelineError::InvalidInput(
                "compiled module provenance or target metadata is invalid"
            ))
        );

        duplicate_ids.modules[0].format = BuildModuleFormat::CompiledOzmaIr {
            source_ir: vec![0x31],
            source_ir_sha256: sha256_hex(&[0x32]),
            compiler_id: "ozma-irc".into(),
            compiler_version: "0.1.0".into(),
            target_family: "example-mcu".into(),
            target_model: "example-mcu-v2".into(),
            runtime_abi: 1,
            capabilities: BTreeSet::from(["i2c.read".into()]),
        };
        assert_eq!(
            pipeline.build(&duplicate_ids),
            Err(BuildPipelineError::InvalidInput(
                "compiled module provenance or target metadata is invalid"
            ))
        );

        let mut wrong_hal_target = build_request("example-mcu", "example-mcu-v2", &[1], vec![]);
        wrong_hal_target.hal.target_model = "other-model".into();
        assert_eq!(
            pipeline.build(&wrong_hal_target),
            Err(BuildPipelineError::InvalidInput(
                "HAL bytes, target binding, or capabilities are invalid"
            ))
        );

        let mut unavailable_capability = build_request(
            "example-mcu",
            "example-mcu-v2",
            &[1],
            vec![ir_module("feature", &[2])],
        );
        unavailable_capability.hal.capabilities.clear();
        assert_eq!(
            pipeline.build(&unavailable_capability),
            Err(BuildPipelineError::InvalidInput(
                "feature module requests unavailable HAL capability"
            ))
        );

        let mut oversized = build_request(
            "example-mcu",
            "example-mcu-v2",
            &vec![0; MAX_BUILD_INPUT_BYTES],
            vec![],
        );
        oversized.hal.bytes = vec![0];
        assert_eq!(
            pipeline.build(&oversized),
            Err(BuildPipelineError::InputTooLarge)
        );
        assert_eq!(build_calls.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn build_and_flash_uses_selected_target_pair_and_signed_output() {
        let (_, release, keys, image) = setup("esp-01", true);
        let mut registry = BuildProgramRegistry::default();
        registry
            .register(
                Box::new(MockBuilder {
                    family: "esp32",
                    output_family: "esp32",
                    output_model: "esp32",
                    build_calls: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
                }),
                Box::new(MockBootloader {
                    verify_ok: true,
                    ..MockBootloader::default()
                }),
                TargetLease::default(),
            )
            .unwrap();
        let pipeline = registry.select("esp32").unwrap();
        let mut states = Vec::new();
        let mut request = build_request("esp32", "esp32", &image[..image.len() - 1], vec![]);
        request.hal.bytes = vec![*image.last().unwrap()];
        request.manifest.hal.artifact_sha256 = sha256_hex(&request.hal.bytes);
        pipeline
            .build_and_flash(
                &request,
                &release,
                &keys,
                1,
                &grants(),
                &BTreeSet::new(),
                &AtomicBool::new(false),
                |state| states.push(state),
            )
            .unwrap();
        assert!(states.contains(&ProgramState::Complete));
    }

    #[test]
    fn build_output_size_is_bounded_by_signed_update_limit() {
        assert_eq!(validate_build_output_size(MAX_UPDATE_BYTES), Ok(()));
        assert_eq!(
            validate_build_output_size(MAX_UPDATE_BYTES + 1),
            Err(BuildPipelineError::OutputTooLarge)
        );
    }

    #[test]
    fn unsupported_artifact_is_rejected_before_destructive_begin() {
        let (_, release, keys, image) = setup("esp-01", true);
        let adapter = ArtifactRejectingAdapter::default();
        let programmer = TargetProgrammer::new(adapter, TargetLease::default());
        let result = programmer.flash(
            &release,
            &keys,
            1,
            &grants(),
            &BTreeSet::new(),
            &image,
            &AtomicBool::new(false),
            |_| {},
        );
        assert_eq!(result, Err(ProgramError::UnsupportedArtifact));
        assert_eq!(programmer.backend.begin_calls.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn rejects_wrong_observed_target_before_any_write() {
        let (p, release, keys, image) = setup("other-device", true);
        let result = p.flash(
            &release,
            &keys,
            1,
            &grants(),
            &BTreeSet::new(),
            &image,
            &AtomicBool::new(false),
            |_| {},
        );
        assert_eq!(result, Err(ProgramError::Update(UpdateError::WrongTarget)));
        assert!(p.backend.writes.lock().unwrap().is_empty());
    }

    #[test]
    fn software_reported_identity_is_refused_before_any_write() {
        let (mut p, release, keys, image) = setup("esp-01", true);
        p.backend.target.assurance = IdentityAssurance::SoftwareReported;
        let result = p.flash(
            &release,
            &keys,
            1,
            &grants(),
            &BTreeSet::new(),
            &image,
            &AtomicBool::new(false),
            |_| {},
        );
        assert_eq!(result, Err(ProgramError::Update(UpdateError::WeakIdentity)));
        assert!(p.backend.writes.lock().unwrap().is_empty());

        p.backend.target.assurance = IdentityAssurance::OperatorAttested;
        assert!(p
            .flash(
                &release,
                &keys,
                1,
                &grants(),
                &BTreeSet::new(),
                &image,
                &AtomicBool::new(false),
                |_| {},
            )
            .is_ok());
    }

    #[test]
    fn signed_method_must_match_adapter_before_any_write() {
        let (p, release, keys, image) = setup("esp-01", true);
        let mut payload = release.payload;
        payload.flash_method_id = Some("chip_off".into());
        // Re-sign so the method mismatch is about adapter dispatch, not signature integrity.
        let key = IdentityKeyPair::from_seed(&[7; 32]);
        let release = SignedUpdate::sign(payload, "publisher".into(), &key);
        assert_eq!(
            p.flash(
                &release,
                &keys,
                1,
                &grants(),
                &BTreeSet::new(),
                &image,
                &AtomicBool::new(false),
                |_| {}
            ),
            Err(ProgramError::WrongMethod)
        );
        assert!(p.backend.writes.lock().unwrap().is_empty());
    }

    #[test]
    fn target_lease_is_exclusive() {
        let (p, release, keys, image) = setup("esp-01", true);
        let _held = p.lease.acquire().unwrap();
        let result = p.flash(
            &release,
            &keys,
            1,
            &grants(),
            &BTreeSet::new(),
            &image,
            &AtomicBool::new(false),
            |_| {},
        );
        assert_eq!(result, Err(ProgramError::Busy));
        assert!(p.backend.writes.lock().unwrap().is_empty());
    }

    #[test]
    fn failed_begin_requires_recovery_from_zero() {
        let (mut p, release, keys, image) = setup("esp-01", true);
        p.backend.fail_begin = true;
        let mut states = Vec::new();
        let result = p.flash(
            &release,
            &keys,
            1,
            &grants(),
            &BTreeSet::new(),
            &image,
            &AtomicBool::new(false),
            |state| states.push(state),
        );
        assert!(matches!(result, Err(ProgramError::Backend(_))));
        assert!(states.contains(&ProgramState::RecoveryRequired { written: 0 }));
        assert!(p.backend.writes.lock().unwrap().is_empty());
    }

    #[test]
    fn interruption_after_first_chunk_requires_recovery() {
        let (p, release, keys, image) = setup("esp-01", true);
        let cancelled = AtomicBool::new(false);
        let mut states = Vec::new();
        let result = p.flash(
            &release,
            &keys,
            1,
            &grants(),
            &BTreeSet::new(),
            &image,
            &cancelled,
            |state| {
                if matches!(state, ProgramState::Transferring { written, .. } if written > 0) {
                    cancelled.store(true, Ordering::Release);
                }
                states.push(state);
            },
        );
        assert_eq!(result, Err(ProgramError::Cancelled));
        assert!(states.contains(&ProgramState::RecoveryRequired {
            written: PROGRAM_CHUNK_BYTES
        }));
        assert_eq!(p.backend.writes.lock().unwrap().len(), 1);
    }

    #[test]
    fn retry_reidentifies_target_and_rejects_a_different_device() {
        let (mut p, release, keys, image) = setup("esp-01", true);
        let cancelled = AtomicBool::new(false);
        let first = p.flash(
            &release,
            &keys,
            1,
            &grants(),
            &BTreeSet::new(),
            &image,
            &cancelled,
            |state| {
                if matches!(state, ProgramState::Transferring { written, .. } if written > 0) {
                    cancelled.store(true, Ordering::Release);
                }
            },
        );
        assert_eq!(first, Err(ProgramError::Cancelled));
        assert_eq!(p.backend.identify_calls.load(Ordering::SeqCst), 1);
        assert_eq!(p.backend.writes.lock().unwrap().len(), 1);

        // A retry is a new physical attempt: identify the target again before
        // any further write, and reject a device that replaced the original.
        p.backend.target.target_id = "replacement-device".into();
        let retry = p.flash(
            &release,
            &keys,
            1,
            &grants(),
            &BTreeSet::new(),
            &image,
            &AtomicBool::new(false),
            |_| {},
        );
        assert_eq!(retry, Err(ProgramError::Update(UpdateError::WrongTarget)));
        assert_eq!(p.backend.identify_calls.load(Ordering::SeqCst), 2);
        assert_eq!(p.backend.writes.lock().unwrap().len(), 1);
    }

    #[test]
    fn successful_transfer_reports_progress_and_readback_failure_requires_recovery() {
        let (p, release, keys, image) = setup("esp-01", true);
        let mut states = Vec::new();
        assert_eq!(
            p.flash(
                &release,
                &keys,
                1,
                &grants(),
                &BTreeSet::new(),
                &image,
                &AtomicBool::new(false),
                |s| states.push(s)
            ),
            Ok(())
        );
        assert!(states.contains(&ProgramState::Complete));
        assert_eq!(p.backend.writes.lock().unwrap().len(), 2);

        let (p, release, keys, image) = setup("esp-01", false);
        let mut states = Vec::new();
        assert!(matches!(
            p.flash(
                &release,
                &keys,
                1,
                &grants(),
                &BTreeSet::new(),
                &image,
                &AtomicBool::new(false),
                |s| states.push(s)
            ),
            Err(ProgramError::Backend(_))
        ));
        assert!(states.contains(&ProgramState::RecoveryRequired {
            written: image.len()
        }));
    }
}
