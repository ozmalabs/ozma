// SPDX-License-Identifier: AGPL-3.0-only
//! Workload supervision for process capabilities.
//!
//! [`WorkloadBackend`] mirrors the method shape of the OzmaOS supervisor's
//! trait (`ozmad::workload::WorkloadBackend` at `ozmaos f286171`):
//! `capabilities`, `inspect`, `apply` over desired/observed records, and
//! `prepare_launch`. The conventional-host B4 backend implements this trait.
//! The candidate `ozma-capability-workload::ozmad::OzmadWorkloadBackend`
//! implements this trait over O1, but the current `Supervisor` still requires
//! native PID and signal operations through `ProcessSupervisorBackend`; it cannot yet
//! use that adapter. Records carry workload intent only, never a PID,
//! path or command; executables are resolved from trusted local policy by
//! `artifact_digest`. The launch handle travels separately in
//! [`LaunchSecret`] and reaches the worker only through its environment.
//!
//! O1 dispatch/generation mapping is supplied separately from trusted
//! controller state and is never inferred from `workload_id` or
//! `artifact_digest`. A production credential issuer, provider Prepare
//! authority and joined supervisor integration remain open.
//!
//! The trait is synchronous like the original; async callers run it with
//! `tokio::task::spawn_blocking` when a backend blocks.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

/// Workload ID: 1 to 128 bytes of `[A-Za-z0-9._-]`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct WorkloadId(String);

impl WorkloadId {
    pub fn parse(value: impl Into<String>) -> Result<Self, WorkloadError> {
        let value = value.into();
        if crate::naming::valid_request_id(&value) {
            Ok(Self(value))
        } else {
            Err(WorkloadError::Invalid("workload id"))
        }
    }

