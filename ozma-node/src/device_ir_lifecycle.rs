//! Durable lifecycle for node-assigned Device IR releases.
//!
//! Assignments are independently signed by the deployment authority and bind
//! a release to one node, its publisher-signed update, grants and logical
//! resource allowlist. Physical bus/device access remains subject to BusState.
use std::{
    collections::{BTreeSet, HashMap},
    fs,
    fs::OpenOptions,
    io::Write,
    path::{Path, PathBuf},
};

use ozma_crypto::IdentityKeyPair;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::{
    buses::BusState,
    device_ir_distribution::{load_verified_device_ir, DeviceIrUpdateError, LoadDeviceIrError},
    device_registry::DeviceTrustPolicy,
    serial::SerialService,
};
use ozma_component::update_contract::SignedUpdate;
use ozma_component::{SignatureAlgorithm, SigningTrustStore};
use std::collections::BTreeMap;

const ASSIGNMENT_DOMAIN: &[u8] = b"ozma-device-ir-assignment-v1\0";
const MAX_ASSIGNMENT_BYTES: usize = 128 * 1024 * 1024;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AssignmentPayload {
    pub contract_version: u32,
    pub assignment_id: String,
    pub node_id: String,
    pub hardware: String,
    pub generation: u64,
    pub permissions: BTreeSet<String>,
    pub allowed_bindings: BTreeSet<String>,
    pub release: SignedUpdate,
    /// Hex encoded artifact bytes. The publisher signature also binds their digest and size.
    pub artifact_hex: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SignedAssignment {
    pub key_id: String,
    pub payload: AssignmentPayload,
    pub signature_hex: String,
}

impl SignedAssignment {
    /// Parse a bounded assignment envelope from the node's configured source.
    pub fn read(path: &Path) -> Result<Self, LifecycleError> {
        let metadata = fs::metadata(path)?;
        if metadata.len() > (MAX_ASSIGNMENT_BYTES as u64 * 2 + 1024 * 1024) {
            return Err(LifecycleError::InvalidAssignment);
        }
        let bytes = fs::read(path)?;
        if bytes.len() > MAX_ASSIGNMENT_BYTES * 2 + 1024 * 1024 {
            return Err(LifecycleError::InvalidAssignment);
        }
        Ok(serde_json::from_slice(&bytes)?)
    }
}

/// Parse the Ed25519 authority keys used by v1 release and assignment envelopes.
pub fn parse_authority_keys<'a>(
    entries: impl IntoIterator<Item = &'a str>,
) -> Result<HashMap<String, [u8; 32]>, String> {
    let mut keys = HashMap::new();
    for entry in entries {
        let (id, encoded) = entry.split_once('=').ok_or("expected KEY_ID=HEX")?;
        let id = id.trim();
        if !ozma_device_ir::is_valid_signer_key_id(id) {
            return Err("invalid authority key id".to_owned());
        }
        let encoded = encoded.trim();
        if encoded.len() != 64 {
            return Err(format!("authority key `{id}` must have 64 hex characters"));
        }
        let public = decode_hex(&encoded.to_ascii_lowercase())
            .and_then(|bytes| bytes.try_into().ok())
            .ok_or_else(|| format!("invalid authority key `{id}`"))?;
        if keys.insert(id.to_owned(), public).is_some() {
            return Err(format!("duplicate authority key `{id}`"));
        }
    }
    Ok(keys)
}

pub fn publisher_keys_from_env() -> Result<SigningTrustStore, String> {
    let entries = match std::env::var("OZMA_DEVICE_IR_PUBLISHER_KEYS") {
        Ok(entries) => entries,
        Err(std::env::VarError::NotPresent) => return Ok(SigningTrustStore::new()),
        Err(error) => return Err(error.to_string()),
    };
    let allow_legacy = matches!(
        std::env::var("OZMA_DEVICE_IR_ALLOW_LEGACY_V1").as_deref(),
        Ok("1") | Ok("true") | Ok("TRUE")
    );
    parse_publisher_keys(entries.split([',', ';']), allow_legacy)
}

/// Parse `KEY_ID=[algorithm:]HEX` publisher trust entries. The algorithm is
/// optional for legacy Ed25519 configuration; ML-DSA-65 keys must name it.
pub fn parse_publisher_keys<'a>(
    entries: impl IntoIterator<Item = &'a str>,
    allow_legacy_v1: bool,
) -> Result<SigningTrustStore, String> {
    let mut trust = SigningTrustStore::with_legacy_v1(allow_legacy_v1);
    for entry in entries {
        let entry = entry.trim();
        if entry.is_empty() {
            continue;
        }
        let (id, rest) = entry.split_once('=').ok_or("expected KEY_ID=HEX")?;
        let id = id.trim();
        if !ozma_device_ir::is_valid_signer_key_id(id) {
            return Err("invalid authority key id".to_owned());
        }
        let (algorithm, encoded) = match rest.trim().split_once(':') {
            Some(("ed25519", encoded)) => (SignatureAlgorithm::Ed25519, encoded),
            Some(("ml-dsa-65-v1", encoded)) => (SignatureAlgorithm::MlDsa65V1, encoded),
            Some((other, _)) => return Err(format!("unsupported signature algorithm '{other}'")),
            None => (SignatureAlgorithm::Ed25519, rest.trim()),
        };
        let expected = algorithm.public_key_len() * 2;
        if encoded.len() != expected {
            return Err(format!(
                "publisher key `{id}` must have {expected} hex characters for {algorithm}"
            ));
        }
        let key = decode_hex(encoded).ok_or_else(|| format!("invalid publisher key `{id}`"))?;
        if key.len() != algorithm.public_key_len() {
            return Err(format!("invalid publisher key `{id}`"));
        }
        trust
            .insert(id.to_owned(), algorithm, key)
            .map_err(|error| error.to_string())?;
    }
    Ok(trust)
}

