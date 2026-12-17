// SPDX-License-Identifier: AGPL-3.0-only
//! The native process backend behind
//! [`ozma_capability::workload::WorkloadBackend`].
//!
//! Linux: workers are spawned from registered [`LaunchSpec`]s into a
//! dedicated process group (and a cgroup v2 leaf when the controller has a
//! delegated subtree), with a cleared environment plus an allowlist, stdin
//! closed, stdout/stderr appended to a bounded log, and the launch secret
//! only in the environment. A start barrier holds the child before `exec`
//! until its PID and start time are journaled (and it is placed in its
//! cgroup), so no worker runs unrecorded: if the controller dies in between,
//! the child sees the barrier close and exits without executing.
//!
//! Ownership is proved by PID + start time + boot ID (and leaf membership in
//! cgroup mode); the launch handle is then proved by the worker itself when
//! it binds to the host again. A process is signalled only after its
//! identity matches a record this backend wrote. When the leader is gone but
//! its process group lingers and continuity cannot be shown (the PID was
//! not reaped by this process), the record becomes `uncertain` and no
//! replacement starts.
//!
//! Other OSes: the type exists and reports every capability as
//! unsupported; `apply` refuses to start anything.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::time::Duration;

use ozma_capability::workload::{
    BackendCapabilities, BackendKind, DesiredPhase, EnforcementLevel, FailureCode, LaunchSecret,
    ObservedPhase, WorkloadBackend, WorkloadCapability, WorkloadDesired, WorkloadError, WorkloadId,
    WorkloadObserved,
};
use tracing::{info, warn};

use crate::cgroup::{CgroupMode, CgroupTree};
use crate::journal::{Record, RecordState, Secret, StateDir, FORMAT};
use crate::logs::LogPolicy;
use crate::report::{
    CapabilityReport, EnforcementMode, EvidenceLevel, PersistenceBoundary, ReportEntry, ADAPTER,
};
use crate::spec::{LaunchRegistry, LaunchSpec};

/// Backend configuration.
#[derive(Debug, Clone)]
pub struct NativeConfig {
    /// Controller state directory; the backend uses and locks it.
    pub state_dir: PathBuf,
    pub cgroup: CgroupMode,
    pub log: LogPolicy,
    /// SIGTERM → SIGKILL.
    pub stop_grace: Duration,
    /// After SIGKILL, how long to wait for confirmed exit.
    pub kill_wait: Duration,
}

impl NativeConfig {
    pub fn new(state_dir: impl Into<PathBuf>) -> Self {
        Self {
            state_dir: state_dir.into(),
            cgroup: CgroupMode::Auto,
            log: LogPolicy::default(),
            stop_grace: Duration::from_secs(5),
            kill_wait: Duration::from_secs(5),
        }
    }
}

/// A workload as the backend sees it, without secrets.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkloadView {
    pub id: WorkloadId,
    pub capability: String,
    pub generation: u64,
    pub state: RecordState,
    pub desired: DesiredPhase,
    pub pid: Option<u32>,
    pub cgroup: Option<PathBuf>,
    pub exit_code: Option<i32>,
}

/// Result of looking for a running worker of a capability to adopt.
#[derive(Debug)]
pub enum Claim {
    /// Nothing live is recorded.
    None,
    /// The recorded process is alive and is ours by PID, start time, boot
    /// and group (and leaf). Its launch handle still has to be proved by the
    /// worker binding to the host.
    Verified {
        id: WorkloadId,
        generation: u64,
        artifact_digest: String,
        launch_handle: String,
        pid: u32,
        /// The generation reached `register` before the restart.
        registered: bool,
    },
    /// Ownership or termination cannot be established; no replacement may
    /// start.
    Lost { id: WorkloadId, reason: String },
}

/// Observed process state after a refresh.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Exit {
    Running,
    Exited(Option<i32>),
    Uncertain,
}

/// Capability (`capability.<id>.<generation>`) and generation of a workload ID.
pub fn parse_workload_id(id: &WorkloadId) -> Result<(String, u64), WorkloadError> {
    let rest = id
        .as_str()
        .strip_prefix("capability.")
        .ok_or(WorkloadError::Invalid("workload id"))?;
    let (cap, gen) = rest.rsplit_once('.').ok_or(WorkloadError::Invalid("workload id"))?;
    let gen = gen.parse().map_err(|_| WorkloadError::Invalid("workload generation"))?;
    if cap.is_empty() {
        return Err(WorkloadError::Invalid("workload id"));
    }
    Ok((cap.to_string(), gen))
}

/// The native process backend.
pub struct NativeProcessBackend {
    dir: StateDir,
    config: NativeConfig,
    registry: LaunchRegistry,
    tree: Option<CgroupTree>,
    fallback_reason: String,
    records: BTreeMap<WorkloadId, Record>,
    #[cfg(target_os = "linux")]
    children: BTreeMap<WorkloadId, std::process::Child>,
    secrets: BTreeMap<WorkloadId, LaunchSecret>,
    spawns: BTreeMap<String, u64>,
    boot_id: String,
}

impl std::fmt::Debug for NativeProcessBackend {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NativeProcessBackend")
            .field("state_dir", &self.dir.root())
            .field("cgroup", &self.tree.as_ref().map(|t| &t.base))
            .field("workloads", &self.records.len())
            .finish()
    }
}

