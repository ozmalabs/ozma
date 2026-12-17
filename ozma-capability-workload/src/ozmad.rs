//! Candidate controller adapter for Ozmad's versioned O1 control surface.
//!
//! This adapter is intentionally separate from [`supervisor::Supervisor`]:
//! the current supervisor still owns native PID and signal operations. It
//! implements the shared `WorkloadBackend` lifecycle contract, while Ozmad
//! remains responsible for spawning, launch delivery, containment and fencing.
//! The O1 service is not installed in production yet.

use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
#[cfg(target_os = "linux")]
use std::os::fd::AsRawFd;
use std::os::unix::fs::{FileTypeExt, MetadataExt, OpenOptionsExt};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::time::Duration;

use ozma_capability::workload::{
    BackendCapabilities, DesiredPhase, EnforcementLevel, FailureCode, LaunchSecret, ObservedPhase,
    WorkloadBackend, WorkloadCapability, WorkloadDesired, WorkloadError, WorkloadId,
    WorkloadObserved,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use zeroize::Zeroizing;

const O1_SCHEMA_VERSION: u16 = 3;
const MAX_FRAME_BYTES: usize = 64 * 1024;
const MAX_ID_BYTES: usize = 128;
const MAX_REPLAY_TOKENS: usize = 8192;
const MAX_BINDINGS: usize = 16_384;
const MAX_STATE_BYTES: u64 = 4 * 1024 * 1024;
const STATE_VERSION: u32 = 1;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct QualifiedRef {
    pub mesh: String,
    pub id: String,
}

/// Trusted mapping built from controller dispatch state. These identities are
/// retained as distinct values for local correlation; only `dispatch_id` is
/// sent in the O1 payload because Ozmad resolves the other fields from its
/// authenticated dispatch record.
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OzmadWorkloadBinding {
    pub workload_id: WorkloadId,
    pub dispatch_id: String,
    pub generation: u64,
    /// Digest of the signed capability manifest in the trusted dispatch.
    pub manifest_digest: String,
    /// Digest of the runnable artifact selected by that manifest.
    pub artifact_digest: String,
    pub principal: QualifiedRef,
    pub instance: QualifiedRef,
    pub session: QualifiedRef,
    pub authorization_provider: QualifiedRef,
}

impl std::fmt::Debug for OzmadWorkloadBinding {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OzmadWorkloadBinding")
            .field("workload_id", &self.workload_id)
            .field("dispatch_id", &self.dispatch_id)
            .field("generation", &self.generation)
            .field("manifest_digest", &self.manifest_digest)
            .field("artifact_digest", &self.artifact_digest)
            .field("principal", &self.principal)
            .field("instance", &self.instance)
            .field("session", &self.session)
            .field("authorization_provider", &self.authorization_provider)
            .finish()
    }
}

impl OzmadWorkloadBinding {
    fn validate(&self) -> Result<(), WorkloadError> {
        if !valid_id(&self.dispatch_id)
            || self.generation == 0
            || self.manifest_digest.len() != 64
            || !self.manifest_digest.bytes().all(|b| b.is_ascii_hexdigit())
            || self.artifact_digest.len() != 64
            || !self.artifact_digest.bytes().all(|b| b.is_ascii_hexdigit())
            || !self
                .workload_id
                .as_str()
                .ends_with(&format!(".{}", self.generation))
        {
            return Err(WorkloadError::Invalid("Ozmad dispatch binding"));
        }
        for value in [
            &self.principal.mesh,
            &self.principal.id,
            &self.instance.mesh,
            &self.instance.id,
            &self.session.mesh,
            &self.session.id,
            &self.authorization_provider.mesh,
            &self.authorization_provider.id,
        ] {
            if !valid_id(value) {
                return Err(WorkloadError::Invalid("qualified Ozmad binding"));
            }
        }
        Ok(())
    }
}

/// Supplies the distinct O1 `ozc1_` authorization credential. Implementations
/// must be durable/idempotent by request ID: after an uncertain reply, a
/// repeated request ID must receive the exact original token. A4 `pg1_`
/// provider-effect grants are not accepted here.
pub trait O1ControlGrantSource: Send {
    fn token_for(
        &mut self,
        binding: &OzmadWorkloadBinding,
        operation: O1Operation,
        request_id: &str,
    ) -> Result<O1ControlToken, WorkloadError>;
}

/// Validated O1 control credential with redacted diagnostics and zeroized
/// storage. This is not the separate A4 provider-effect `pg1_` credential.
pub struct O1ControlToken(Zeroizing<String>);

impl O1ControlToken {
    pub fn new(value: String) -> Result<Self, WorkloadError> {
        let value = Zeroizing::new(value);
        if !valid_o1_token(&value) {
            return Err(WorkloadError::Invalid("O1 control authorization token"));
        }
        Ok(Self(value))
    }
}

impl Clone for O1ControlToken {
    fn clone(&self) -> Self {
        Self(self.0.clone())
    }
}

impl std::fmt::Debug for O1ControlToken {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("O1ControlToken([REDACTED])")
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum O1Operation {
    Capabilities,
    Prepare,
    Start,
    Observe,
    Stop,
    Cancel,
    Reconcile,
    Revoke,
}

#[derive(Serialize)]
struct O1Request {
    schema_version: u16,
    request_id: String,
    operation: O1Operation,
    context: O1Context,
    payload: O1Target,
}

#[derive(Serialize)]
struct O1Context {
    ozmad_control_authorization: O1Authorization,
}

#[derive(Serialize)]
struct O1Authorization {
    version: u16,
    grants: Vec<O1AuthorizationEntry>,
}

#[derive(Serialize)]
struct O1AuthorizationEntry {
    provider: QualifiedRef,
    token: SecretToken,
}

struct SecretToken(Zeroizing<String>);

impl Serialize for SecretToken {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.0.as_str())
    }
}

#[derive(Serialize)]
struct O1Target {
    dispatch_id: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct O1Response {
    schema_version: u16,
    request_id: String,
    result: Result<Value, O1Fault>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "snake_case")]