    /// The workload of one capability generation.
    pub fn for_generation(capability: &str, generation: u64) -> Result<Self, WorkloadError> {
        Self::parse(format!("capability.{capability}.{generation}"))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BackendKind {
    NativeProcess,
    OciContainer,
    VirtualMachine,
    Wasm,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DesiredPhase {
    Running,
    Stopped,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ObservedPhase {
    Absent,
    Running,
    Stopped,
    Failed,
    /// The backend cannot prove whether a previous owner still exists; no
    /// replacement may be started.
    Lost,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FailureCode {
    BackendUnavailable,
    InvalidArtifact,
    ResourceDenied,
    StartFailed,
    StopFailed,
    ProcessExited,
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkloadCapability {
    TrustedArtifactVerification,
    ProcessTreeContainment,
    CpuMemoryLimits,
    FilesystemIsolation,
    NetworkIsolation,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EnforcementLevel {
    Hard,
    BestEffort,
    ObservedOnly,
    Unsupported,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkloadRequirements {
    pub version: u32,
    #[serde(default)]
    pub require_hard: BTreeSet<WorkloadCapability>,
}

impl Default for WorkloadRequirements {
    fn default() -> Self {
        Self {
            version: 1,
            require_hard: BTreeSet::new(),
        }
    }
}

/// Enforcement a backend actually provides. Empty by default, so a backend
/// cannot satisfy hard requirements by omission.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BackendCapabilities {
    enforcement: BTreeMap<WorkloadCapability, EnforcementLevel>,
}

impl BackendCapabilities {
    pub fn declare(&mut self, capability: WorkloadCapability, enforcement: EnforcementLevel) {
        self.enforcement.insert(capability, enforcement);
    }

    pub fn enforcement(&self, capability: WorkloadCapability) -> EnforcementLevel {
        self.enforcement
            .get(&capability)
            .copied()
            .unwrap_or(EnforcementLevel::Unsupported)
    }
}

/// Desired state of one workload.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkloadDesired {
    pub id: WorkloadId,
    pub revision: u64,
    pub backend: BackendKind,
    pub phase: DesiredPhase,
    pub artifact_digest: String,
    #[serde(default)]
    pub requirements: WorkloadRequirements,
    #[serde(default)]
    pub admission_reservation_id: Option<String>,
}

/// What the backend observed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkloadObserved {
    pub phase: ObservedPhase,
    pub applied_revision: Option<u64>,
    pub failure: Option<FailureCode>,
}

impl WorkloadObserved {
    pub fn absent() -> Self {
        Self {
            phase: ObservedPhase::Absent,
            applied_revision: None,
            failure: None,
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum WorkloadError {
    #[error("io: {0}")]
    Io(#[from] std::io::Error),
    #[error("invalid {0}")]
    Invalid(&'static str),
    #[error("backend: {0}")]
    Backend(String),
    #[error("workload is lost; no replacement may start")]
    Lost,
    #[error("requirement {0:?} is not enforced by this backend")]
    RequirementsUnsatisfied(WorkloadCapability),
    #[error("missing workload")]
    MissingWorkload,
}

/// Launch secret for one generation: the socket and launch handle the
/// worker receives as `OZMA_CAPABILITY_SOCKET` and
/// `OZMA_CAPABILITY_LAUNCH_HANDLE`. Never logged, never on a command line.
#[derive(Clone)]
pub struct LaunchSecret {
    pub environment: Vec<(String, String)>,
}

impl std::fmt::Debug for LaunchSecret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("LaunchSecret(..)")
    }
}

/// The OzmaOS-shaped workload lifecycle.
pub trait WorkloadBackend {
    fn capabilities(&self) -> BackendCapabilities {
        BackendCapabilities::default()
    }
    fn inspect(&mut self, id: &WorkloadId) -> Result<WorkloadObserved, WorkloadError>;
    fn apply(&mut self, desired: &WorkloadDesired) -> Result<(), WorkloadError>;
    /// Provide one-shot launch authority before `apply` starts the workload.
    /// Backends that cannot deliver it must fail closed.
    fn prepare_launch(
        &mut self,
        id: &WorkloadId,
        secret: LaunchSecret,
    ) -> Result<(), WorkloadError> {
        let _ = (id, secret);
        Err(WorkloadError::Backend(
            "backend does not support capability launch delivery".into(),
        ))
    }
    /// Drop an unconsumed launch grant after a failed or cancelled start.
    fn cancel_launch(&mut self, _id: &WorkloadId) -> Result<(), WorkloadError> {
        Err(WorkloadError::Backend(
            "backend does not support capability launch cancellation".into(),
        ))
    }
}

/// Desired record for a capability generation.
pub fn desired_for(
    capability: &str,
    generation: u64,
    artifact_digest: &str,
    phase: DesiredPhase,
    revision: u64,
) -> Result<WorkloadDesired, WorkloadError> {
    if artifact_digest.len() != 64 || !artifact_digest.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(WorkloadError::Invalid("artifact digest"));
    }
    Ok(WorkloadDesired {
        id: WorkloadId::for_generation(capability, generation)?,
        revision,
        backend: BackendKind::NativeProcess,
        phase,
        artifact_digest: artifact_digest.to_string(),
        requirements: WorkloadRequirements::default(),
        admission_reservation_id: None,
    })
}

/// In-memory backend for tests: records desired state and reports it as
/// observed. Starts nothing. Advertises no enforcement.
#[derive(Debug, Default)]
pub struct InMemoryBackend {
    desired: BTreeMap<WorkloadId, WorkloadDesired>,
    launched: BTreeMap<WorkloadId, usize>,
    secrets: BTreeSet<WorkloadId>,
}

impl InMemoryBackend {
    pub fn new() -> Self {
        Self::default()
    }

    /// How many times `apply` moved a workload to running.
    pub fn starts(&self, id: &WorkloadId) -> usize {
        self.launched.get(id).copied().unwrap_or(0)
    }

    pub fn has_secret(&self, id: &WorkloadId) -> bool {
        self.secrets.contains(id)
    }
}

impl WorkloadBackend for InMemoryBackend {
    fn inspect(&mut self, id: &WorkloadId) -> Result<WorkloadObserved, WorkloadError> {
        Ok(match self.desired.get(id) {
            None => WorkloadObserved::absent(),
            Some(d) => WorkloadObserved {
                phase: match d.phase {
                    DesiredPhase::Running => ObservedPhase::Running,
                    DesiredPhase::Stopped => ObservedPhase::Stopped,
                },
                applied_revision: Some(d.revision),
                failure: None,
            },
        })
    }

    fn apply(&mut self, desired: &WorkloadDesired) -> Result<(), WorkloadError> {
        for r in &desired.requirements.require_hard {
            if self.capabilities().enforcement(*r) != EnforcementLevel::Hard {
                return Err(WorkloadError::RequirementsUnsatisfied(*r));
            }
        }
        if let Some(old) = self.desired.get(&desired.id) {
            if desired.revision <= old.revision {
                return Err(WorkloadError::Invalid("revision must increase"));
            }
        }
        let was_running = self
            .desired
            .get(&desired.id)
            .is_some_and(|d| d.phase == DesiredPhase::Running);
        if desired.phase == DesiredPhase::Running && !was_running {
            *self.launched.entry(desired.id.clone()).or_default() += 1;
        }
        self.desired.insert(desired.id.clone(), desired.clone());
        Ok(())
    }

    fn prepare_launch(
        &mut self,
        id: &WorkloadId,
        _secret: LaunchSecret,
    ) -> Result<(), WorkloadError> {
        self.secrets.insert(id.clone());
        Ok(())
    }

    fn cancel_launch(&mut self, id: &WorkloadId) -> Result<(), WorkloadError> {
        self.secrets.remove(id);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct BackendWithoutLaunchSupport;

    impl WorkloadBackend for BackendWithoutLaunchSupport {
        fn inspect(&mut self, _id: &WorkloadId) -> Result<WorkloadObserved, WorkloadError> {
            Ok(WorkloadObserved::absent())
        }

        fn apply(&mut self, _desired: &WorkloadDesired) -> Result<(), WorkloadError> {
            Ok(())
        }
    }

    #[test]
    fn launch_operations_fail_closed_by_default() {
        let mut backend = BackendWithoutLaunchSupport;
        let id = WorkloadId::parse("capability.test.1").unwrap();
        let secret = LaunchSecret {
            environment: vec![],
        };
        assert!(matches!(
            backend.prepare_launch(&id, secret),
            Err(WorkloadError::Backend(_))
        ));
        assert!(matches!(
            backend.cancel_launch(&id),
            Err(WorkloadError::Backend(_))
        ));
    }

    #[test]
    fn in_memory_lifecycle() {
        let mut b = InMemoryBackend::new();
        let d = desired_for("audio", 3, &"a".repeat(64), DesiredPhase::Running, 1).unwrap();
        assert_eq!(b.inspect(&d.id).unwrap(), WorkloadObserved::absent());
        b.prepare_launch(
            &d.id,
            LaunchSecret {
                environment: vec![],
            },
        )
        .unwrap();
        b.apply(&d).unwrap();
        assert_eq!(b.inspect(&d.id).unwrap().phase, ObservedPhase::Running);
        assert_eq!(b.starts(&d.id), 1);
        assert!(b.apply(&d).is_err(), "stale revision");
        let mut stop = d.clone();
        stop.phase = DesiredPhase::Stopped;
        stop.revision = 2;
        b.apply(&stop).unwrap();
        assert_eq!(b.inspect(&d.id).unwrap().phase, ObservedPhase::Stopped);
        let mut hard = stop.clone();
        hard.revision = 3;
        hard.requirements
            .require_hard
            .insert(WorkloadCapability::ProcessTreeContainment);
        assert!(matches!(
            b.apply(&hard),
            Err(WorkloadError::RequirementsUnsatisfied(_))
        ));
        b.cancel_launch(&d.id).unwrap();
        assert!(!b.has_secret(&d.id));
    }
}