impl NativeProcessBackend {
    /// Lock the state dir, load the journal and detect containment. Starts
    /// and signals nothing; recorded workers are reconciled when the
    /// supervisor claims or fences them.
    pub fn open(config: NativeConfig, registry: LaunchRegistry) -> Result<Self, WorkloadError> {
        let dir = StateDir::open(&config.state_dir)?;
        let records = dir.load()?;
        let (tree, fallback_reason) = match crate::cgroup::detect(&config.cgroup) {
            Ok(mut t) => {
                let root = std::fs::canonicalize(dir.root()).unwrap_or_else(|_| dir.root().to_path_buf());
                t.owner = sha256_hex(root.as_os_str().as_encoded_bytes())[..12].to_string();
                (Some(t), String::new())
            }
            Err(reason) => (None, reason),
        };
        #[cfg(target_os = "linux")]
        let boot_id = crate::proc::boot_id()?;
        #[cfg(not(target_os = "linux"))]
        let boot_id = String::new();
        if let Some(t) = &tree {
            info!(base = %t.base.display(), controllers = ?t.controllers, "workload backend: cgroup v2 containment");
        } else {
            info!(reason = %fallback_reason, "workload backend: process groups (best effort)");
        }
        Ok(Self {
            dir,
            config,
            registry,
            tree,
            fallback_reason,
            records,
            #[cfg(target_os = "linux")]
            children: BTreeMap::new(),
            secrets: BTreeMap::new(),
            spawns: BTreeMap::new(),
            boot_id,
        })
    }

    pub fn state_dir(&self) -> &std::path::Path {
        self.dir.root()
    }

    pub fn log_dir(&self) -> PathBuf {
        self.dir.logs()
    }

    pub fn log_policy(&self) -> LogPolicy {
        self.config.log
    }

    pub fn config(&self) -> &NativeConfig {
        &self.config
    }

    /// Highest generation recorded by any controller on this state dir.
    pub fn generation_high_water(&self) -> u64 {
        let recorded = self.records.values().map(|r| r.generation).max().unwrap_or(0);
        self.dir.generation_high_water().unwrap_or(0).max(recorded)
    }

    /// Workers this backend instance spawned for a capability.
    pub fn spawns(&self, capability: &str) -> u64 {
        self.spawns.get(capability).copied().unwrap_or(0)
    }

    pub fn view(&self, id: &WorkloadId) -> Option<WorkloadView> {
        self.records.get(id).map(view)
    }

    pub fn views(&self) -> Vec<WorkloadView> {
        self.records.values().map(view).collect()
    }

    pub fn pid(&self, id: &WorkloadId) -> Option<u32> {
        self.records.get(id).and_then(|r| r.pid)
    }

    /// Record durably that a generation reached `register` (the
    /// registration record readmit needs after a controller restart).
    pub fn mark_registered(&mut self, id: &WorkloadId) -> Result<(), WorkloadError> {
        let Some(mut r) = self.records.get(id).cloned() else {
            return Err(WorkloadError::MissingWorkload);
        };
        if r.registered {
            return Ok(());
        }
        r.registered = true;
        self.store(r)
    }

    /// The enforcement this backend gives one launch spec.
    pub fn enforcement_for(&self, spec: Option<&LaunchSpec>, capability: WorkloadCapability) -> EnforcementLevel {
        if !cfg!(target_os = "linux") {
            return EnforcementLevel::Unsupported;
        }
        let dedicated = |s: &LaunchSpec| s.user.is_some_and(|u| u.uid != euid());
        let separated = match spec {
            Some(s) => dedicated(s),
            None => {
                let mut specs = self.registry.iter().peekable();
                specs.peek().is_some() && specs.all(dedicated)
            }
        };
        let level_if = |ok: bool| if ok { EnforcementLevel::Hard } else { EnforcementLevel::BestEffort };
        match capability {
            WorkloadCapability::ProcessTreeContainment => level_if(self.tree.is_some() && separated),
            WorkloadCapability::CpuMemoryLimits => match &self.tree {
                Some(t) if t.controllers.contains("cpu") && t.controllers.contains("memory") => level_if(separated),
                _ => EnforcementLevel::Unsupported,
            },
            // The file is hashed right before exec, by path: a swap between
            // the hash and exec, or modules an interpreter imports, are not
            // covered.
            WorkloadCapability::TrustedArtifactVerification => EnforcementLevel::BestEffort,
            WorkloadCapability::FilesystemIsolation | WorkloadCapability::NetworkIsolation => {
                EnforcementLevel::Unsupported
            }
        }
    }