enum O1Fault {
    InvalidRequest,
    Denied,
    Unsupported,
    Conflict,
    NotFound,
    ResourceExhausted,
    Unavailable,
    BackendUnavailable,
    Uncertain,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct O1ProcessObservation {
    phase: ObservedPhase,
    applied_revision: Option<u64>,
    failure: Option<FailureCode>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct O1Observation {
    dispatch_id: String,
    ozma_workload_id: String,
    ozma_resource_lease_id: String,
    ozma_resource_fencing_epoch: u64,
    desired_revision: Option<u64>,
    process: Option<O1ProcessObservation>,
    recovery_required: bool,
    lifecycle: Value,
}

/// Synchronous O1 workload backend over the versioned local Unix endpoint.
/// Effects use deterministic request IDs derived from dispatch, workload,
/// generation, desired revision and operation, so retries replay exactly.
pub struct OzmadWorkloadBackend<C: O1ControlGrantSource> {
    socket_path: PathBuf,
    state_path: PathBuf,
    _state_lock: File,
    expected_peer_uid: u32,
    expected_peer_gid: u32,
    timeout: Duration,
    credentials: C,
    state_poisoned: bool,
    capabilities: BackendCapabilities,
    bindings: BTreeMap<WorkloadId, OzmadWorkloadBinding>,
    applied_revisions: BTreeMap<WorkloadId, u64>,
    /// Keeps the exact O1 credential stable for in-process retry. Durable
    /// retry stability across controller restart is the grant source's job.
    replay_tokens: BTreeMap<String, O1ControlToken>,
}

impl<C: O1ControlGrantSource> OzmadWorkloadBackend<C> {
    /// Open the O1 adapter with a single-writer local state journal.
    ///
    /// `state_path` must be beneath an existing owner-only directory. The
    /// journal persists dispatch mappings and effect revisions, but never O1
    /// bearer credentials.
    pub fn new(
        socket_path: impl Into<PathBuf>,
        state_path: impl Into<PathBuf>,
        timeout: Duration,
        expected_peer_uid: u32,
        expected_peer_gid: u32,
        credentials: C,
    ) -> Result<Self, WorkloadError> {
        let socket_path = socket_path.into();
        let state_path = state_path.into();
        if !socket_path.is_absolute() || !state_path.is_absolute() || timeout.is_zero() {
            return Err(WorkloadError::Invalid("Ozmad O1 endpoint"));
        }
        let (state_lock, state) = open_state(&state_path)?;
        let bindings = state.bindings;
        let applied_revisions = state.applied_revisions;
        if bindings.len() > MAX_BINDINGS
            || applied_revisions
                .iter()
                .any(|(id, revision)| !bindings.contains_key(id) || *revision == 0)
        {
            return Err(WorkloadError::Backend(
                "invalid Ozmad adapter state records".into(),
            ));
        }
        for binding in bindings.values() {
            binding.validate()?;
        }
        Ok(Self {
            socket_path,
            state_path,
            _state_lock: state_lock,
            expected_peer_uid,
            expected_peer_gid,
            timeout,
            credentials,
            state_poisoned: false,
            capabilities: unsupported_capabilities(),
            bindings,
            applied_revisions,
            replay_tokens: BTreeMap::new(),
        })
    }

    pub fn bind_dispatch(&mut self, binding: OzmadWorkloadBinding) -> Result<(), WorkloadError> {
        self.ensure_state_healthy()?;
        binding.validate()?;
        if self.bindings.contains_key(&binding.workload_id) {
            return Err(WorkloadError::Invalid("duplicate Ozmad workload binding"));
        }
        if self.bindings.len() >= MAX_BINDINGS {
            return Err(WorkloadError::Backend(
                "Ozmad adapter binding capacity exhausted".into(),
            ));
        }
        let key = binding.workload_id.clone();
        self.bindings.insert(key.clone(), binding);
        if let Err(error) = self.persist_state() {
            self.state_poisoned = true;
            return Err(error);
        }
        Ok(())
    }

    fn persist_state(&self) -> Result<(), WorkloadError> {
        persist_state(&self.state_path, &self.bindings, &self.applied_revisions)
    }

    fn record_applied_revision(
        &mut self,
        id: &WorkloadId,
        revision: u64,
    ) -> Result<(), WorkloadError> {
        self.ensure_state_healthy()?;
        self.applied_revisions.insert(id.clone(), revision);
        if let Err(error) = self.persist_state() {
            self.state_poisoned = true;
            return Err(error);
        }
        Ok(())
    }

    fn ensure_state_healthy(&self) -> Result<(), WorkloadError> {
        if self.state_poisoned {
            Err(WorkloadError::Backend(
                "O1 adapter state persistence is uncertain".into(),
            ))
        } else {
            Ok(())
        }
    }

    /// Refresh truthful enforcement claims through the authenticated O1
    /// `capabilities` operation. Until this succeeds, all capabilities remain
    /// unsupported and hard requirements fail closed.
    pub fn refresh_capabilities(&mut self, id: &WorkloadId) -> Result<(), WorkloadError> {
        let result = self.call_bound(id, O1Operation::Capabilities, None)?;
        let declared: BTreeMap<WorkloadCapability, EnforcementLevel> =
            serde_json::from_value(result)
                .map_err(|_| WorkloadError::Backend("invalid Ozmad capability report".into()))?;
        let mut capabilities = unsupported_capabilities();
        for (capability, enforcement) in declared {
            capabilities.declare(capability, enforcement);
        }
        self.capabilities = capabilities;
        Ok(())
    }

    /// Reconcile is explicit because generic `WorkloadBackend` has no
    /// reconciliation operation. Ozmad currently reports same-owner
    /// readmission unsupported and holds recovery-required work fail-closed.
    pub fn reconcile(&mut self, id: &WorkloadId) -> Result<Value, WorkloadError> {
        self.call_bound(id, O1Operation::Reconcile, None)
    }

    /// Trusted revocation is a distinct operation from generic stop. The
    /// caller must provide a binding whose authority source can mint a revoke
    /// credential; this method does not accept an A4 provider grant.
    pub fn revoke(&mut self, id: &WorkloadId) -> Result<Value, WorkloadError> {
        let binding = self.binding(id)?.clone();
        let request_id = Self::stable_request_id(&binding, 0, O1Operation::Revoke);
        self.call_bound(id, O1Operation::Revoke, Some(&request_id))
    }

    fn binding(&self, id: &WorkloadId) -> Result<&OzmadWorkloadBinding, WorkloadError> {
        self.ensure_state_healthy()?;
        self.bindings.get(id).ok_or(WorkloadError::MissingWorkload)
    }

    fn call_bound(
        &mut self,
        id: &WorkloadId,
        operation: O1Operation,
        stable_key: Option<&str>,
    ) -> Result<Value, WorkloadError> {
        let binding = self.binding(id)?.clone();
        let request_id = match stable_key {
            Some(request_id) => request_id.to_owned(),
            None => fresh_request_id()?,
        };
        let token = if let Some(token) = self.replay_tokens.get(&request_id) {
            token.clone()
        } else {
            if self.replay_tokens.len() >= MAX_REPLAY_TOKENS {
                return Err(WorkloadError::Backend(
                    "O1 replay credential capacity exhausted".into(),
                ));
            }
            let token = self
                .credentials
                .token_for(&binding, operation, &request_id)?;
            self.replay_tokens.insert(request_id.clone(), token.clone());
            token
        };
        let request = O1Request {
            schema_version: O1_SCHEMA_VERSION,
            request_id: request_id.clone(),
            operation,
            context: O1Context {
                ozmad_control_authorization: O1Authorization {
                    version: 1,
                    grants: vec![O1AuthorizationEntry {
                        provider: binding.authorization_provider.clone(),
                        token: SecretToken(token.0),
                    }],
                },
            },
            payload: O1Target {
                dispatch_id: binding.dispatch_id.clone(),
            },
        };
        let response = exchange_unix(
            &self.socket_path,
            self.timeout,
            self.expected_peer_uid,
            self.expected_peer_gid,
            &request,
        )?;
        if response.schema_version != O1_SCHEMA_VERSION || response.request_id != request_id {
            return Err(WorkloadError::Backend(
                "mismatched O1 response envelope".into(),
            ));
        }
        let result = response
            .result
            .map_err(|fault| WorkloadError::Backend(format!("Ozmad O1 {fault:?}")))?;
        if operation != O1Operation::Capabilities {
            validate_observation(&result, &binding)?;
        }
        Ok(result)
    }

    fn stable_request_id(
        binding: &OzmadWorkloadBinding,
        revision: u64,
        operation: O1Operation,
    ) -> String {
        let operation = serde_json::to_string(&operation).unwrap_or_else(|_| "invalid".into());
        let mut hash = Sha256::new();
        hash.update(b"ozma.controller.o1.request.v1\0");
        for field in [
            binding.dispatch_id.as_bytes(),
            binding.workload_id.as_str().as_bytes(),
            binding.manifest_digest.as_bytes(),
            binding.artifact_digest.as_bytes(),
            operation.as_bytes(),
        ] {
            hash.update((field.len() as u32).to_be_bytes());
            hash.update(field);
        }
        hash.update(binding.generation.to_be_bytes());
        hash.update(revision.to_be_bytes());
        let digest = hash.finalize();
        format!("o1-{}", hex(&digest))
    }
}

impl<C: O1ControlGrantSource> WorkloadBackend for OzmadWorkloadBackend<C> {
    fn capabilities(&self) -> BackendCapabilities {
        self.capabilities.clone()
    }

    fn inspect(&mut self, id: &WorkloadId) -> Result<WorkloadObserved, WorkloadError> {
        let result = self.call_bound(id, O1Operation::Observe, None)?;
        let binding = self.binding(id)?.clone();
        let observation = parse_observation(&result, &binding)?;
        let applied_revision = self.applied_revisions.get(id).copied();
        if observation.recovery_required {
            return Ok(WorkloadObserved {
                phase: ObservedPhase::Lost,
                applied_revision,
                failure: Some(FailureCode::Unknown),
            });
        }
        Ok(observation
            .process
            .map(|process| WorkloadObserved {
                phase: process.phase,
                applied_revision,
                failure: process.failure,
            })
            .unwrap_or_else(WorkloadObserved::absent))
    }

    fn apply(&mut self, desired: &WorkloadDesired) -> Result<(), WorkloadError> {
        let binding = self.binding(&desired.id)?.clone();
        if !desired
            .artifact_digest
            .eq_ignore_ascii_case(&binding.artifact_digest)
        {
            return Err(WorkloadError::Invalid("dispatch artifact digest mismatch"));
        }
        match desired.phase {
            DesiredPhase::Running => {
                let prepare_id =
                    Self::stable_request_id(&binding, desired.revision, O1Operation::Prepare);
                let prepared =
                    self.call_bound(&desired.id, O1Operation::Prepare, Some(&prepare_id))?;
                validate_observation(&prepared, &binding)?;
                require_effect_flag(&prepared, "prepared")?;
                let start_id =
                    Self::stable_request_id(&binding, desired.revision, O1Operation::Start);
                let started = self.call_bound(&desired.id, O1Operation::Start, Some(&start_id))?;
                let started = parse_observation(&started, &binding)?;
                if lifecycle_phase_name(&started.lifecycle) != Some("process_observed")
                    || lifecycle_generation(&started.lifecycle) != Some(binding.generation)
                {
                    return Err(WorkloadError::Backend(
                        "O1 start response lacks the bound generation".into(),
                    ));
                }
                if started.recovery_required {
                    return Err(WorkloadError::Lost);
                }
                if !matches!(started.process, Some(process) if process.phase == ObservedPhase::Running)
                {
                    return Err(WorkloadError::Backend(
                        "Ozmad start did not observe a running process".into(),
                    ));
                }
                self.record_applied_revision(&desired.id, desired.revision)?;
            }
            DesiredPhase::Stopped => {
                let stop_id =
                    Self::stable_request_id(&binding, desired.revision, O1Operation::Stop);
                let stopped = self.call_bound(&desired.id, O1Operation::Stop, Some(&stop_id))?;
                validate_observation(&stopped, &binding)?;
                let disposition = stopped
                    .get("effect")
                    .and_then(|effect| effect.get("disposition"))
                    .and_then(Value::as_str);
                if disposition != Some("released") {
                    return Err(WorkloadError::Backend(
                        "Ozmad stop has not confirmed fence and drain".into(),
                    ));
                }
                self.record_applied_revision(&desired.id, desired.revision)?;
            }
        }
        Ok(())
    }

    fn prepare_launch(
        &mut self,
        id: &WorkloadId,
        _secret: LaunchSecret,
    ) -> Result<(), WorkloadError> {
        // Ozmad owns secret generation and delivery. Dropping this controller
        // host secret prevents it from crossing or being stored by O1.
        self.binding(id)?;
        Ok(())
    }

    fn cancel_launch(&mut self, id: &WorkloadId) -> Result<(), WorkloadError> {
        let binding = self.binding(id)?.clone();
        let cancel_id = Self::stable_request_id(&binding, 0, O1Operation::Cancel);
        let cancelled = self.call_bound(id, O1Operation::Cancel, Some(&cancel_id))?;
        validate_observation(&cancelled, &binding)?;
        let disposition = cancelled
            .get("effect")
            .and_then(|effect| effect.get("disposition"))
            .and_then(Value::as_str);
        if disposition != Some("released") {
            return Err(WorkloadError::Backend(
                "Ozmad cancel has not confirmed fence and drain".into(),
            ));
        }
        Ok(())
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct AdapterStatePayload {
    version: u32,
    bindings: BTreeMap<WorkloadId, OzmadWorkloadBinding>,
    applied_revisions: BTreeMap<WorkloadId, u64>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct AdapterStateEnvelope {
    payload: AdapterStatePayload,
    digest: String,
}

type AdapterBindings = BTreeMap<WorkloadId, OzmadWorkloadBinding>;
type AppliedRevisions = BTreeMap<WorkloadId, u64>;

struct LoadedAdapterState {
    bindings: AdapterBindings,
    applied_revisions: AppliedRevisions,
}

/// Open the controller-owned binding journal under a single-writer lock.
/// The journal contains dispatch metadata only; O1 bearer tokens are never
/// persisted here.
fn open_state(path: &Path) -> Result<(File, LoadedAdapterState), WorkloadError> {
    let parent = path
        .parent()
        .ok_or(WorkloadError::Invalid("adapter state parent"))?;
    let parent_metadata = fs::symlink_metadata(parent)?;
    let owner = unsafe { libc::geteuid() };
    if !parent_metadata.is_dir()
        || parent_metadata.file_type().is_symlink()
        || parent_metadata.uid() != owner
        || parent_metadata.mode() & 0o077 != 0
    {
        return Err(WorkloadError::Backend(
            "unsafe O1 adapter state directory".into(),
        ));
    }

    let lock_path = state_lock_path(path)?;
    let mut lock_options = OpenOptions::new();
    lock_options
        .read(true)
        .write(true)
        .create(true)
        .mode(0o600)
        .custom_flags(libc::O_CLOEXEC | libc::O_NOFOLLOW);
    let lock = lock_options.open(lock_path)?;
    let lock_metadata = lock.metadata()?;
    if !lock_metadata.is_file()
        || lock_metadata.uid() != owner
        || lock_metadata.mode() & 0o077 != 0
        || lock_metadata.nlink() != 1
    {
        return Err(WorkloadError::Backend(
            "unsafe O1 adapter state lock".into(),
        ));
    }
    if unsafe {
        libc::flock(
            std::os::fd::AsRawFd::as_raw_fd(&lock),
            libc::LOCK_EX | libc::LOCK_NB,
        )
    } != 0
    {
        return Err(WorkloadError::Backend(
            "O1 adapter state already has a writer".into(),
        ));
    }

    let state = read_state(path, owner)?;
    match state {
        Some(state) => Ok((lock, state)),
        None => {
            let bindings = BTreeMap::new();
            let applied_revisions = BTreeMap::new();
            persist_state(path, &bindings, &applied_revisions)?;
            Ok((
                lock,
                LoadedAdapterState {
                    bindings,
                    applied_revisions,
                },
            ))
        }
    }
}

fn read_state(path: &Path, owner: u32) -> Result<Option<LoadedAdapterState>, WorkloadError> {
    let mut options = OpenOptions::new();
    options
        .read(true)
        .custom_flags(libc::O_CLOEXEC | libc::O_NOFOLLOW);
    let file = match options.open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    let metadata = file.metadata()?;
    if !metadata.is_file()
        || metadata.uid() != owner
        || metadata.mode() & 0o077 != 0
        || metadata.nlink() != 1
        || metadata.len() > MAX_STATE_BYTES
    {
        return Err(WorkloadError::Backend(
            "unsafe O1 adapter state file".into(),
        ));
    }
    let mut bytes = Vec::with_capacity(metadata.len() as usize);
    file.take(MAX_STATE_BYTES + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_STATE_BYTES {
        return Err(WorkloadError::Backend(
            "O1 adapter state exceeds size limit".into(),
        ));
    }
    let envelope: AdapterStateEnvelope = serde_json::from_slice(&bytes)
        .map_err(|_| WorkloadError::Backend("corrupt O1 adapter state".into()))?;
    let payload_bytes = serde_json::to_vec(&envelope.payload)
        .map_err(|_| WorkloadError::Backend("invalid O1 adapter state".into()))?;
    if envelope.payload.version != STATE_VERSION
        || envelope.payload.bindings.len() > MAX_BINDINGS
        || !constant_time_eq(
            envelope.digest.as_bytes(),
            state_digest(&payload_bytes).as_bytes(),
        )
        || envelope
            .payload
            .bindings
            .iter()
            .any(|(id, binding)| id != &binding.workload_id)
    {
        return Err(WorkloadError::Backend("corrupt O1 adapter state".into()));
    }
    Ok(Some(LoadedAdapterState {
        bindings: envelope.payload.bindings,
        applied_revisions: envelope.payload.applied_revisions,
    }))
}

fn persist_state(
    path: &Path,
    bindings: &BTreeMap<WorkloadId, OzmadWorkloadBinding>,
    applied_revisions: &BTreeMap<WorkloadId, u64>,
) -> Result<(), WorkloadError> {
    let payload = AdapterStatePayload {
        version: STATE_VERSION,
        bindings: bindings.clone(),
        applied_revisions: applied_revisions.clone(),
    };
    let payload_bytes = serde_json::to_vec(&payload)
        .map_err(|_| WorkloadError::Backend("O1 adapter state serialization failed".into()))?;
    let envelope = AdapterStateEnvelope {
        digest: state_digest(&payload_bytes),
        payload,
    };
    let bytes = serde_json::to_vec(&envelope)
        .map_err(|_| WorkloadError::Backend("O1 adapter state serialization failed".into()))?;
    if bytes.len() as u64 > MAX_STATE_BYTES {
        return Err(WorkloadError::Backend(
            "O1 adapter state capacity exhausted".into(),
        ));
    }

    static NEXT_TEMP: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let parent = path
        .parent()
        .ok_or(WorkloadError::Invalid("adapter state parent"))?;
    let mut temp_path = path.to_path_buf();
    let mut temp_file = None;
    for _ in 0..16 {
        let sequence = NEXT_TEMP.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let name = path
            .file_name()
            .ok_or(WorkloadError::Invalid("adapter state filename"))?
            .to_string_lossy();
        temp_path = parent.join(format!(".{name}.{}.{}.tmp", std::process::id(), sequence));
        let mut options = OpenOptions::new();
        options
            .write(true)
            .create_new(true)
            .mode(0o600)
            .custom_flags(libc::O_CLOEXEC | libc::O_NOFOLLOW);
        match options.open(&temp_path) {
            Ok(file) => {
                temp_file = Some(file);
                break;
            }
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error.into()),
        }
    }
    let mut file = temp_file.ok_or_else(|| {
        WorkloadError::Backend("cannot allocate O1 adapter state temporary".into())
    })?;
    let write_result = (|| -> std::io::Result<()> {
        file.write_all(&bytes)?;
        file.sync_all()?;
        fs::rename(&temp_path, path)?;
        File::open(parent)?.sync_all()?;
        Ok(())
    })();
    if let Err(error) = write_result {
        let _ = fs::remove_file(&temp_path);
        return Err(error.into());
    }
    Ok(())
}

fn state_lock_path(path: &Path) -> Result<PathBuf, WorkloadError> {
    let name = path
        .file_name()
        .ok_or(WorkloadError::Invalid("adapter state filename"))?
        .to_string_lossy();
    Ok(path.with_file_name(format!("{name}.lock")))
}

fn state_digest(payload: &[u8]) -> String {
    let mut hash = Sha256::new();
    hash.update(b"ozma.controller.o1.adapter-state.v1\0");
    hash.update(payload);
    hex(&hash.finalize())
}

fn constant_time_eq(left: &[u8], right: &[u8]) -> bool {
    if left.len() != right.len() {
        return false;
    }
    left.iter()
        .zip(right)
        .fold(0u8, |difference, (a, b)| difference | (a ^ b))
        == 0
}

fn unsupported_capabilities() -> BackendCapabilities {
    let mut capabilities = BackendCapabilities::default();
    for capability in [
        WorkloadCapability::TrustedArtifactVerification,
        WorkloadCapability::ProcessTreeContainment,
        WorkloadCapability::CpuMemoryLimits,
        WorkloadCapability::FilesystemIsolation,
        WorkloadCapability::NetworkIsolation,
    ] {
        capabilities.declare(capability, EnforcementLevel::Unsupported);
    }
    capabilities
}

fn require_effect_flag(result: &Value, field: &str) -> Result<(), WorkloadError> {
    if result
        .get("effect")
        .and_then(|effect| effect.get(field))
        .and_then(Value::as_bool)
        != Some(true)
    {
        return Err(WorkloadError::Backend(format!(
            "Ozmad response lacks successful {field} effect"
        )));
    }
    Ok(())
}

fn validate_observation(
    result: &Value,
    binding: &OzmadWorkloadBinding,
) -> Result<(), WorkloadError> {
    parse_observation(result, binding)?;
    Ok(())
}

fn parse_observation(
    result: &Value,
    binding: &OzmadWorkloadBinding,
) -> Result<O1Observation, WorkloadError> {
    let observation_value = result.get("observation").unwrap_or(result);
    let observation: O1Observation = serde_json::from_value(observation_value.clone())
        .map_err(|_| WorkloadError::Backend("invalid O1 observation".into()))?;
    if observation.dispatch_id != binding.dispatch_id
        || observation.ozma_workload_id != binding.workload_id.as_str()
        || !valid_id(&observation.ozma_resource_lease_id)
        || observation.ozma_resource_fencing_epoch == 0
    {
        return Err(WorkloadError::Backend(
            "O1 observation binding mismatch".into(),
        ));
    }
    if let Some(generation) = lifecycle_generation(&observation.lifecycle) {
        if generation != binding.generation {
            return Err(WorkloadError::Backend(
                "O1 generation binding mismatch".into(),
            ));
        }
    }
    if observation.process.as_ref().is_some_and(|process| {
        matches!(
            (process.applied_revision, observation.desired_revision),
            (Some(applied), Some(desired)) if applied > desired
        )
    }) {
        return Err(WorkloadError::Backend(
            "Ozmad process revision exceeds desired revision".into(),
        ));
    }
    Ok(observation)
}

fn lifecycle_generation(lifecycle: &Value) -> Option<u64> {
    lifecycle
        .get("phase")
        .and_then(|phase| phase.get("generation"))
        .and_then(Value::as_u64)
}

fn lifecycle_phase_name(lifecycle: &Value) -> Option<&str> {
    lifecycle
        .get("phase")
        .and_then(|phase| phase.get("phase"))
        .and_then(Value::as_str)
}

fn exchange_unix(
    socket_path: &Path,
    timeout: Duration,
    expected_peer_uid: u32,
    expected_peer_gid: u32,
    request: &O1Request,
) -> Result<O1Response, WorkloadError> {
    let mut stream = UnixStream::connect(socket_path)?;
    verify_endpoint(socket_path, &stream, expected_peer_uid, expected_peer_gid)?;
    stream.set_read_timeout(Some(timeout))?;
    stream.set_write_timeout(Some(timeout))?;
    let request = Zeroizing::new(
        serde_json::to_vec(request)
            .map_err(|_| WorkloadError::Backend("O1 request serialization failed".into()))?,
    );
    if request.is_empty() || request.len() + 4 > MAX_FRAME_BYTES {
        return Err(WorkloadError::Invalid("O1 request frame size"));
    }
    stream.write_all(&(request.len() as u32).to_be_bytes())?;
    stream.write_all(request.as_slice())?;
    let mut length = [0u8; 4];
    stream.read_exact(&mut length)?;
    let length = u32::from_be_bytes(length) as usize;
    if length == 0 || length + 4 > MAX_FRAME_BYTES {
        return Err(WorkloadError::Backend(
            "invalid O1 response frame size".into(),
        ));
    }
    let mut bytes = vec![0u8; length];
    stream.read_exact(&mut bytes)?;
    serde_json::from_slice(&bytes)
        .map_err(|_| WorkloadError::Backend("invalid O1 response JSON".into()))
}

fn verify_endpoint(
    socket_path: &Path,
    stream: &UnixStream,
    expected_uid: u32,
    expected_gid: u32,
) -> Result<(), WorkloadError> {
    let metadata = std::fs::symlink_metadata(socket_path)?;
    let parent = socket_path
        .parent()
        .ok_or(WorkloadError::Invalid("O1 endpoint parent"))?;
    let parent_metadata = std::fs::symlink_metadata(parent)?;
    let parent_mode = parent_metadata.mode();
    let mode = metadata.mode();
    if !metadata.file_type().is_socket() {
        return Err(WorkloadError::Backend("O1 endpoint is not a socket".into()));
    }
    if metadata.uid() != expected_uid || mode & 0o007 != 0 {
        return Err(WorkloadError::Backend(
            "unsafe O1 endpoint socket owner/mode".into(),
        ));
    }
    if !parent_metadata.is_dir()
        || parent_metadata.uid() != expected_uid
        || parent_mode & 0o022 != 0
    {
        return Err(WorkloadError::Backend(format!(
            "unsafe O1 endpoint directory (dir={}, uid={}, expected_uid={}, mode={:o})",
            parent_metadata.is_dir(),
            parent_metadata.uid(),
            expected_uid,
            parent_mode & 0o777,
        )));
    }
    #[cfg(target_os = "linux")]
    {
        let mut peer: libc::ucred = unsafe { std::mem::zeroed() };
        let mut length = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
        let result = unsafe {
            libc::getsockopt(
                stream.as_raw_fd(),
                libc::SOL_SOCKET,
                libc::SO_PEERCRED,
                (&mut peer as *mut libc::ucred).cast(),
                &mut length,
            )
        };
        if result != 0 || peer.uid != expected_uid || peer.gid != expected_gid {
            return Err(WorkloadError::Backend(
                "O1 endpoint peer identity mismatch".into(),
            ));
        }
        Ok(())
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (stream, expected_gid);
        Err(WorkloadError::Backend(
            "O1 endpoint peer verification unsupported on this platform".into(),
        ))
    }
}

fn valid_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= MAX_ID_BYTES
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"._-".contains(&byte))
}

fn valid_o1_token(value: &str) -> bool {
    value.len() == 48
        && value.starts_with("ozc1_")
        && value[5..]
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"_-".contains(&byte))
}

fn fresh_request_id() -> Result<String, WorkloadError> {
    let mut nonce = [0u8; 16];
    getrandom::getrandom(&mut nonce)
        .map_err(|_| WorkloadError::Backend("unable to generate O1 request ID".into()))?;
    Ok(format!("o1-read-{}", hex(&nonce)))
}

fn hex(bytes: &[u8]) -> String {
    const TABLE: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push(TABLE[(byte >> 4) as usize] as char);
        out.push(TABLE[(byte & 0x0f) as usize] as char);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;
    use std::os::unix::net::UnixListener;
    use std::sync::{Arc, Mutex};
    use std::thread;

    #[derive(Default, Clone)]
    struct Credentials(Arc<Mutex<BTreeMap<String, String>>>);

    impl O1ControlGrantSource for Credentials {
        fn token_for(
            &mut self,
            _binding: &OzmadWorkloadBinding,
            _operation: O1Operation,
            request_id: &str,
        ) -> Result<O1ControlToken, WorkloadError> {
            let mut records = self.0.lock().unwrap();
            O1ControlToken::new(
                records
                    .entry(request_id.to_owned())
                    .or_insert_with(|| format!("ozc1_{}", "A".repeat(43)))
                    .clone(),
            )
        }
    }

    fn binding() -> OzmadWorkloadBinding {
        OzmadWorkloadBinding {
            workload_id: WorkloadId::parse("capability.sample.7").unwrap(),
            dispatch_id: "dispatch-sample".into(),
            generation: 7,
            manifest_digest: "a".repeat(64),
            artifact_digest: "b".repeat(64),
            principal: QualifiedRef {
                mesh: "mesh-a".into(),
                id: "user-1".into(),
            },
            instance: QualifiedRef {
                mesh: "mesh-a".into(),
                id: "instance-1".into(),
            },
            session: QualifiedRef {
                mesh: "mesh-a".into(),
                id: "session-1".into(),
            },
            authorization_provider: QualifiedRef {
                mesh: "mesh-a".into(),
                id: "ozmad".into(),
            },
        }
    }

    fn observation(binding: &OzmadWorkloadBinding, phase: &str, revision: u64) -> Value {
        serde_json::json!({
            "dispatch_id": binding.dispatch_id,
            "ozma_workload_id": binding.workload_id.as_str(),
            "ozma_resource_lease_id": "resource-lease-1",
            "ozma_resource_fencing_epoch": 3,
            "desired_revision": revision,
            "process": {"phase": phase, "applied_revision": revision, "failure": null},
            "lifecycle": {
                "revision": revision,
                "phase": {
                    "phase": "process_observed",
                    "resource_fencing_epoch": 3,
                    "desired_revision": revision,
                    "generation": binding.generation
                },
                "readiness": null
            },
            "recovery_required": false
        })
    }

    fn lifecycle_result(
        binding: &OzmadWorkloadBinding,
        phase: &str,
        revision: u64,
        effect: Value,
    ) -> Value {
        serde_json::json!({
            "effect": effect,
            "observation": observation(binding, phase, revision),
        })
    }

    fn serve_one(
        path: &Path,
        result: Value,
        seen: Arc<Mutex<Vec<Value>>>,
    ) -> thread::JoinHandle<()> {
        serve_requests(path, vec![result], seen)
    }

    fn serve_requests(
        path: &Path,
        results: Vec<Value>,
        seen: Arc<Mutex<Vec<Value>>>,
    ) -> thread::JoinHandle<()> {
        let path = path.to_owned();
        let (ready_tx, ready_rx) = std::sync::mpsc::channel();
        let server = thread::spawn(move || {
            let listener = UnixListener::bind(&path).unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
            ready_tx.send(()).unwrap();
            for result in results {
                let (mut stream, _) = listener.accept().unwrap();
                let mut length = [0u8; 4];
                stream.read_exact(&mut length).unwrap();
                let mut bytes = vec![0; u32::from_be_bytes(length) as usize];
                stream.read_exact(&mut bytes).unwrap();
                let request: Value = serde_json::from_slice(&bytes).unwrap();
                seen.lock().unwrap().push(request.clone());
                let response = serde_json::json!({
                    "schema_version": O1_SCHEMA_VERSION,
                    "request_id": request["request_id"],
                    "result": {"Ok": result}
                });
                let bytes = serde_json::to_vec(&response).unwrap();
                stream
                    .write_all(&(bytes.len() as u32).to_be_bytes())
                    .unwrap();
                stream.write_all(&bytes).unwrap();
            }
        });
        ready_rx.recv().unwrap();
        server
    }

    fn temporary_socket() -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        let path = dir.path().join("o1.sock");
        (dir, path)
    }

    fn new_backend<C: O1ControlGrantSource>(
        dir: &tempfile::TempDir,
        socket: &Path,
        credentials: C,
    ) -> OzmadWorkloadBackend<C> {
        OzmadWorkloadBackend::new(
            socket,
            dir.path().join("adapter-state.json"),
            Duration::from_secs(1),
            unsafe { libc::getuid() },
            unsafe { libc::getgid() },
            credentials,
        )
        .unwrap()
    }

    #[test]
    fn apply_sends_distinct_o1_authorization_and_replays_stable_envelopes() {
        let (dir, path) = temporary_socket();
        let binding = binding();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let (ready_tx, ready_rx) = std::sync::mpsc::channel();
        let acceptor = {
            let path = path.clone();
            let seen = seen.clone();
            let first = lifecycle_result(
                &binding,
                "stopped",
                1,
                serde_json::json!({"prepared": true}),
            );
            let second =
                lifecycle_result(&binding, "running", 1, serde_json::json!({"started": true}));
            thread::spawn(move || {
                let listener = UnixListener::bind(&path).unwrap();
                std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
                ready_tx.send(()).unwrap();
                for result in [first, second] {
                    let (mut stream, _) = listener.accept().unwrap();
                    let mut length = [0u8; 4];
                    stream.read_exact(&mut length).unwrap();
                    let mut bytes = vec![0; u32::from_be_bytes(length) as usize];
                    stream.read_exact(&mut bytes).unwrap();
                    let request: Value = serde_json::from_slice(&bytes).unwrap();
                    seen.lock().unwrap().push(request.clone());
                    let response = serde_json::json!({
                        "schema_version": O1_SCHEMA_VERSION,
                        "request_id": request["request_id"],
                        "result": {"Ok": result}
                    });
                    let bytes = serde_json::to_vec(&response).unwrap();
                    stream
                        .write_all(&(bytes.len() as u32).to_be_bytes())
                        .unwrap();
                    stream.write_all(&bytes).unwrap();
                }
            })
        };
        ready_rx.recv().unwrap();
        let credentials = Credentials::default();
        let mut backend = OzmadWorkloadBackend::new(
            &path,
            dir.path().join("adapter-state.json"),
            Duration::from_secs(1),
            unsafe { libc::getuid() },
            unsafe { libc::getgid() },
            credentials.clone(),
        )
        .unwrap();
        backend.bind_dispatch(binding.clone()).unwrap();
        backend
            .prepare_launch(
                &binding.workload_id,
                LaunchSecret {
                    environment: vec![(
                        "OZMA_CAPABILITY_LAUNCH_HANDLE".into(),
                        "controller-secret".into(),
                    )],
                },
            )
            .unwrap();
        let desired = WorkloadDesired {
            id: binding.workload_id.clone(),
            revision: 1,
            backend: ozma_capability::workload::BackendKind::NativeProcess,
            phase: DesiredPhase::Running,
            artifact_digest: binding.artifact_digest.clone(),
            requirements: Default::default(),
            admission_reservation_id: None,
        };
        backend.apply(&desired).unwrap();
        acceptor.join().unwrap();
        let persisted_state =
            std::fs::read_to_string(dir.path().join("adapter-state.json")).unwrap();
        assert!(!persisted_state.contains("ozc1_"));
        assert!(!persisted_state.contains("controller-secret"));
        let requests = seen.lock().unwrap();
        assert_eq!(requests.len(), 2);
        assert_eq!(requests[0]["operation"], "prepare");
        assert_eq!(requests[1]["operation"], "start");
        assert_eq!(requests[0]["payload"]["dispatch_id"], binding.dispatch_id);
        assert_eq!(
            requests[0]["context"]["ozmad_control_authorization"]["grants"][0]["token"],
            format!("ozc1_{}", "A".repeat(43))
        );
        assert!(requests[0]["context"].get("provider_grant").is_none());
        assert!(requests[0].get("launch_handle").is_none());
        assert!(requests[0].get("environment").is_none());
        assert!(!requests[0].to_string().contains("controller-secret"));
        assert_ne!(requests[0]["request_id"], requests[1]["request_id"]);
        drop(requests);
        drop(dir);
    }

    #[test]
    fn stable_request_and_credential_survive_exact_uncertain_reply_retry() {
        let binding = binding();
        let request = |op| OzmadWorkloadBackend::<Credentials>::stable_request_id(&binding, 9, op);
        assert_eq!(request(O1Operation::Start), request(O1Operation::Start));
        assert_ne!(request(O1Operation::Start), request(O1Operation::Stop));
        let mut credentials = Credentials::default();
        let id = request(O1Operation::Start);
        let first = credentials
            .token_for(&binding, O1Operation::Start, &id)
            .unwrap();
        let second = credentials
            .token_for(&binding, O1Operation::Start, &id)
            .unwrap();
        assert_eq!(*first.0, *second.0);
        assert!(O1ControlToken::new(format!("pg1_{}", "A".repeat(43))).is_err());
        let token = O1ControlToken::new(format!("ozc1_{}", "A".repeat(43))).unwrap();
        assert!(!format!("{token:?}").contains("AAAAAAAA"));
    }

    #[test]
    fn lost_prepare_reply_retries_exact_o1_request_and_control_credential() {
        let (dir, path) = temporary_socket();
        let binding = binding();
        let server_binding = binding.clone();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let server_seen = seen.clone();
        let wire = Arc::new(Mutex::new(Vec::new()));
        let server_wire = wire.clone();
        let server_path = path.clone();
        let (ready_tx, ready_rx) = std::sync::mpsc::channel();
        let server = thread::spawn(move || {
            let listener = UnixListener::bind(&server_path).unwrap();
            std::fs::set_permissions(&server_path, std::fs::Permissions::from_mode(0o600)).unwrap();
            ready_tx.send(()).unwrap();
            for index in 0..3 {
                let (mut stream, _) = listener.accept().unwrap();
                let mut length = [0u8; 4];
                stream.read_exact(&mut length).unwrap();
                let mut bytes = vec![0; u32::from_be_bytes(length) as usize];
                stream.read_exact(&mut bytes).unwrap();
                server_wire.lock().unwrap().push(bytes.clone());
                let request: Value = serde_json::from_slice(&bytes).unwrap();
                server_seen.lock().unwrap().push(request.clone());
                if index == 0 {
                    // Simulate commit with an interrupted reply. Receipt-aware
                    // server behavior must return the exact result on retry.
                    continue;
                }
                let result = if index == 1 {
                    lifecycle_result(
                        &server_binding,
                        "stopped",
                        1,
                        serde_json::json!({"prepared": true}),
                    )
                } else {
                    lifecycle_result(
                        &server_binding,
                        "running",
                        1,
                        serde_json::json!({"started": true}),
                    )
                };
                let response = serde_json::json!({
                    "schema_version": O1_SCHEMA_VERSION,
                    "request_id": request["request_id"],
                    "result": {"Ok": result}
                });
                let bytes = serde_json::to_vec(&response).unwrap();
                stream
                    .write_all(&(bytes.len() as u32).to_be_bytes())
                    .unwrap();
                stream.write_all(&bytes).unwrap();
            }
        });
        ready_rx.recv().unwrap();
        let credentials = Credentials::default();
        let mut backend = new_backend(&dir, &path, credentials.clone());
        backend.bind_dispatch(binding.clone()).unwrap();
        let desired = WorkloadDesired {
            id: binding.workload_id.clone(),
            revision: 1,
            backend: ozma_capability::workload::BackendKind::NativeProcess,
            phase: DesiredPhase::Running,
            artifact_digest: binding.artifact_digest.clone(),
            requirements: Default::default(),
            admission_reservation_id: None,
        };
        assert!(backend.apply(&desired).is_err());
        drop(backend);
        let mut reopened = new_backend(&dir, &path, credentials);
        reopened.apply(&desired).unwrap();
        server.join().unwrap();
        let requests = seen.lock().unwrap();
        assert_eq!(requests.len(), 3);
        assert_eq!(requests[0], requests[1]);
        assert_eq!(requests[0]["operation"], "prepare");
        assert_eq!(requests[0]["context"], requests[1]["context"]);
        assert_eq!(requests[2]["operation"], "start");
        drop(requests);
        let wire = wire.lock().unwrap();
        assert_eq!(wire[0], wire[1]);
        drop(wire);
        drop(dir);
    }

    #[test]
    fn dispatch_binding_and_applied_revision_survive_reopen_for_reconcile() {
        let (dir, path) = temporary_socket();
        let binding = binding();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let server = serve_requests(
            &path,
            vec![
                lifecycle_result(
                    &binding,
                    "stopped",
                    1,
                    serde_json::json!({"prepared": true}),
                ),
                lifecycle_result(&binding, "running", 1, serde_json::json!({"started": true})),
            ],
            seen.clone(),
        );
        let credentials = Credentials::default();
        let mut backend = new_backend(&dir, &path, credentials.clone());
        backend.bind_dispatch(binding.clone()).unwrap();
        let desired = WorkloadDesired {
            id: binding.workload_id.clone(),
            revision: 1,
            backend: ozma_capability::workload::BackendKind::NativeProcess,
            phase: DesiredPhase::Running,
            artifact_digest: binding.artifact_digest.clone(),
            requirements: Default::default(),
            admission_reservation_id: None,
        };
        backend.apply(&desired).unwrap();
        server.join().unwrap();
        std::fs::remove_file(&path).unwrap();
        let state_bytes = std::fs::read(dir.path().join("adapter-state.json")).unwrap();
        assert!(String::from_utf8_lossy(&state_bytes).contains(&binding.dispatch_id));
        assert!(!String::from_utf8_lossy(&state_bytes).contains("ozc1_"));
        drop(backend);

        let recovery = serde_json::json!({
            "recovery": {"required": true, "readmission": "unsupported"},
            "observation": observation(&binding, "running", 1),
        });
        let reconcile_server = serve_one(&path, recovery, seen.clone());
        let mut reopened = new_backend(&dir, &path, credentials);
        assert_eq!(
            reopened
                .applied_revisions
                .get(&binding.workload_id)
                .copied(),
            Some(1)
        );
        let result = reopened.reconcile(&binding.workload_id).unwrap();
        reconcile_server.join().unwrap();
        assert!(result["recovery"]["required"].as_bool().unwrap());
        let requests = seen.lock().unwrap();
        assert_eq!(requests.len(), 3);
        assert_eq!(requests[0]["payload"]["dispatch_id"], binding.dispatch_id);
        assert_eq!(requests[2]["operation"], "reconcile");
        assert_eq!(requests[2]["payload"]["dispatch_id"], binding.dispatch_id);
        drop(requests);
        drop(reopened);
        drop(dir);
    }

    #[test]
    fn adapter_state_is_single_writer_and_corruption_fails_closed() {
        let (dir, path) = temporary_socket();
        let state_path = dir.path().join("adapter-state.json");
        let backend = new_backend(&dir, &path, Credentials::default());
        assert!(OzmadWorkloadBackend::new(
            &path,
            &state_path,
            Duration::from_secs(1),
            unsafe { libc::getuid() },
            unsafe { libc::getgid() },
            Credentials::default(),
        )
        .is_err());
        drop(backend);

        let mut bytes = std::fs::read(&state_path).unwrap();
        bytes[0] ^= 0xff;
        std::fs::write(&state_path, bytes).unwrap();
        assert!(OzmadWorkloadBackend::new(
            &path,
            &state_path,
            Duration::from_secs(1),
            unsafe { libc::getuid() },
            unsafe { libc::getgid() },
            Credentials::default(),
        )
        .is_err());
        drop(dir);
    }

    #[test]
    fn revoke_reuses_dispatch_scoped_request_and_ozc_credential_after_uncertain_reply() {
        let (dir, path) = temporary_socket();
        let binding = binding();
        let server_binding = binding.clone();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let server_seen = seen.clone();
        let wire = Arc::new(Mutex::new(Vec::new()));
        let server_wire = wire.clone();
        let server_path = path.clone();
        let (ready_tx, ready_rx) = std::sync::mpsc::channel();
        let server = thread::spawn(move || {
            let listener = UnixListener::bind(&server_path).unwrap();
            std::fs::set_permissions(&server_path, std::fs::Permissions::from_mode(0o600)).unwrap();
            ready_tx.send(()).unwrap();
            for index in 0..2 {
                let (mut stream, _) = listener.accept().unwrap();
                let mut length = [0u8; 4];
                stream.read_exact(&mut length).unwrap();
                let mut bytes = vec![0; u32::from_be_bytes(length) as usize];
                stream.read_exact(&mut bytes).unwrap();
                server_wire.lock().unwrap().push(bytes.clone());
                let request: Value = serde_json::from_slice(&bytes).unwrap();
                server_seen.lock().unwrap().push(request.clone());
                if index == 0 {
                    continue;
                }
                let response = serde_json::json!({
                    "schema_version": O1_SCHEMA_VERSION,
                    "request_id": request["request_id"],
                    "result": {"Ok": lifecycle_result(
                        &server_binding,
                        "stopped",
                        1,
                        serde_json::json!({"disposition": "released", "observed_stopped": true}),
                    )}
                });
                let bytes = serde_json::to_vec(&response).unwrap();
                stream
                    .write_all(&(bytes.len() as u32).to_be_bytes())
                    .unwrap();
                stream.write_all(&bytes).unwrap();
            }
        });
        ready_rx.recv().unwrap();
        let mut backend = OzmadWorkloadBackend::new(
            &path,
            dir.path().join("adapter-state.json"),
            Duration::from_secs(1),
            unsafe { libc::getuid() },
            unsafe { libc::getgid() },
            Credentials::default(),
        )
        .unwrap();
        backend.bind_dispatch(binding.clone()).unwrap();
        assert!(backend.revoke(&binding.workload_id).is_err());
        backend.revoke(&binding.workload_id).unwrap();
        server.join().unwrap();
        let requests = seen.lock().unwrap();
        assert_eq!(requests[0], requests[1]);
        assert_eq!(requests[0]["operation"], "revoke");
        assert!(requests[0]["context"].get("provider_grant").is_none());
        let wire = wire.lock().unwrap();
        assert_eq!(wire[0], wire[1]);
        drop(wire);
        drop(requests);
        drop(dir);
    }

    #[test]
    fn stop_completes_only_after_fence_and_drain_release() {
        for (disposition, expected_success) in
            [("released", true), ("pending_fence_or_drain", false)]
        {
            let (dir, path) = temporary_socket();
            let binding = binding();
            let seen = Arc::new(Mutex::new(Vec::new()));
            let result = lifecycle_result(
                &binding,
                "stopped",
                2,
                serde_json::json!({
                    "observed_stopped": true,
                    "disposition": disposition,
                }),
            );
            let server = serve_one(&path, result, seen.clone());
            let mut backend = OzmadWorkloadBackend::new(
                &path,
                dir.path().join("adapter-state.json"),
                Duration::from_secs(1),
                unsafe { libc::getuid() },
                unsafe { libc::getgid() },
                Credentials::default(),
            )
            .unwrap();
            backend.bind_dispatch(binding.clone()).unwrap();
            let desired = WorkloadDesired {
                id: binding.workload_id.clone(),
                revision: 2,
                backend: ozma_capability::workload::BackendKind::NativeProcess,
                phase: DesiredPhase::Stopped,
                artifact_digest: binding.artifact_digest.clone(),
                requirements: Default::default(),
                admission_reservation_id: None,
            };
            assert_eq!(backend.apply(&desired).is_ok(), expected_success);
            server.join().unwrap();
            assert_eq!(seen.lock().unwrap()[0]["operation"], "stop");
            drop(dir);
        }
    }

    #[test]
    fn cancel_launch_uses_o1_and_waits_for_fence_and_drain_release() {
        for (disposition, expected_success) in
            [("released", true), ("pending_fence_or_drain", false)]
        {
            let (dir, path) = temporary_socket();
            let binding = binding();
            let seen = Arc::new(Mutex::new(Vec::new()));
            let result = lifecycle_result(
                &binding,
                "stopped",
                1,
                serde_json::json!({
                    "observed_stopped": true,
                    "disposition": disposition,
                    "desired_revision": 1,
                }),
            );
            let server = serve_one(&path, result, seen.clone());
            let mut backend = new_backend(&dir, &path, Credentials::default());
            backend.bind_dispatch(binding.clone()).unwrap();
            assert_eq!(
                backend.cancel_launch(&binding.workload_id).is_ok(),
                expected_success
            );
            server.join().unwrap();
            let requests = seen.lock().unwrap();
            assert_eq!(requests.len(), 1);
            assert_eq!(requests[0]["operation"], "cancel");
            assert_eq!(requests[0]["payload"]["dispatch_id"], binding.dispatch_id);
            assert!(requests[0]["context"].get("provider_grant").is_none());
            drop(requests);
            drop(backend);
            drop(dir);
        }
    }

    #[test]
    fn capabilities_remain_unsupported_until_authenticated_o1_report_arrives() {
        let (dir, path) = temporary_socket();
        let binding = binding();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let server = serve_one(
            &path,
            serde_json::json!({"process_tree_containment": "hard"}),
            seen.clone(),
        );
        let mut backend = OzmadWorkloadBackend::new(
            &path,
            dir.path().join("adapter-state.json"),
            Duration::from_secs(1),
            unsafe { libc::getuid() },
            unsafe { libc::getgid() },
            Credentials::default(),
        )
        .unwrap();
        backend.bind_dispatch(binding.clone()).unwrap();
        assert_eq!(
            backend
                .capabilities()
                .enforcement(WorkloadCapability::ProcessTreeContainment),
            EnforcementLevel::Unsupported
        );
        backend.refresh_capabilities(&binding.workload_id).unwrap();
        server.join().unwrap();
        assert_eq!(
            backend
                .capabilities()
                .enforcement(WorkloadCapability::ProcessTreeContainment),
            EnforcementLevel::Hard
        );
        assert_eq!(seen.lock().unwrap()[0]["operation"], "capabilities");
        drop(dir);
    }

    #[test]
    fn recovery_required_observation_is_lost_not_absent_or_running() {
        let (dir, path) = temporary_socket();
        let binding = binding();
        let mut recovered = observation(&binding, "running", 1);
        recovered["recovery_required"] = Value::Bool(true);
        let server = serve_one(&path, recovered, Arc::new(Mutex::new(Vec::new())));
        let mut backend = OzmadWorkloadBackend::new(
            &path,
            dir.path().join("adapter-state.json"),
            Duration::from_secs(1),
            unsafe { libc::getuid() },
            unsafe { libc::getgid() },
            Credentials::default(),
        )
        .unwrap();
        backend.bind_dispatch(binding.clone()).unwrap();
        let observed = backend.inspect(&binding.workload_id).unwrap();
        assert_eq!(observed.phase, ObservedPhase::Lost);
        assert_eq!(observed.failure, Some(FailureCode::Unknown));
        server.join().unwrap();
        drop(dir);
    }

    #[test]
    fn binding_rejects_malformed_ids_and_never_claims_isolation() {
        let (dir, path) = temporary_socket();
        let mut backend = OzmadWorkloadBackend::new(
            &path,
            dir.path().join("adapter-state.json"),
            Duration::from_secs(1),
            unsafe { libc::getuid() },
            unsafe { libc::getgid() },
            Credentials::default(),
        )
        .unwrap();
        let mut malformed = binding();
        malformed.dispatch_id = "legacy:user".into();
        assert!(backend.bind_dispatch(malformed).is_err());
        for capability in [
            WorkloadCapability::TrustedArtifactVerification,
            WorkloadCapability::ProcessTreeContainment,
            WorkloadCapability::CpuMemoryLimits,
            WorkloadCapability::FilesystemIsolation,
            WorkloadCapability::NetworkIsolation,
        ] {
            assert_eq!(
                backend.capabilities().enforcement(capability),
                EnforcementLevel::Unsupported
            );
        }
        drop(dir);
    }
}