impl SignedAssignment {
    pub fn sign(payload: AssignmentPayload, key_id: String, key: &IdentityKeyPair) -> Self {
        Self {
            signature_hex: sign_bytes(key, &assignment_message(&payload)),
            key_id,
            payload,
        }
    }
    pub fn verify(
        &self,
        keys: &HashMap<String, [u8; 32]>,
        node_id: &str,
        hardware: &str,
    ) -> Result<Vec<u8>, LifecycleError> {
        let p = &self.payload;
        let key = keys
            .get(&self.key_id)
            .ok_or(LifecycleError::AssignmentSignature)?;
        if p.contract_version != 1
            || !safe_contract_id(&p.assignment_id)
            || !safe_contract_id(&p.release.payload.release_id)
            || p.generation == 0
            || p.node_id != node_id
            || p.hardware != hardware
            || !IdentityKeyPair::verify(
                &assignment_message(p),
                &decode_sig(&self.signature_hex).ok_or(LifecycleError::AssignmentSignature)?,
                key,
            )
        {
            return Err(LifecycleError::AssignmentSignature);
        }
        if !p.permissions.contains("device_ir.activate")
            || !p
                .permissions
                .contains(&p.release.payload.required_permission)
        {
            return Err(LifecycleError::Permission);
        }
        if p.artifact_hex.len() > MAX_ASSIGNMENT_BYTES * 2 {
            return Err(LifecycleError::InvalidAssignment);
        }
        decode_hex(&p.artifact_hex).ok_or(LifecycleError::InvalidAssignment)
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct LifecycleState {
    pub desired_release: Option<String>,
    pub staged_release: Option<String>,
    pub active_release: Option<String>,
    pub last_known_good_release: Option<String>,
    pub generation: u64,
    /// Last failed desired activation/recovery, retained for operator status.
    #[serde(default)]
    pub last_error: Option<String>,
}

/// Current node trust, grant, and physical binding policy. Rebuild this from
/// provisioned configuration on every process start; it is deliberately not
/// persisted with an assignment.
pub struct DeviceIrLifecycleContext {
    pub assignment_keys: HashMap<String, [u8; 32]>,
    pub publisher_keys: SigningTrustStore,
    pub now: u64,
    pub node_id: String,
    pub hardware: String,
    pub operator_grants: BTreeSet<String>,
    pub revoked: BTreeSet<String>,
    pub backend_allowed_bindings: BTreeSet<String>,
    pub allowed_capabilities: BTreeSet<String>,
    /// ML-DSA-65 envelope policy for the artifact itself. This is separate
    /// from the Ed25519 publisher/assignment envelopes and fails closed.
    pub device_trust: DeviceTrustPolicy,
    pub buses: BusState,
    pub i2c: BTreeMap<String, u16>,
    pub spi: BTreeMap<String, String>,
    pub serial: BTreeMap<String, SerialService>,
}

pub struct ActivatedDeviceIrRuntime {
    pub runtime: crate::device_ir_runtime::DeviceIrRuntime,
    pub release_id: String,
    pub recovered_from_failure: bool,
}

impl DeviceIrLifecycleContext {
    fn construct_runtime(
        &self,
        assignment: &SignedAssignment,
        bytes: &[u8],
    ) -> Result<crate::device_ir_runtime::DeviceIrRuntime, LifecycleError> {
        let _ = assignment.verify(&self.assignment_keys, &self.node_id, &self.hardware)?;
        if !self.operator_grants.contains("device_ir.activate")
            || !self
                .operator_grants
                .contains(&assignment.payload.release.payload.required_permission)
        {
            return Err(LifecycleError::OperatorPermission);
        }
        if !assignment
            .payload
            .allowed_bindings
            .is_subset(&self.backend_allowed_bindings)
        {
            return Err(LifecycleError::BackendAllowlist);
        }
        Ok(load_verified_device_ir(
            &assignment.payload.release,
            &self.publisher_keys,
            self.now,
            &self.node_id,
            &self.hardware,
            &self.operator_grants,
            &self.revoked,
            &assignment.payload.allowed_bindings,
            &self.allowed_capabilities,
            &self.device_trust,
            bytes,
            self.buses.clone(),
            self.i2c.clone(),
            self.spi.clone(),
            self.serial.clone(),
        )?)
    }
}

#[derive(Debug, thiserror::Error)]
pub enum LifecycleError {
    #[error("assignment signature or node identity is invalid")]
    AssignmentSignature,
    #[error("assignment does not grant Device IR activation")]
    Permission,
    #[error("assignment encoding or bounds are invalid")]
    InvalidAssignment,
    #[error("operator activation grant is missing")]
    OperatorPermission,
    #[error("assignment generation is stale")]
    StaleGeneration,
    #[error("assignment resource binding is outside the backend allowlist")]
    BackendAllowlist,
    #[error(transparent)]
    Admission(#[from] DeviceIrUpdateError),
    #[error(transparent)]
    Load(#[from] LoadDeviceIrError),
    #[error(transparent)]
    Artifact(#[from] ozma_device_ir::ArtifactError),
    #[error("durable lifecycle store failed: {0}")]
    Io(#[from] std::io::Error),
    #[error("lifecycle state is malformed: {0}")]
    State(#[from] serde_json::Error),
    #[error("activation health check failed: {0}")]
    Activation(String),
    #[error("no recoverable bundle is recorded")]
    NoRecovery,
    #[error("lifecycle store root is not a private directory")]
    UnsafeStore,
}

/// Local durable store. `stage` admits through `load_verified_device_ir`
/// before writing bytes/state; `activate` commits only after the caller's
/// health check succeeds. A failed activation leaves the previous active/LKG.
pub struct DeviceIrLifecycleStore {
    root: PathBuf,
}

impl DeviceIrLifecycleStore {
    pub fn open(root: impl Into<PathBuf>) -> Result<Self, LifecycleError> {
        let root = root.into();
        if fs::symlink_metadata(&root).is_ok_and(|metadata| metadata.file_type().is_symlink()) {
            return Err(LifecycleError::UnsafeStore);
        }
        fs::create_dir_all(&root)?;
        let metadata = fs::symlink_metadata(&root)?;
        if !metadata.is_dir() || metadata.file_type().is_symlink() {
            return Err(LifecycleError::UnsafeStore);
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&root, fs::Permissions::from_mode(0o700))?;
        }
        let store = Self { root };
        let state = store.state()?;
        store.prune_unreferenced(&state)?;
        Ok(store)
    }
    pub fn state(&self) -> Result<LifecycleState, LifecycleError> {
        let p = self.root.join("state.json");
        let meta = match fs::symlink_metadata(&p) {
            Ok(meta) => meta,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Ok(LifecycleState::default())
            }
            Err(error) => return Err(error.into()),
        };
        if !meta.is_file() || meta.file_type().is_symlink() || meta.len() > 64 * 1024 {
            return Err(LifecycleError::UnsafeStore);
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&p, fs::Permissions::from_mode(0o600))?;
        }
        Ok(serde_json::from_slice(&fs::read(p)?)?)
    }
    pub fn record_failure(&self, message: &str) -> Result<(), LifecycleError> {
        let mut state = self.state()?;
        state.last_error = Some(message.chars().take(512).collect());
        self.write_state(&state)
    }
    #[allow(clippy::too_many_arguments)]
    pub fn stage(
        &self,
        assignment: &SignedAssignment,
        assignment_keys: &HashMap<String, [u8; 32]>,
        publisher_keys: &SigningTrustStore,
        now: u64,
        node_id: &str,
        hardware: &str,
        operator_grants: &BTreeSet<String>,
        revoked: &BTreeSet<String>,
        backend_allowed_bindings: &BTreeSet<String>,
        allowed_capabilities: &BTreeSet<String>,
        device_trust: &DeviceTrustPolicy,
        buses: BusState,
        i2c: BTreeMap<String, u16>,
        spi: BTreeMap<String, String>,
        serial: BTreeMap<String, SerialService>,
    ) -> Result<(), LifecycleError> {
        let bytes = assignment.verify(assignment_keys, node_id, hardware)?;
        if !operator_grants.contains("device_ir.assign")
            || !operator_grants.contains("device_ir.activate")
            || !operator_grants.contains(&assignment.payload.release.payload.required_permission)
        {
            return Err(LifecycleError::OperatorPermission);
        }
        let declared = &assignment.payload.allowed_bindings;
        if !declared.is_subset(backend_allowed_bindings) {
            return Err(LifecycleError::BackendAllowlist);
        }
        let runtime = load_verified_device_ir(
            &assignment.payload.release,
            publisher_keys,
            now,
            node_id,
            hardware,
            operator_grants,
            revoked,
            declared,
            allowed_capabilities,
            device_trust,
            &bytes,
            buses,
            i2c,
            spi,
            serial,
        )?;
        let _ = runtime; // successful construction is part of the admission boundary.
        let mut state = self.state()?;
        if assignment.payload.generation <= state.generation {
            return Err(LifecycleError::StaleGeneration);
        }
        let id = assignment.payload.release.payload.release_id.clone();
        self.atomic_write(&self.bundle_path(&id), &bytes)?;
        self.atomic_write(&self.assignment_path(&id), &serde_json::to_vec(assignment)?)?;
        state.desired_release = Some(id.clone());
        state.staged_release = Some(id);
        state.generation = assignment.payload.generation;
        self.write_state(&state)
    }
    /// Reverify the staged bytes against current authority and backend policy,
    /// initialize the constructed runtime, then promote only after health passes.
    pub fn activate_verified<F>(
        &self,
        context: &DeviceIrLifecycleContext,
        mut health_check: F,
    ) -> Result<ActivatedDeviceIrRuntime, LifecycleError>
    where
        F: FnMut(
            &crate::device_ir_runtime::DeviceIrRuntime,
            &SignedAssignment,
        ) -> Result<(), String>,
    {
        let mut state = self.state()?;
        let id = state
            .staged_release
            .clone()
            .ok_or(LifecycleError::NoRecovery)?;
        let (bytes, assignment) = self.read_candidate(&id)?;
        let runtime = context.construct_runtime(&assignment, &bytes)?;
        runtime
            .initialize()
            .map_err(|e| LifecycleError::Activation(format!("runtime initialization: {e}")))?;
        if let Err(failure) = health_check(&runtime, &assignment) {
            state.staged_release = None;
            state.last_error = Some(failure.chars().take(512).collect());
            self.write_state(&state)?;
            let prior = state
                .active_release
                .clone()
                .or(state.last_known_good_release.clone());
            if let Some(prior) = prior {
                let (prior_bytes, prior_assignment) = self.read_candidate(&prior)?;
                let prior_runtime = context.construct_runtime(&prior_assignment, &prior_bytes)?;
                prior_runtime.initialize().map_err(|e| LifecycleError::Activation(format!("new release failed ({failure}); last-known-good initialization failed ({e})")))?;
                health_check(&prior_runtime, &prior_assignment).map_err(|e| {
                    LifecycleError::Activation(format!(
                        "new release failed ({failure}); last-known-good health failed ({e})"
                    ))
                })?;
                state.active_release = Some(prior.clone());
                self.write_state(&state)?;
                return Ok(ActivatedDeviceIrRuntime {
                    runtime: prior_runtime,
                    release_id: prior,
                    recovered_from_failure: true,
                });
            }
            return Err(LifecycleError::Activation(failure));
        }
        if let Some(previous) = state.active_release.clone() {
            state.last_known_good_release = Some(previous);
        } else if state.last_known_good_release.is_none() {
            state.last_known_good_release = Some(id.clone());
        }
        state.active_release = Some(id.clone());
        state.staged_release = None;
        state.last_error = None;
        self.write_state(&state)?;
        Ok(ActivatedDeviceIrRuntime {
            runtime,
            release_id: id,
            recovered_from_failure: false,
        })
    }

    /// Startup recovery prefers pending desired, otherwise active. It only
    /// falls back to LKG after the active candidate fails current verification
    /// or runtime health. This avoids rolling back on ordinary restarts.
    pub fn recover_verified<F>(
        &self,
        context: &DeviceIrLifecycleContext,
        mut health_check: F,
    ) -> Result<ActivatedDeviceIrRuntime, LifecycleError>
    where
        F: FnMut(
            &crate::device_ir_runtime::DeviceIrRuntime,
            &SignedAssignment,
        ) -> Result<(), String>,
    {
        let mut state = self.state()?;
        let candidate = state
            .staged_release
            .clone()
            .or(state.active_release.clone())
            .or(state.last_known_good_release.clone())
            .ok_or(LifecycleError::NoRecovery)?;
        let candidate_result = self.activate_candidate(context, &candidate, &mut health_check);
        let failed = match candidate_result {
            Ok(runtime) => {
                if state.staged_release.as_deref() == Some(&candidate) {
                    if let Some(previous) = state.active_release.clone() {
                        state.last_known_good_release = Some(previous);
                    } else if state.last_known_good_release.is_none() {
                        state.last_known_good_release = Some(candidate.clone());
                    }
                    state.staged_release = None;
                }
                state.active_release = Some(candidate.clone());
                self.write_state(&state)?;
                return Ok(ActivatedDeviceIrRuntime {
                    runtime,
                    release_id: candidate,
                    recovered_from_failure: false,
                });
            }
            Err(error) => error,
        };
        state.last_error = Some(failed.to_string().chars().take(512).collect());
        if state.staged_release.as_deref() == Some(&candidate) {
            state.staged_release = None;
        }
        let fallback = state
            .last_known_good_release
            .clone()
            .filter(|id| id != &candidate)
            .or_else(|| state.active_release.clone().filter(|id| id != &candidate))
            .ok_or(LifecycleError::Activation(failed.to_string()))?;
        self.write_state(&state)?;
        let runtime = self.activate_candidate(context, &fallback, &mut health_check)?;
        state.active_release = Some(fallback.clone());
        state.last_error = Some(failed.to_string().chars().take(512).collect());
        self.write_state(&state)?;
        Ok(ActivatedDeviceIrRuntime {
            runtime,
            release_id: fallback,
            recovered_from_failure: true,
        })
    }

    /// Return the active artifact only after rechecking its stored assignment,
    /// publisher release, node identity, permissions, and current allowlists.
    pub fn active_artifact(
        &self,
        context: &DeviceIrLifecycleContext,
    ) -> Result<ozma_device_ir::CompiledArtifact, LifecycleError> {
        let state = self.state()?;
        let id = state.active_release.ok_or(LifecycleError::NoRecovery)?;
        let (bytes, assignment) = self.read_candidate(&id)?;
        context.construct_runtime(&assignment, &bytes)?;
        Ok(ozma_device_ir::decode_artifact(&bytes)?)
    }

    /// Read bundle metadata for constructing physical map arguments. The
    /// returned artifact is untrusted and must never be activated or exposed;
    /// startup must follow with `recover_verified` before using it.
    pub fn recovery_metadata_artifact(
        &self,
    ) -> Result<ozma_device_ir::CompiledArtifact, LifecycleError> {
        let state = self.state()?;
        let mut last_error = None;
        for id in [state.active_release, state.last_known_good_release]
            .into_iter()
            .flatten()
        {
            match self
                .read_candidate(&id)
                .and_then(|(bytes, _)| Ok(ozma_device_ir::decode_artifact(&bytes)?))
            {
                Ok(artifact) => return Ok(artifact),
                Err(error) => last_error = Some(error),
            }
        }
        Err(last_error.unwrap_or(LifecycleError::NoRecovery))
    }

    fn activate_candidate<F>(
        &self,
        context: &DeviceIrLifecycleContext,
        id: &str,
        health: &mut F,
    ) -> Result<crate::device_ir_runtime::DeviceIrRuntime, LifecycleError>
    where
        F: FnMut(
            &crate::device_ir_runtime::DeviceIrRuntime,
            &SignedAssignment,
        ) -> Result<(), String>,
    {
        let (bytes, assignment) = self.read_candidate(id)?;
        let runtime = context.construct_runtime(&assignment, &bytes)?;
        runtime
            .initialize()
            .map_err(|e| LifecycleError::Activation(format!("runtime initialization: {e}")))?;
        health(&runtime, &assignment).map_err(LifecycleError::Activation)?;
        Ok(runtime)
    }
    fn read_candidate(&self, id: &str) -> Result<(Vec<u8>, SignedAssignment), LifecycleError> {
        let bundle_path = self.bundle_path(id);
        let bundle_meta = fs::symlink_metadata(&bundle_path)?;
        if !bundle_meta.is_file()
            || bundle_meta.file_type().is_symlink()
            || bundle_meta.len() > MAX_ASSIGNMENT_BYTES as u64
        {
            return Err(LifecycleError::InvalidAssignment);
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&bundle_path, fs::Permissions::from_mode(0o600))?;
        }
        let bytes = fs::read(bundle_path)?;
        let assignment_path = self.assignment_path(id);
        let assignment_meta = fs::symlink_metadata(&assignment_path)?;
        if !assignment_meta.is_file() || assignment_meta.file_type().is_symlink() {
            return Err(LifecycleError::InvalidAssignment);
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&assignment_path, fs::Permissions::from_mode(0o600))?;
        }
        let assignment = SignedAssignment::read(&assignment_path)?;
        Ok((bytes, assignment))
    }
    fn bundle_path(&self, id: &str) -> PathBuf {
        self.root.join(format!("bundle-{}.bin", safe_id(id)))
    }
    fn assignment_path(&self, id: &str) -> PathBuf {
        self.root.join(format!("assignment-{}.json", safe_id(id)))
    }
    fn write_state(&self, s: &LifecycleState) -> Result<(), LifecycleError> {
        self.atomic_write(&self.root.join("state.json"), &serde_json::to_vec(s)?)?;
        self.prune_unreferenced(s)
    }
    fn prune_unreferenced(&self, state: &LifecycleState) -> Result<(), LifecycleError> {
        let referenced: BTreeSet<_> = [
            state.desired_release.as_deref(),
            state.staged_release.as_deref(),
            state.active_release.as_deref(),
            state.last_known_good_release.as_deref(),
        ]
        .into_iter()
        .flatten()
        .map(safe_id)
        .collect();
        for entry in fs::read_dir(&self.root)? {
            let entry = entry?;
            let name = entry.file_name();
            let Some(name) = name.to_str() else {
                continue;
            };
            let is_bundle = name.starts_with("bundle-") && name.ends_with(".bin");
            let is_assignment = name.starts_with("assignment-") && name.ends_with(".json");
            if is_bundle || is_assignment {
                let hash = name
                    .strip_prefix("bundle-")
                    .or_else(|| name.strip_prefix("assignment-"))
                    .unwrap_or("")
                    .trim_end_matches(".bin")
                    .trim_end_matches(".json");
                if !referenced.contains(hash) {
                    fs::remove_file(entry.path())?;
                }
            }
        }
        Ok(())
    }
    fn atomic_write(&self, path: &Path, bytes: &[u8]) -> Result<(), LifecycleError> {
        static NEXT_TEMP: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let mut created = None;
        for _ in 0..16 {
            let serial = NEXT_TEMP.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let temp = self
                .root
                .join(format!(".lifecycle-{}-{serial}.tmp", std::process::id()));
            let mut options = OpenOptions::new();
            options.write(true).create_new(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                options.mode(0o600);
            }
            match options.open(&temp) {
                Ok(file) => {
                    created = Some((temp, file));
                    break;
                }
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(e.into()),
            }
        }
        let (tmp, mut file) = created.ok_or_else(|| {
            std::io::Error::new(
                std::io::ErrorKind::AlreadyExists,
                "could not allocate lifecycle temp file",
            )
        })?;
        let result = (|| -> Result<(), std::io::Error> {
            file.write_all(bytes)?;
            file.sync_all()?;
            fs::rename(&tmp, path)?;
            let parent = path.parent().unwrap_or(&self.root);
            fs::File::open(parent)?.sync_all()?;
            Ok(())
        })();
        if result.is_err() {
            let _ = fs::remove_file(&tmp);
        }
        result?;
        Ok(())
    }
}

fn safe_id(id: &str) -> String {
    Sha256::digest(id.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}
fn safe_contract_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._:-".contains(&b))
}
fn assignment_message(p: &AssignmentPayload) -> Vec<u8> {
    [
        ASSIGNMENT_DOMAIN,
        serde_json::to_vec(&serde_json::to_value(p).expect("assignment serializes"))
            .expect("canonical value serializes")
            .as_slice(),
    ]
    .concat()
}
fn sign_bytes(key: &IdentityKeyPair, bytes: &[u8]) -> String {
    key.sign(bytes).iter().map(|b| format!("{b:02x}")).collect()
}
fn decode_sig(s: &str) -> Option<[u8; 64]> {
    let v = decode_hex(s)?;
    v.try_into().ok()
}
fn decode_hex(s: &str) -> Option<Vec<u8>> {
    if !s.len().is_multiple_of(2) {
        return None;
    }
    s.as_bytes()
        .as_chunks::<2>()
        .0
        .iter()
        .map(|c| Some((digit(c[0])? << 4) | digit(c[1])?))
        .collect()
}
fn digit(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ozma_component::update_contract::{ArtifactType, UpdatePayload};
    use ozma_device_ir::{compile, DeviceSpec, DEVICE_RUNTIME_ABI};
    use tempfile::tempdir;

    fn development_policy() -> DeviceTrustPolicy {
        DeviceTrustPolicy {
            require_signature: false,
            ..DeviceTrustPolicy::default()
        }
    }

    fn bundle(binding: &str) -> Vec<u8> {
        let spec: DeviceSpec = serde_json::from_value(serde_json::json!({
            "ir_version":1,"id":"lifecycle-test","name":"test","provenance":{"source":"test"},
            "buses":[{"id":binding,"kind":"i2c","address":64}],
            "program":{"init":[],"sample":[],"controls":{"noop":[]}},"outputs":[]
        }))
        .unwrap();
        compile(&spec).unwrap()
    }
    fn assignment(
        generation: u64,
        binding: &str,
    ) -> (
        SignedAssignment,
        HashMap<String, [u8; 32]>,
        SigningTrustStore,
    ) {
        let pubkey = IdentityKeyPair::from_seed(&[61; 32]);
        let assigner = IdentityKeyPair::from_seed(&[62; 32]);
        let bytes = bundle(binding);
        let digest = format!("{:x}", Sha256::digest(&bytes));
        let release = SignedUpdate::sign(
            UpdatePayload {
                contract_version: 1,
                release_id: format!("ir-{generation}"),
                operation: "device_ir_activate".into(),
                flash_method_id: None,
                artifact_type: ArtifactType::DeviceIrBundle,
                target_id: "node-1".into(),
                compatible_hardware: vec!["board-r1".into()],
                artifact_size: bytes.len() as u64,
                sha256: digest,
                expires_at: 100,
                required_permission: "device_ir.activate".into(),
                runtime_abi: Some(DEVICE_RUNTIME_ABI),
                capabilities: BTreeSet::new(),
                resource_bindings: BTreeSet::from([binding.into()]),
                signature_algorithm: None,
            },
            "publisher".into(),
            &pubkey,
        );
        let payload = AssignmentPayload {
            contract_version: 1,
            assignment_id: format!("assignment-{generation}"),
            node_id: "node-1".into(),
            hardware: "board-r1".into(),
            generation,
            permissions: BTreeSet::from(["device_ir.activate".into()]),
            allowed_bindings: BTreeSet::from([binding.into()]),
            release,
            artifact_hex: bytes.iter().map(|b| format!("{b:02x}")).collect(),
        };
        (
            SignedAssignment::sign(payload, "authority".into(), &assigner),
            HashMap::from([("authority".into(), assigner.public_key())]),
            {
                let mut trust = SigningTrustStore::new();
                trust
                    .insert_ed25519("publisher", pubkey.public_key())
                    .unwrap();
                trust
            },
        )
    }
    fn stage(
        store: &DeviceIrLifecycleStore,
        a: &SignedAssignment,
        ak: &HashMap<String, [u8; 32]>,
        pk: &SigningTrustStore,
        allowed: &BTreeSet<String>,
    ) -> Result<(), LifecycleError> {
        stage_with_grants(
            store,
            a,
            ak,
            pk,
            allowed,
            &BTreeSet::from(["device_ir.assign".into(), "device_ir.activate".into()]),
        )
    }
    fn stage_with_grants(
        store: &DeviceIrLifecycleStore,
        a: &SignedAssignment,
        ak: &HashMap<String, [u8; 32]>,
        pk: &SigningTrustStore,
        allowed: &BTreeSet<String>,
        grants: &BTreeSet<String>,
    ) -> Result<(), LifecycleError> {
        store.stage(
            a,
            ak,
            pk,
            1,
            "node-1",
            "board-r1",
            grants,
            &BTreeSet::new(),
            allowed,
            &BTreeSet::new(),
            &development_policy(),
            BusState::default(),
            BTreeMap::new(),
            BTreeMap::new(),
            BTreeMap::<String, SerialService>::new(),
        )
    }

    #[test]
    fn assignment_requires_its_own_operator_grant_before_staging() {
        let dir = tempdir().unwrap();
        let store = DeviceIrLifecycleStore::open(dir.path()).unwrap();
        let (assignment, assignment_keys, publisher_keys) = assignment(1, "bus-a");
        let result = stage_with_grants(
            &store,
            &assignment,
            &assignment_keys,
            &publisher_keys,
            &BTreeSet::from(["bus-a".into()]),
            &BTreeSet::from(["device_ir.activate".into()]),
        );
        assert!(matches!(result, Err(LifecycleError::OperatorPermission)));
        assert_eq!(store.state().unwrap(), LifecycleState::default());
    }
    #[test]
    fn unsigned_assignment_is_rejected_by_the_default_trust_policy() {
        let dir = tempdir().unwrap();
        let store = DeviceIrLifecycleStore::open(dir.path()).unwrap();
        let (assignment, assignment_keys, publisher_keys) = assignment(1, "bus-a");
        let result = store.stage(
            &assignment,
            &assignment_keys,
            &publisher_keys,
            1,
            "node-1",
            "board-r1",
            &BTreeSet::from(["device_ir.assign".into(), "device_ir.activate".into()]),
            &BTreeSet::new(),
            &BTreeSet::from(["bus-a".into()]),
            &BTreeSet::new(),
            &DeviceTrustPolicy::default(),
            BusState::default(),
            BTreeMap::new(),
            BTreeMap::new(),
            BTreeMap::<String, SerialService>::new(),
        );
        assert!(matches!(
            result,
            Err(LifecycleError::Load(LoadDeviceIrError::Admission(
                DeviceIrUpdateError::Artifact(ozma_device_ir::ArtifactError::MissingSignature)
            )))
        ));
        assert_eq!(store.state().unwrap(), LifecycleState::default());
    }

    fn context(
        ak: &HashMap<String, [u8; 32]>,
        pk: &SigningTrustStore,
        allowed: &[&str],
    ) -> DeviceIrLifecycleContext {
        DeviceIrLifecycleContext {
            assignment_keys: ak.clone(),
            publisher_keys: pk.clone(),
            now: 1,
            node_id: "node-1".into(),
            hardware: "board-r1".into(),
            operator_grants: BTreeSet::from(["device_ir.activate".into()]),
            revoked: BTreeSet::new(),
            backend_allowed_bindings: allowed.iter().map(|v| (*v).into()).collect(),
            allowed_capabilities: BTreeSet::new(),
            device_trust: development_policy(),
            buses: BusState::default(),
            i2c: BTreeMap::new(),
            spi: BTreeMap::new(),
            serial: BTreeMap::new(),
        }
    }
    #[test]
    fn interrupted_staging_is_recovered_after_reopen() {
        let dir = tempdir().unwrap();
        let store = DeviceIrLifecycleStore::open(dir.path()).unwrap();
        let (old, ak, pk) = assignment(1, "bus-a");
        stage(&store, &old, &ak, &pk, &BTreeSet::from(["bus-a".into()])).unwrap();
        store
            .activate_verified(&context(&ak, &pk, &["bus-a"]), |_, _| Ok(()))
            .unwrap();
        let (new, ak, pk) = assignment(2, "bus-b");
        stage(&store, &new, &ak, &pk, &BTreeSet::from(["bus-b".into()])).unwrap();
        drop(store);
        let reopened = DeviceIrLifecycleStore::open(dir.path()).unwrap();
        let mut recovered = None;
        reopened
            .recover_verified(&context(&ak, &pk, &["bus-a", "bus-b"]), |_, a| {
                recovered = Some(a.payload.release.payload.release_id.clone());
                Ok(())
            })
            .unwrap();
        assert_eq!(recovered.as_deref(), Some("ir-2"));
        assert_eq!(
            reopened.state().unwrap().active_release.as_deref(),
            Some("ir-2")
        );
    }
    #[test]
    fn failed_activation_keeps_and_recovers_last_known_good() {
        let dir = tempdir().unwrap();
        let store = DeviceIrLifecycleStore::open(dir.path()).unwrap();
        let (old, ak, pk) = assignment(1, "bus-a");
        stage(&store, &old, &ak, &pk, &BTreeSet::from(["bus-a".into()])).unwrap();
        store
            .activate_verified(&context(&ak, &pk, &["bus-a"]), |_, _| Ok(()))
            .unwrap();
        let (new, ak, pk) = assignment(2, "bus-b");
        stage(&store, &new, &ak, &pk, &BTreeSet::from(["bus-b".into()])).unwrap();
        let activated = store
            .activate_verified(&context(&ak, &pk, &["bus-a", "bus-b"]), |_, a| {
                if a.payload.release.payload.release_id == "ir-2" {
                    Err("health timeout".into())
                } else {
                    Ok(())
                }
            })
            .unwrap();
        assert!(activated.recovered_from_failure);
        assert_eq!(activated.release_id, "ir-1");
        assert_eq!(
            store.state().unwrap().active_release.as_deref(),
            Some("ir-1")
        );
        drop(store);
        let reopened = DeviceIrLifecycleStore::open(dir.path()).unwrap();
        let mut recovered = None;
        reopened
            .recover_verified(&context(&ak, &pk, &["bus-a"]), |_, a| {
                recovered = Some(a.payload.release.payload.release_id.clone());
                Ok(())
            })
            .unwrap();
        assert_eq!(recovered.as_deref(), Some("ir-1"));
    }

    #[test]
    fn restart_falls_back_from_unhealthy_active_to_lkg() {
        let dir = tempdir().unwrap();
        let store = DeviceIrLifecycleStore::open(dir.path()).unwrap();
        let (old, ak, pk) = assignment(1, "bus-a");
        stage(&store, &old, &ak, &pk, &BTreeSet::from(["bus-a".into()])).unwrap();
        store
            .activate_verified(&context(&ak, &pk, &["bus-a", "bus-b"]), |_, _| Ok(()))
            .unwrap();
        let (new, ak, pk) = assignment(2, "bus-b");
        stage(&store, &new, &ak, &pk, &BTreeSet::from(["bus-b".into()])).unwrap();
        store
            .activate_verified(&context(&ak, &pk, &["bus-a", "bus-b"]), |_, _| Ok(()))
            .unwrap();
        drop(store);
        let reopened = DeviceIrLifecycleStore::open(dir.path()).unwrap();
        let runtime = reopened
            .recover_verified(&context(&ak, &pk, &["bus-a", "bus-b"]), |_, a| {
                if a.payload.release.payload.release_id == "ir-2" {
                    Err("health check failed after restart".into())
                } else {
                    Ok(())
                }
            })
            .unwrap();
        assert!(runtime.recovered_from_failure);
        assert_eq!(runtime.release_id, "ir-1");
        assert_eq!(
            reopened.state().unwrap().active_release.as_deref(),
            Some("ir-1")
        );
        assert!(reopened.state().unwrap().last_error.is_some());
    }
    #[test]
    fn assignment_signature_and_backend_allowlists_are_mandatory() {
        let dir = tempdir().unwrap();
        let store = DeviceIrLifecycleStore::open(dir.path()).unwrap();
        let (mut a, ak, pk) = assignment(1, "bus-a");
        a.signature_hex.replace_range(..2, "00");
        assert!(matches!(
            stage(&store, &a, &ak, &pk, &BTreeSet::from(["bus-a".into()])),
            Err(LifecycleError::AssignmentSignature)
        ));
        let (a, ak, pk) = assignment(1, "bus-a");
        assert!(matches!(
            stage(&store, &a, &ak, &pk, &BTreeSet::from(["bus-b".into()])),
            Err(LifecycleError::BackendAllowlist)
        ));
    }
    #[test]
    fn old_and_new_revisions_each_obey_runtime_binding_allowlists() {
        let dir = tempdir().unwrap();
        let store = DeviceIrLifecycleStore::open(dir.path()).unwrap();
        let (old, ak, pk) = assignment(1, "bus-a");
        stage(&store, &old, &ak, &pk, &BTreeSet::from(["bus-a".into()])).unwrap();
        store
            .activate_verified(&context(&ak, &pk, &["bus-a"]), |_, _| Ok(()))
            .unwrap();
        let (new, ak, pk) = assignment(2, "bus-b");
        stage(&store, &new, &ak, &pk, &BTreeSet::from(["bus-b".into()])).unwrap();
        let (bad, ak, pk) = assignment(3, "bus-c");
        assert!(matches!(
            stage(
                &store,
                &bad,
                &ak,
                &pk,
                &BTreeSet::from(["bus-a".into(), "bus-b".into()])
            ),
            Err(LifecycleError::BackendAllowlist)
        ));
        assert_eq!(
            store.state().unwrap().active_release.as_deref(),
            Some("ir-1")
        );
    }

    #[test]
    fn publisher_signature_abi_binding_and_capability_failures_never_stage() {
        let dir = tempdir().unwrap();
        let store = DeviceIrLifecycleStore::open(dir.path()).unwrap();
        let (mut a, ak, pk) = assignment(1, "bus-a");
        a.payload.release.signature_hex = "invalid-signature".into();
        a = SignedAssignment::sign(
            a.payload,
            "authority".into(),
            &IdentityKeyPair::from_seed(&[62; 32]),
        );
        assert!(matches!(
            stage(&store, &a, &ak, &pk, &BTreeSet::from(["bus-a".into()])),
            Err(LifecycleError::Load(LoadDeviceIrError::Admission(
                DeviceIrUpdateError::Envelope(_)
            )))
        ));

        let (mut a, ak, pk) = assignment(1, "bus-a");
        a.payload.release.payload.runtime_abi = Some(DEVICE_RUNTIME_ABI + 1);
        a.payload.release = SignedUpdate::sign(
            a.payload.release.payload,
            "publisher".into(),
            &IdentityKeyPair::from_seed(&[61; 32]),
        );
        a = SignedAssignment::sign(
            a.payload,
            "authority".into(),
            &IdentityKeyPair::from_seed(&[62; 32]),
        );
        assert!(matches!(
            stage(&store, &a, &ak, &pk, &BTreeSet::from(["bus-a".into()])),
            Err(LifecycleError::Load(LoadDeviceIrError::Admission(
                DeviceIrUpdateError::Envelope(_)
            )))
        ));

        let (mut a, ak, pk) = assignment(1, "bus-a");
        a.payload.release.payload.resource_bindings = BTreeSet::from(["bus-b".into()]);
        a.payload.release = SignedUpdate::sign(
            a.payload.release.payload,
            "publisher".into(),
            &IdentityKeyPair::from_seed(&[61; 32]),
        );
        a = SignedAssignment::sign(
            a.payload,
            "authority".into(),
            &IdentityKeyPair::from_seed(&[62; 32]),
        );
        assert!(matches!(
            stage(&store, &a, &ak, &pk, &BTreeSet::from(["bus-a".into()])),
            Err(LifecycleError::Load(LoadDeviceIrError::Admission(
                DeviceIrUpdateError::BindingMetadataMismatch
            )))
        ));

        let (mut a, ak, pk) = assignment(1, "bus-a");
        a.payload
            .release
            .payload
            .capabilities
            .insert("gpio.write".into());
        a.payload.release = SignedUpdate::sign(
            a.payload.release.payload,
            "publisher".into(),
            &IdentityKeyPair::from_seed(&[61; 32]),
        );
        a = SignedAssignment::sign(
            a.payload,
            "authority".into(),
            &IdentityKeyPair::from_seed(&[62; 32]),
        );
        assert!(matches!(
            stage(&store, &a, &ak, &pk, &BTreeSet::from(["bus-a".into()])),
            Err(LifecycleError::Load(LoadDeviceIrError::Admission(
                DeviceIrUpdateError::CapabilityExpansion
            )))
        ));
        assert_eq!(store.state().unwrap(), LifecycleState::default());
    }

    #[test]
    fn startup_recovery_keeps_healthy_active_and_rejects_tampered_storage() {
        let dir = tempdir().unwrap();
        let store = DeviceIrLifecycleStore::open(dir.path()).unwrap();
        let (a, ak, pk) = assignment(1, "bus-a");
        stage(&store, &a, &ak, &pk, &BTreeSet::from(["bus-a".into()])).unwrap();
        let ctx = context(&ak, &pk, &["bus-a"]);
        store.activate_verified(&ctx, |_, _| Ok(())).unwrap();
        let mut seen = None;
        store
            .recover_verified(&ctx, |_, a| {
                seen = Some(a.payload.release.payload.release_id.clone());
                Ok(())
            })
            .unwrap();
        assert_eq!(seen.as_deref(), Some("ir-1"));
        let state = store.state().unwrap();
        fs::write(store.bundle_path("ir-1"), b"tampered").unwrap();
        assert!(store.recover_verified(&ctx, |_, _| Ok(())).is_err());
        assert_eq!(store.state().unwrap().active_release, state.active_release);
    }

    #[test]
    fn recovery_rechecks_stored_assignment_signature_and_directory_errors_surface() {
        let dir = tempdir().unwrap();
        let store = DeviceIrLifecycleStore::open(dir.path()).unwrap();
        let (a, ak, pk) = assignment(1, "bus-a");
        stage(&store, &a, &ak, &pk, &BTreeSet::from(["bus-a".into()])).unwrap();
        let ctx = context(&ak, &pk, &["bus-a"]);
        store.activate_verified(&ctx, |_, _| Ok(())).unwrap();
        let path = store.assignment_path("ir-1");
        let mut persisted: SignedAssignment =
            serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        persisted.payload.node_id = "other-node".into();
        fs::write(path, serde_json::to_vec(&persisted).unwrap()).unwrap();
        assert!(matches!(
            store.recover_verified(&ctx, |_, _| Ok(())),
            Err(LifecycleError::Activation(_))
        ));

        let file = dir.path().join("not-a-directory");
        fs::write(&file, b"x").unwrap();
        assert!(matches!(
            DeviceIrLifecycleStore::open(file),
            Err(LifecycleError::Io(_))
        ));
    }

    #[test]
    fn pruning_keeps_active_and_last_known_good_only() {
        let dir = tempdir().unwrap();
        let store = DeviceIrLifecycleStore::open(dir.path()).unwrap();
        let (a, ak, pk) = assignment(1, "bus-a");
        stage(&store, &a, &ak, &pk, &BTreeSet::from(["bus-a".into()])).unwrap();
        store
            .activate_verified(&context(&ak, &pk, &["bus-a"]), |_, _| Ok(()))
            .unwrap();
        for (generation, binding) in [(2, "bus-b"), (3, "bus-c")] {
            let (a, ak, pk) = assignment(generation, binding);
            stage(&store, &a, &ak, &pk, &BTreeSet::from([binding.into()])).unwrap();
            store
                .activate_verified(&context(&ak, &pk, &["bus-a", "bus-b", "bus-c"]), |_, _| {
                    Ok(())
                })
                .unwrap();
        }
        let names: Vec<_> = fs::read_dir(dir.path())
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            names
                .iter()
                .filter(|name| name.starts_with("bundle-"))
                .count(),
            2
        );
        assert_eq!(
            names
                .iter()
                .filter(|name| name.starts_with("assignment-"))
                .count(),
            2
        );
        let state = store.state().unwrap();
        assert_eq!(state.active_release.as_deref(), Some("ir-3"));
        assert_eq!(state.last_known_good_release.as_deref(), Some("ir-2"));
        assert_eq!(state.desired_release.as_deref(), Some("ir-3"));
    }

    #[test]
    fn opening_after_interrupted_precommit_stage_prunes_orphan_files() {
        let dir = tempdir().unwrap();
        let (a, _, _) = assignment(9, "bus-a");
        let id = &a.payload.release.payload.release_id;
        let hash = safe_id(id);
        fs::write(dir.path().join(format!("bundle-{hash}.bin")), b"orphan").unwrap();
        fs::write(
            dir.path().join(format!("assignment-{hash}.json")),
            serde_json::to_vec(&a).unwrap(),
        )
        .unwrap();
        let store = DeviceIrLifecycleStore::open(dir.path()).unwrap();
        assert_eq!(store.state().unwrap(), LifecycleState::default());
        assert!(!store.bundle_path(id).exists());
        assert!(!store.assignment_path(id).exists());
    }

    #[cfg(unix)]
    #[test]
    fn store_and_persisted_files_use_private_permissions() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempdir().unwrap();
        let store = DeviceIrLifecycleStore::open(dir.path().join("state")).unwrap();
        let (a, ak, pk) = assignment(1, "bus-a");
        stage(&store, &a, &ak, &pk, &BTreeSet::from(["bus-a".into()])).unwrap();
        let root_mode = fs::metadata(&store.root).unwrap().permissions().mode() & 0o777;
        assert_eq!(root_mode, 0o700);
        for entry in fs::read_dir(&store.root).unwrap() {
            let name = entry.unwrap().file_name().to_string_lossy().into_owned();
            if name == "state.json"
                || name.starts_with("bundle-")
                || name.starts_with("assignment-")
            {
                assert_eq!(
                    fs::metadata(store.root.join(name))
                        .unwrap()
                        .permissions()
                        .mode()
                        & 0o777,
                    0o600
                );
            }
        }
    }
}