    /// The capability inventory (native host adapter contract).
    pub fn report(&self) -> CapabilityReport {
        let linux = cfg!(target_os = "linux");
        let mode = if !linux {
            EnforcementMode::Unsupported {
                reason: format!("native process supervision is not implemented on {}", std::env::consts::OS),
            }
        } else if let Some(t) = &self.tree {
            EnforcementMode::Cgroup2 {
                base: t.base.clone(),
                controllers: t.controllers.iter().cloned().collect(),
            }
        } else {
            EnforcementMode::ProcessGroup {
                reason: self.fallback_reason.clone(),
            }
        };
        let mech = |c: WorkloadCapability| -> (String, Option<String>) {
            match (c, &self.tree) {
                (_, _) if !linux => ("none".into(), None),
                (WorkloadCapability::ProcessTreeContainment, Some(_)) => (
                    "cgroup v2 leaf per worker; stop kills the leaf and waits until empty".into(),
                    Some("a worker under the controller's UID can move itself out of its leaf; hard only with a dedicated user".into()),
                ),
                (WorkloadCapability::ProcessTreeContainment, None) => (
                    "dedicated process group; stop signals the group".into(),
                    Some("descendants that call setsid or setpgid escape the group".into()),
                ),
                (WorkloadCapability::CpuMemoryLimits, Some(t)) if t.controllers.contains("memory") => (
                    format!("cgroup v2 controllers {:?} from launch spec limits", t.controllers),
                    Some("manifest v1 has no resource sizes; limits come from local launch specs".into()),
                ),
                (WorkloadCapability::CpuMemoryLimits, _) => (
                    "none".into(),
                    Some("no delegated cgroup subtree with cpu and memory controllers; limits are not applied".into()),
                ),
                (WorkloadCapability::TrustedArtifactVerification, _) => (
                    "SHA-256 of the registered file checked before every start".into(),
                    Some("checked by path before exec; not an fd-pinned or signed-image check".into()),
                ),
                _ => ("none".into(), None),
            }
        };
        let entries = [
            WorkloadCapability::ProcessTreeContainment,
            WorkloadCapability::CpuMemoryLimits,
            WorkloadCapability::TrustedArtifactVerification,
            WorkloadCapability::FilesystemIsolation,
            WorkloadCapability::NetworkIsolation,
        ]
        .into_iter()
        .map(|c| {
            let (mechanism, caveat) = mech(c);
            ReportEntry {
                capability: c,
                enforcement: self.enforcement_for(None, c),
                mechanism,
                caveat,
            }
        })
        .collect();
        CapabilityReport {
            adapter: ADAPTER,
            backend: BackendKind::NativeProcess,
            os: std::env::consts::OS,
            mode,
            entries,
            persistence: PersistenceBoundary {
                journal_survives_controller_restart: true,
                workers_survive_controller_restart: linux,
                survives_host_reboot: false,
                receipts: "capability-owned; the backend keeps no request receipts",
            },
            evidence: linux.then_some(EvidenceLevel::NativeHostTested),
        }
    }

    fn store(&mut self, mut record: Record) -> Result<(), WorkloadError> {
        record.updated_ms = crate::now_ms();
        if record.state.is_terminal() {
            record.launch_handle = None;
        }
        // Keep the in-memory copy even when the write fails, so a lost or
        // uncertain state still blocks replacement in this process.
        let result = self.dir.store(&record);
        self.records.insert(record.workload_id.clone(), record);
        result.map_err(WorkloadError::from)
    }

    /// Delete terminal records of a capability older than `keep_generation`.
    pub fn prune(&mut self, capability: &str, keep_generation: u64) {
        let old: Vec<WorkloadId> = self
            .records
            .values()
            .filter(|r| r.capability == capability && r.generation < keep_generation && r.state.is_terminal())
            .map(|r| r.workload_id.clone())
            .collect();
        for id in old {
            if self.dir.remove(&id).is_ok() {
                self.records.remove(&id);
            }
        }
    }

    /// Rotate a capability's log if it is over its bound.
    pub fn rotate_logs(&self, capability: &str) {
        if let Err(e) = crate::logs::rotate_if_needed(&self.dir.logs(), capability, self.config.log) {
            warn!(capability, %e, "log rotation failed");
        }
    }
}

fn view(r: &Record) -> WorkloadView {
    WorkloadView {
        id: r.workload_id.clone(),
        capability: r.capability.clone(),
        generation: r.generation,
        state: r.state,
        desired: r.desired,
        pid: r.pid,
        cgroup: r.cgroup.clone(),
        exit_code: r.exit_code,
    }
}

fn euid() -> u32 {
    #[cfg(unix)]
    // SAFETY: no preconditions.
    return unsafe { libc::geteuid() };
    #[cfg(not(unix))]
    return u32::MAX;
}

fn sha256_file(path: &std::path::Path) -> std::io::Result<String> {
    use sha2::{Digest, Sha256};
    use std::io::Read;
    let mut f = std::fs::File::open(path)?;
    let mut h = Sha256::new();
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    Ok(h.finalize().iter().map(|b| format!("{b:02x}")).collect())
}

fn sha256_hex(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    Sha256::digest(bytes).iter().map(|b| format!("{b:02x}")).collect()
}

/// Public helper: the digest a launch spec must carry for `path`.
pub fn file_digest(path: impl AsRef<std::path::Path>) -> std::io::Result<String> {
    sha256_file(path.as_ref())
}

fn observed(r: &Record) -> WorkloadObserved {
    let (phase, failure) = match r.state {
        RecordState::Launching | RecordState::Running | RecordState::Stopping => (ObservedPhase::Running, None),
        RecordState::Stopped => (ObservedPhase::Stopped, None),
        RecordState::Exited if r.desired == DesiredPhase::Stopped => (ObservedPhase::Stopped, None),
        RecordState::Exited => (ObservedPhase::Failed, Some(r.failure.unwrap_or(FailureCode::ProcessExited))),
        RecordState::StartFailed => (ObservedPhase::Failed, Some(r.failure.unwrap_or(FailureCode::StartFailed))),
        RecordState::Uncertain => (ObservedPhase::Lost, Some(FailureCode::Unknown)),
    };
    WorkloadObserved {
        phase,
        applied_revision: Some(r.revision),
        failure,
    }
}

impl WorkloadBackend for NativeProcessBackend {
    fn capabilities(&self) -> BackendCapabilities {
        let mut c = BackendCapabilities::default();
        for cap in [
            WorkloadCapability::ProcessTreeContainment,
            WorkloadCapability::CpuMemoryLimits,
            WorkloadCapability::TrustedArtifactVerification,
            WorkloadCapability::FilesystemIsolation,
            WorkloadCapability::NetworkIsolation,
        ] {
            c.declare(cap, self.enforcement_for(None, cap));
        }
        c
    }

    fn inspect(&mut self, id: &WorkloadId) -> Result<WorkloadObserved, WorkloadError> {
        if !self.records.contains_key(id) {
            return Ok(WorkloadObserved::absent());
        }
        self.refresh(id)?;
        Ok(self.records.get(id).map(observed).unwrap_or_else(WorkloadObserved::absent))
    }

    fn apply(&mut self, desired: &WorkloadDesired) -> Result<(), WorkloadError> {
        if desired.backend != BackendKind::NativeProcess {
            return Err(WorkloadError::Backend("native-process backend received another backend kind".into()));
        }
        parse_workload_id(&desired.id)?;
        if let Some(r) = self.records.get(&desired.id) {
            if desired.revision < r.revision || (desired.revision == r.revision && desired.phase != r.desired) {
                return Err(WorkloadError::Invalid("revision must increase"));
            }
            if desired.revision == r.revision {
                // Exact re-apply (lost reply): no second start.
                return Ok(());
            }
        }
        match desired.phase {
            DesiredPhase::Running => {
                if self.records.contains_key(&desired.id) {
                    match self.refresh(&desired.id)? {
                        Exit::Running => {
                            let mut r = self.records[&desired.id].clone();
                            r.revision = desired.revision;
                            r.desired = DesiredPhase::Running;
                            return self.store(r);
                        }
                        Exit::Uncertain => return Err(WorkloadError::Lost),
                        Exit::Exited(_) => {}
                    }
                }
                self.start(desired)
            }
            DesiredPhase::Stopped => {
                let Some(mut r) = self.records.get(&desired.id).cloned() else {
                    return Err(WorkloadError::MissingWorkload);
                };
                r.desired = DesiredPhase::Stopped;
                r.revision = desired.revision;
                self.store(r)?;
                if !self.fence_blocking(&desired.id, RecordState::Stopped)? {
                    return Err(WorkloadError::Lost);
                }
                Ok(())
            }
        }
    }

    fn prepare_launch(&mut self, id: &WorkloadId, secret: LaunchSecret) -> Result<(), WorkloadError> {
        let keys: BTreeSet<&str> = secret.environment.iter().map(|(k, _)| k.as_str()).collect();
        let want: BTreeSet<&str> = [ozma_capability::wire::ENV_SOCKET, ozma_capability::wire::ENV_LAUNCH_HANDLE]
            .into_iter()
            .collect();
        if keys != want || secret.environment.iter().any(|(_, v)| v.is_empty() || v.contains('\0')) {
            return Err(WorkloadError::Invalid("launch secret"));
        }
        self.secrets.insert(id.clone(), secret);
        Ok(())
    }

    fn cancel_launch(&mut self, id: &WorkloadId) -> Result<(), WorkloadError> {
        self.secrets.remove(id);
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Linux implementation.

#[cfg(target_os = "linux")]
mod linux {
    use super::*;
    use crate::cgroup::Leaf;
    use crate::proc;
    use std::io::{self, Read, Write};
    use std::os::fd::{FromRawFd, OwnedFd};
    use std::os::unix::process::CommandExt;
    use std::process::{Command, Stdio};
    use std::time::Instant;

    const POLL: Duration = Duration::from_millis(10);

    impl NativeProcessBackend {
        /// A pidfd for the workload's live process (exit notification).
        pub fn pidfd(&self, id: &WorkloadId) -> Option<OwnedFd> {
            let r = self.records.get(id)?;
            if r.state != RecordState::Running {
                return None;
            }
            proc::pidfd_open(r.pid?)
        }

        /// Refresh one record from the OS. Confirms exit (cleaning up
        /// descendants it can prove are ours) or marks it uncertain.
        pub fn refresh(&mut self, id: &WorkloadId) -> Result<Exit, WorkloadError> {
            let Some(r) = self.records.get(id).cloned() else {
                return Err(WorkloadError::MissingWorkload);
            };
            match r.state {
                RecordState::Uncertain => return Ok(Exit::Uncertain),
                s if s.is_terminal() => return Ok(Exit::Exited(r.exit_code)),
                _ => {}
            }
            let leaf = r.cgroup.clone().map(Leaf::at);
            let (Some(pid), Some(start_time)) = (r.pid, r.start_time) else {
                // Launching with no PID: a previous controller died before
                // release; its child exits at the barrier. Clean the leaf.
                if let Some(l) = &leaf {
                    if !l.kill_and_wait(self.config.kill_wait)? {
                        return self.mark_uncertain(r, "unreleased launch left a populated cgroup");
                    }
                    let _ = l.remove();
                }
                let mut r = r;
                r.state = RecordState::StartFailed;
                r.failure = Some(FailureCode::StartFailed);
                self.store(r)?;
                return Ok(Exit::Exited(None));
            };
            // Our own child: reap through its handle.
            let mut continuity = false;
            let mut code = None;
            let mut alive = match self.children.get_mut(id) {
                Some(child) => match child.try_wait()? {
                    Some(status) => {
                        continuity = true;
                        code = status.code().or_else(|| {
                            use std::os::unix::process::ExitStatusExt;
                            status.signal().map(|s| 128 + s)
                        });
                        false
                    }
                    None => true,
                },
                None => {
                    let same_boot = r.boot_id.as_deref() == Some(self.boot_id.as_str());
                    match proc::stat(pid)? {
                        Some(s) if same_boot && s.start_time == start_time => {
                            if matches!(s.state, 'Z' | 'X' | 'x') {
                                // Our recorded process, exited but not yet
                                // reaped: a child of this process spawned by
                                // an earlier backend instance. Reap it; the
                                // zombie held the PID, so continuity holds.
                                if let Some(c) = proc::reap(pid) {
                                    continuity = true;
                                    code = Some(c);
                                }
                                false
                            } else {
                                true
                            }
                        }
                        _ => false,
                    }
                }
            };
            if alive && r.boot_id.as_deref() != Some(self.boot_id.as_str()) {
                alive = false;
            }
            if alive {
                return Ok(Exit::Running);
            }
            self.children.remove(id);
            // The leader is gone; make sure nothing it started survives.
            if let Some(l) = &leaf {
                if l.populated()? {
                    warn!(workload = id.as_str(), "worker exited; killing what is left in its cgroup");
                    if !l.kill_and_wait(self.config.kill_wait)? {
                        return self.mark_uncertain(r, "cgroup did not empty after SIGKILL");
                    }
                }
                let _ = l.remove();
            } else if r.boot_id.as_deref() == Some(self.boot_id.as_str()) && proc::group_exists(pid) {
                if !continuity {
                    return self.mark_uncertain(r, "leader gone but its process group remains; ownership unprovable");
                }
                proc::signal_group(pid, libc::SIGKILL)?;
                let deadline = Instant::now() + self.config.kill_wait;
                while proc::group_exists(pid) {
                    if Instant::now() > deadline {
                        return self.mark_uncertain(r, "process group did not exit after SIGKILL");
                    }
                    std::thread::sleep(POLL);
                }
            }
            let mut r = r;
            r.state = if r.desired == DesiredPhase::Stopped || r.state == RecordState::Stopping {
                RecordState::Stopped
            } else {
                RecordState::Exited
            };
            r.exit_code = code;
            if r.state == RecordState::Exited {
                r.failure = Some(FailureCode::ProcessExited);
            }
            info!(workload = id.as_str(), pid, ?code, state = ?r.state, "worker exit confirmed");
            self.store(r)?;
            Ok(Exit::Exited(code))
        }

        /// Give up on confirming termination: the record becomes uncertain.
        pub fn give_up(&mut self, id: &WorkloadId, reason: &str) -> Result<(), WorkloadError> {
            let r = self.records.get(id).cloned().ok_or(WorkloadError::MissingWorkload)?;
            if r.may_be_live() {
                self.mark_uncertain(r, reason)?;
            }
            Ok(())
        }

        fn mark_uncertain(&mut self, mut r: Record, reason: &str) -> Result<Exit, WorkloadError> {
            warn!(workload = r.workload_id.as_str(), pid = ?r.pid, reason, "workload is uncertain; no replacement may start");
            r.state = RecordState::Uncertain;
            r.failure = Some(FailureCode::Unknown);
            self.store(r)?;
            Ok(Exit::Uncertain)
        }

        /// Send a signal to a verified live worker (its leaf, or its group).
        pub fn signal(&mut self, id: &WorkloadId, signal: i32) -> Result<Exit, WorkloadError> {
            let state = self.refresh(id)?;
            if state != Exit::Running {
                return Ok(state);
            }
            let r = &self.records[id];
            let pid = r.pid.ok_or(WorkloadError::MissingWorkload)?;
            match r.cgroup.clone() {
                Some(p) => {
                    Leaf::at(p).signal(signal)?;
                    // The leader's group too, in case it was moved out.
                    proc::signal_group(pid, signal)?;
                }
                None => proc::signal_group(pid, signal)?,
            }
            Ok(Exit::Running)
        }

        /// Mark a workload as being stopped (journaled before signals).
        pub fn begin_stop(&mut self, id: &WorkloadId, requested: bool) -> Result<(), WorkloadError> {
            let Some(mut r) = self.records.get(id).cloned() else {
                return Err(WorkloadError::MissingWorkload);
            };
            if r.state == RecordState::Running || r.state == RecordState::Launching {
                if requested {
                    r.state = RecordState::Stopping;
                    r.desired = DesiredPhase::Stopped;
                }
                self.store(r)?;
            }
            Ok(())
        }

        /// SIGTERM, wait `stop_grace`, SIGKILL, wait `kill_wait`. Returns
        /// whether termination was confirmed; if not, the record is
        /// uncertain. Blocking.
        pub fn fence_blocking(&mut self, id: &WorkloadId, terminal: RecordState) -> Result<bool, WorkloadError> {
            self.begin_stop(id, terminal == RecordState::Stopped)?;
            for (signal, wait) in [(libc::SIGTERM, self.config.stop_grace), (libc::SIGKILL, self.config.kill_wait)] {
                if self.signal(id, signal)? != Exit::Running {
                    return Ok(self.refresh(id)? != Exit::Uncertain);
                }
                let deadline = Instant::now() + wait;
                while Instant::now() < deadline {
                    std::thread::sleep(POLL);
                    match self.refresh(id)? {
                        Exit::Running => {}
                        Exit::Exited(_) => return Ok(true),
                        Exit::Uncertain => return Ok(false),
                    }
                }
            }
            let r = self.records[id].clone();
            self.mark_uncertain(r, "worker did not exit after SIGKILL")?;
            Ok(false)
        }

        /// Find a recorded running worker of `capability` to adopt. Older
        /// live generations are fenced; exited ones are confirmed.
        /// Blocking (may fence).
        pub fn claim(&mut self, capability: &str) -> Result<Claim, WorkloadError> {
            let mut ids: Vec<(u64, WorkloadId)> = self
                .records
                .values()
                .filter(|r| r.capability == capability && r.may_be_live())
                .map(|r| (r.generation, r.workload_id.clone()))
                .collect();
            ids.sort_by_key(|(g, _)| std::cmp::Reverse(*g));
            let mut claim = Claim::None;
            for (generation, id) in ids {
                let state = self.refresh(&id)?;
                if state == Exit::Uncertain {
                    return Ok(Claim::Lost {
                        id,
                        reason: "a recorded worker's termination or ownership cannot be established".into(),
                    });
                }
                if state != Exit::Running {
                    continue;
                }
                let r = self.records[&id].clone();
                let verified = r.pid.is_some_and(|pid| self.owns(&r, pid))
                    && r.desired == DesiredPhase::Running
                    && r.launch_handle.is_some()
                    && matches!(claim, Claim::None);
                if verified {
                    claim = Claim::Verified {
                        id: id.clone(),
                        generation,
                        artifact_digest: r.artifact_digest.clone(),
                        launch_handle: r.launch_handle.clone().map(|s| s.0).unwrap_or_default(),
                        pid: r.pid.unwrap_or_default(),
                        registered: r.registered,
                    };
                } else {
                    warn!(workload = id.as_str(), pid = ?r.pid, "fencing a recorded worker that cannot be adopted");
                    if !self.fence_blocking(&id, RecordState::Exited)? {
                        return Ok(Claim::Lost {
                            id,
                            reason: "a recorded worker did not exit after SIGKILL".into(),
                        });
                    }
                }
            }
            Ok(claim)
        }

        /// Identity checks beyond PID + start time: the worker leads its own
        /// group, and sits in its recorded leaf.
        fn owns(&self, r: &Record, pid: u32) -> bool {
            let Ok(Some(stat)) = proc::stat(pid) else { return false };
            if stat.pgid != pid as i32 {
                return false;
            }
            match &r.cgroup {
                Some(p) => Leaf::at(p.clone()).contains(pid),
                None => true,
            }
        }

        /// Fence every live recorded worker whose capability is not in
        /// `keep`. Returns the workloads fenced. Blocking.
        pub fn fence_unclaimed(&mut self, keep: &BTreeSet<String>) -> Result<Vec<WorkloadId>, WorkloadError> {
            let ids: Vec<WorkloadId> = self
                .records
                .values()
                .filter(|r| !keep.contains(&r.capability) && r.may_be_live() && r.state != RecordState::Uncertain)
                .map(|r| r.workload_id.clone())
                .collect();
            let mut fenced = Vec::new();
            for id in ids {
                if self.refresh(&id)? == Exit::Running {
                    self.fence_blocking(&id, RecordState::Exited)?;
                    fenced.push(id);
                }
            }
            Ok(fenced)
        }

        pub(super) fn start(&mut self, desired: &WorkloadDesired) -> Result<(), WorkloadError> {
            let (capability, generation) = parse_workload_id(&desired.id)?;
            let mut record = Record {
                format: FORMAT,
                workload_id: desired.id.clone(),
                capability: capability.clone(),
                generation,
                revision: desired.revision,
                artifact_digest: desired.artifact_digest.to_ascii_lowercase(),
                desired: DesiredPhase::Running,
                state: RecordState::Launching,
                pid: None,
                start_time: None,
                boot_id: Some(self.boot_id.clone()),
                cgroup: None,
                launch_handle: None,
                socket: None,
                exit_code: None,
                failure: None,
                updated_ms: 0,
                registered: false,
            };
            let fail = |this: &mut Self, mut record: Record, code: FailureCode, e: WorkloadError| {
                record.state = RecordState::StartFailed;
                record.failure = Some(code);
                let _ = this.store(record);
                Err(e)
            };
            let Some(spec) = self.registry.get(&desired.artifact_digest).cloned() else {
                return fail(self, record, FailureCode::InvalidArtifact, WorkloadError::Backend("artifact is not locally registered".into()));
            };
            for r in &desired.requirements.require_hard {
                if self.enforcement_for(Some(&spec), *r) != EnforcementLevel::Hard {
                    return fail(self, record, FailureCode::ResourceDenied, WorkloadError::RequirementsUnsatisfied(*r));
                }
            }
            if let Some(u) = spec.user {
                if u.uid != euid() && euid() != 0 {
                    return fail(
                        self,
                        record,
                        FailureCode::ResourceDenied,
                        WorkloadError::Backend("a dedicated worker user needs a privileged controller".into()),
                    );
                }
            }
            match sha256_file(&spec.verify) {
                Ok(d) if d == spec.digest => {}
                Ok(_) => {
                    return fail(self, record, FailureCode::InvalidArtifact, WorkloadError::Backend("artifact digest mismatch".into()))
                }
                Err(e) => return fail(self, record, FailureCode::InvalidArtifact, e.into()),
            }
            let Some(secret) = self.secrets.get(&desired.id).cloned() else {
                return fail(self, record, FailureCode::StartFailed, WorkloadError::Invalid("no launch secret prepared"));
            };
            // Singleton: never two live generations of one capability.
            let others: Vec<WorkloadId> = self
                .records
                .values()
                .filter(|r| r.capability == capability && r.workload_id != desired.id && r.may_be_live())
                .map(|r| r.workload_id.clone())
                .collect();
            for other in others {
                match self.refresh(&other)? {
                    Exit::Exited(_) => {}
                    Exit::Uncertain => return Err(WorkloadError::Lost),
                    Exit::Running => {
                        return Err(WorkloadError::Backend(format!(
                            "{} is live; fence it before starting a replacement",
                            other.as_str()
                        )))
                    }
                }
            }
            let env = |k: &str| secret.environment.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone());
            record.launch_handle = env(ozma_capability::wire::ENV_LAUNCH_HANDLE).map(Secret);
            record.socket = env(ozma_capability::wire::ENV_SOCKET);
            let high = self.generation_high_water().max(generation);
            self.dir.set_generation_high_water(high)?;
            self.store(record.clone())?;

            // Containment.
            let leaf = match &self.tree {
                Some(t) => match t.create_leaf(desired.id.as_str()) {
                    Ok(l) => {
                        if !spec.limits.is_empty() {
                            match t.apply_limits(&l, &spec.limits) {
                                Ok(applied) => info!(workload = desired.id.as_str(), ?applied, "cgroup limits applied"),
                                Err(e) => {
                                    let _ = l.remove();
                                    return fail(self, record, FailureCode::ResourceDenied, e.into());
                                }
                            }
                        }
                        Some(l)
                    }
                    Err(e) => return fail(self, record, FailureCode::ResourceDenied, e.into()),
                },
                None => None,
            };
            if !spec.limits.is_empty() && leaf.is_none() {
                warn!(workload = desired.id.as_str(), "launch spec has limits but no cgroup controllers; not enforced");
            }
            record.cgroup = leaf.as_ref().map(|l| l.path.clone());

            let log = match crate::logs::open(&self.dir.logs(), &capability) {
                Ok(f) => f,
                Err(e) => return fail(self, record, FailureCode::StartFailed, e.into()),
            };
            let working_dir = match &spec.working_dir {
                Some(w) => w.clone(),
                None => self.dir.run_dir(&capability)?,
            };
            let mut cmd = Command::new(&spec.program);
            cmd.args(&spec.args)
                .env_clear()
                .envs(spec.environment(
                    std::env::vars_os().filter_map(|(k, v)| Some((k.into_string().ok()?, v.into_string().ok()?))),
                ))
                .envs(secret.environment.iter().map(|(k, v)| (k.as_str(), v.as_str())))
                .current_dir(&working_dir)
                .stdin(Stdio::null())
                .stdout(Stdio::from(log.try_clone()?))
                .stderr(Stdio::from(log))
                .process_group(0);
            if let Some(u) = spec.user {
                if u.uid != euid() {
                    cmd.uid(u.uid).gid(u.gid);
                }
            }
            match spawn_held(cmd, |pid| {
                let start_time = proc::stat(pid)?
                    .ok_or_else(|| io::Error::other("child vanished before release"))?
                    .start_time;
                record.pid = Some(pid);
                record.start_time = Some(start_time);
                record.state = RecordState::Running;
                self.store(record.clone()).map_err(io::Error::other)?;
                if let Some(l) = &leaf {
                    l.place(pid)?;
                }
                Ok(())
            }) {
                Ok(child) => {
                    info!(workload = desired.id.as_str(), pid = child.id(), cgroup = ?record.cgroup, "worker spawned");
                    self.children.insert(desired.id.clone(), child);
                    *self.spawns.entry(capability).or_default() += 1;
                    Ok(())
                }
                Err(e) => {
                    if let Some(l) = &leaf {
                        let _ = l.kill_and_wait(self.config.kill_wait);
                        let _ = l.remove();
                    }
                    record.pid = None;
                    fail(self, record, FailureCode::StartFailed, WorkloadError::Backend(format!("spawn: {e}")))
                }
            }
        }
    }

    /// Spawn `cmd` held before `exec`, run `journal(pid)`, then release it.
    /// If `journal` fails the child never executes.
    fn spawn_held(
        mut cmd: Command,
        journal: impl FnOnce(u32) -> io::Result<()>,
    ) -> io::Result<std::process::Child> {
        let (pid_r, pid_w) = pipe()?;
        let (bar_r, bar_w) = pipe()?;
        // SAFETY: the closure uses only getpid, write, read and close on
        // descriptors it owns in the child; all are async-signal-safe.
        unsafe {
            cmd.pre_exec(move || {
                libc::close(pid_r);
                libc::close(bar_w);
                let bytes = (libc::getpid() as u32).to_ne_bytes();
                let n = libc::write(pid_w, bytes.as_ptr().cast(), bytes.len());
                libc::close(pid_w);
                if n != bytes.len() as isize {
                    return Err(io::Error::other("pid handoff"));
                }
                let mut b = 0u8;
                let n = libc::read(bar_r, (&mut b as *mut u8).cast(), 1);
                libc::close(bar_r);
                if n == 1 {
                    Ok(())
                } else {
                    Err(io::Error::new(io::ErrorKind::BrokenPipe, "start barrier closed"))
                }
            });
        }
        // SAFETY: fresh descriptors from pipe2, owned here.
        let mut pid_reader = unsafe { std::fs::File::from_raw_fd(pid_r) };
        let pid_writer = unsafe { OwnedFd::from_raw_fd(pid_w) };
        let bar_reader = unsafe { OwnedFd::from_raw_fd(bar_r) };
        let mut bar_writer = unsafe { std::fs::File::from_raw_fd(bar_w) };
        let spawner = std::thread::Builder::new()
            .name("ozma-workload-spawn".into())
            .spawn(move || {
                let r = cmd.spawn();
                // Unblock the PID read if the child never wrote it.
                drop(pid_writer);
                r
            })?;
        let mut buf = [0u8; 4];
        let read = pid_reader.read_exact(&mut buf);
        drop(bar_reader);
        let journaled = match read {
            Ok(()) => journal(u32::from_ne_bytes(buf)),
            Err(e) => Err(e),
        };
        match journaled {
            Ok(()) => {
                bar_writer.write_all(&[1])?;
                drop(bar_writer);
                spawner.join().map_err(|_| io::Error::other("spawn thread panicked"))?
            }
            Err(e) => {
                // Closing the barrier makes the child exit before exec.
                drop(bar_writer);
                let _ = spawner.join();
                Err(e)
            }
        }
    }

    fn pipe() -> io::Result<(i32, i32)> {
        let mut fds = [-1; 2];
        // SAFETY: two-element out buffer.
        if unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC) } != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok((fds[0], fds[1]))
    }
}

// ---------------------------------------------------------------------------
// Other OSes: compile, report unsupported, start nothing.

#[cfg(not(target_os = "linux"))]
mod other {
    use super::*;

    const UNSUPPORTED: &str = "native process supervision is not implemented on this OS";

    impl NativeProcessBackend {
        pub fn pidfd(&self, _id: &WorkloadId) -> Option<std::convert::Infallible> {
            None
        }

        pub fn refresh(&mut self, id: &WorkloadId) -> Result<Exit, WorkloadError> {
            match self.records.get(id) {
                None => Err(WorkloadError::MissingWorkload),
                Some(r) if r.state.is_terminal() => Ok(Exit::Exited(r.exit_code)),
                Some(_) => Ok(Exit::Uncertain),
            }
        }

        pub fn signal(&mut self, id: &WorkloadId, _signal: i32) -> Result<Exit, WorkloadError> {
            self.refresh(id)
        }

        pub fn begin_stop(&mut self, _id: &WorkloadId, _requested: bool) -> Result<(), WorkloadError> {
            Ok(())
        }

        pub fn give_up(&mut self, _id: &WorkloadId, _reason: &str) -> Result<(), WorkloadError> {
            Ok(())
        }

        pub fn fence_blocking(&mut self, id: &WorkloadId, _terminal: RecordState) -> Result<bool, WorkloadError> {
            Ok(self.refresh(id)? != Exit::Uncertain)
        }

        pub fn claim(&mut self, _capability: &str) -> Result<Claim, WorkloadError> {
            Ok(Claim::None)
        }

        pub fn fence_unclaimed(&mut self, _keep: &BTreeSet<String>) -> Result<Vec<WorkloadId>, WorkloadError> {
            Ok(Vec::new())
        }

        pub(super) fn start(&mut self, _desired: &WorkloadDesired) -> Result<(), WorkloadError> {
            Err(WorkloadError::Backend(UNSUPPORTED.into()))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_workload_ids() {
        let id = WorkloadId::for_generation("org.ozma.audio", 12).unwrap();
        assert_eq!(parse_workload_id(&id).unwrap(), ("org.ozma.audio".to_string(), 12));
        assert!(parse_workload_id(&WorkloadId::parse("other.x.1").unwrap()).is_err());
    }
}
