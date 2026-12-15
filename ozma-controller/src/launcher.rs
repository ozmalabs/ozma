// SPDX-License-Identifier: AGPL-3.0-only
//! Minimal process launcher behind [`WorkloadBackend`].
//!
//! Placeholder for B4's self-supervising backend: it starts and stops one
//! native process per workload and reports what it observes. No restart,
//! no restart budget, no containment. Executables come from a local
//! artifact table keyed by `artifact_digest` (trusted local policy, never
//! from the desired record); the launch secret reaches the worker only
//! through its environment.
//!
//! The child is put in its own process group (a terminal's Ctrl-C reaches
//! the core only, which then stops the worker in order) and gets SIGTERM
//! when the thread that started it exits (`PR_SET_PDEATHSIG`), so call
//! `apply` to start a workload from a thread that lives as long as the core.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use ozma_capability::workload::{
    DesiredPhase, FailureCode, LaunchSecret, ObservedPhase, WorkloadBackend, WorkloadDesired,
    WorkloadError, WorkloadId, WorkloadObserved,
};
use tracing::{info, warn};

/// How to run one artifact.
#[derive(Debug, Clone)]
pub struct ProcessSpec {
    pub program: PathBuf,
    pub args: Vec<OsString>,
    pub cwd: Option<PathBuf>,
    /// Added to the inherited environment.
    pub env: Vec<(OsString, OsString)>,
}

struct Running {
    child: Child,
    revision: u64,
    exited: Option<std::process::ExitStatus>,
}

/// Starts and stops native processes.
pub struct ProcessBackend {
    artifacts: BTreeMap<String, ProcessSpec>,
    secrets: BTreeMap<WorkloadId, LaunchSecret>,
    workloads: BTreeMap<WorkloadId, Running>,
    stop_timeout: Duration,
}

impl ProcessBackend {
    pub fn new(stop_timeout: Duration) -> Self {
        Self {
            artifacts: BTreeMap::new(),
            secrets: BTreeMap::new(),
            workloads: BTreeMap::new(),
            stop_timeout,
        }
    }

    /// Trust `spec` for artifact `digest` (lowercase hex SHA-256).
    pub fn register_artifact(&mut self, digest: &str, spec: ProcessSpec) {
        self.artifacts.insert(digest.to_ascii_lowercase(), spec);
    }

    /// PID of a running workload (diagnostics only; never in records).
    pub fn pid(&self, id: &WorkloadId) -> Option<u32> {
        self.workloads.get(id).filter(|r| r.exited.is_none()).map(|r| r.child.id())
    }

    fn start(&mut self, desired: &WorkloadDesired) -> Result<(), WorkloadError> {
        let spec = self
            .artifacts
            .get(&desired.artifact_digest.to_ascii_lowercase())
            .ok_or(WorkloadError::Invalid("artifact digest has no trusted local entry"))?
            .clone();
        let secret = self.secrets.remove(&desired.id).ok_or(WorkloadError::MissingWorkload)?;
        let mut command = Command::new(&spec.program);
        command.args(&spec.args).stdin(Stdio::null());
        if let Some(cwd) = &spec.cwd {
            command.current_dir(cwd);
        }
        command.envs(spec.env.iter().map(|(k, v)| (k, v)));
        command.envs(secret.environment.iter().map(|(k, v)| (k, v)));
        #[cfg(target_os = "linux")]
        {
            use std::os::unix::process::CommandExt;
            // SAFETY: only async-signal-safe calls between fork and exec.
            unsafe {
                command.pre_exec(|| {
                    if libc::setpgid(0, 0) != 0 {
                        return Err(std::io::Error::last_os_error());
                    }
                    if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM) != 0 {
                        return Err(std::io::Error::last_os_error());
                    }
                    Ok(())
                });
            }
        }
        let child = command.spawn()?;
        info!(workload = desired.id.as_str(), pid = child.id(), "workload started");
        self.workloads.insert(
            desired.id.clone(),
            Running {
                child,
                revision: desired.revision,
                exited: None,
            },
        );
        Ok(())
    }

    fn stop(&mut self, id: &WorkloadId) -> Result<(), WorkloadError> {
        let timeout = self.stop_timeout;
        let Some(running) = self.workloads.get_mut(id) else {
            return Ok(());
        };
        if running.exited.is_some() {
            return Ok(());
        }
        let pid = running.child.id() as libc::pid_t;
        // SAFETY: plain kill(2) on our own child.
        unsafe { libc::kill(pid, libc::SIGTERM) };
        let deadline = Instant::now() + timeout;
        loop {
            if let Some(status) = running.child.try_wait()? {
                running.exited = Some(status);
                info!(workload = id.as_str(), %status, "workload stopped");
                return Ok(());
            }
            if Instant::now() >= deadline {
                warn!(workload = id.as_str(), ?timeout, "workload did not stop after SIGTERM; killing its process group");
                // SAFETY: the child leads its own process group (setpgid above).
                if unsafe { libc::kill(-pid, libc::SIGKILL) } != 0 {
                    running.child.kill()?;
                }
                running.exited = Some(running.child.wait()?);
                return Ok(());
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}

impl WorkloadBackend for ProcessBackend {
    fn inspect(&mut self, id: &WorkloadId) -> Result<WorkloadObserved, WorkloadError> {
        let Some(running) = self.workloads.get_mut(id) else {
            return Ok(WorkloadObserved::absent());
        };
        if running.exited.is_none() {
            running.exited = running.child.try_wait()?;
        }
        Ok(match running.exited {
            None => WorkloadObserved {
                phase: ObservedPhase::Running,
                applied_revision: Some(running.revision),
                failure: None,
            },
            Some(status) if status.success() => WorkloadObserved {
                phase: ObservedPhase::Stopped,
                applied_revision: Some(running.revision),
                failure: None,
            },
            Some(_) => WorkloadObserved {
                phase: ObservedPhase::Failed,
                applied_revision: Some(running.revision),
                failure: Some(FailureCode::ProcessExited),
            },
        })
    }

    fn apply(&mut self, desired: &WorkloadDesired) -> Result<(), WorkloadError> {
        if !desired.requirements.require_hard.is_empty() {
            let first = *desired.requirements.require_hard.iter().next().expect("non-empty");
            return Err(WorkloadError::RequirementsUnsatisfied(first));
        }
        let current = self.inspect(&desired.id)?;
        if current.applied_revision.is_some_and(|r| desired.revision <= r) {
            return Err(WorkloadError::Invalid("revision must increase"));
        }
        match desired.phase {
            DesiredPhase::Running => {
                if current.phase == ObservedPhase::Running {
                    if let Some(r) = self.workloads.get_mut(&desired.id) {
                        r.revision = desired.revision;
                    }
                    return Ok(());
                }
                self.start(desired)
            }
            DesiredPhase::Stopped => {
                self.stop(&desired.id)?;
                if let Some(r) = self.workloads.get_mut(&desired.id) {
                    r.revision = desired.revision;
                }
                Ok(())
            }
        }
    }

    fn prepare_launch(&mut self, id: &WorkloadId, secret: LaunchSecret) -> Result<(), WorkloadError> {
        self.secrets.insert(id.clone(), secret);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ozma_capability::workload::desired_for;

    fn spec(script: &str) -> ProcessSpec {
        ProcessSpec {
            program: "/bin/sh".into(),
            args: vec!["-c".into(), script.into()],
            cwd: None,
            env: vec![],
        }
    }

    #[test]
    fn start_observe_stop() {
        let digest = "b".repeat(64);
        let mut b = ProcessBackend::new(Duration::from_secs(5));
        b.register_artifact(&digest, spec("test \"$SECRET\" = s3 || exit 3; trap 'exit 0' TERM; while :; do sleep 0.05; done"));
        let run = desired_for("legacy", 1, &digest, DesiredPhase::Running, 1).unwrap();
        assert!(matches!(b.apply(&run), Err(WorkloadError::MissingWorkload)), "no secret, no start");
        b.prepare_launch(&run.id, LaunchSecret { environment: vec![("SECRET".into(), "s3".into())] }).unwrap();
        b.apply(&run).unwrap();
        std::thread::sleep(Duration::from_millis(200));
        assert_eq!(b.inspect(&run.id).unwrap().phase, ObservedPhase::Running);
        let mut stop = run.clone();
        stop.phase = DesiredPhase::Stopped;
        stop.revision = 2;
        b.apply(&stop).unwrap();
        assert_eq!(b.inspect(&run.id).unwrap().phase, ObservedPhase::Stopped);
        assert!(b.apply(&stop).is_err(), "stale revision");
    }

    #[test]
    fn exit_is_failure_and_unknown_artifact_refused() {
        let digest = "c".repeat(64);
        let mut b = ProcessBackend::new(Duration::from_secs(1));
        b.register_artifact(&digest, spec("exit 7"));
        let run = desired_for("legacy", 2, &digest, DesiredPhase::Running, 1).unwrap();
        b.prepare_launch(&run.id, LaunchSecret { environment: vec![] }).unwrap();
        b.apply(&run).unwrap();
        std::thread::sleep(Duration::from_millis(300));
        let seen = b.inspect(&run.id).unwrap();
        assert_eq!(seen.phase, ObservedPhase::Failed);
        assert_eq!(seen.failure, Some(FailureCode::ProcessExited));
        let other = desired_for("legacy", 3, &"d".repeat(64), DesiredPhase::Running, 1).unwrap();
        b.prepare_launch(&other.id, LaunchSecret { environment: vec![] }).unwrap();
        assert!(matches!(b.apply(&other), Err(WorkloadError::Invalid(_))));
    }

    #[test]
    fn stop_kills_after_timeout() {
        let digest = "e".repeat(64);
        let mut b = ProcessBackend::new(Duration::from_millis(300));
        b.register_artifact(&digest, spec("trap '' TERM; while :; do sleep 0.05; done"));
        let run = desired_for("legacy", 4, &digest, DesiredPhase::Running, 1).unwrap();
        b.prepare_launch(&run.id, LaunchSecret { environment: vec![] }).unwrap();
        b.apply(&run).unwrap();
        std::thread::sleep(Duration::from_millis(100));
        let mut stop = run.clone();
        stop.phase = DesiredPhase::Stopped;
        stop.revision = 2;
        let started = Instant::now();
        b.apply(&stop).unwrap();
        assert!(started.elapsed() >= Duration::from_millis(300));
        assert_eq!(b.inspect(&run.id).unwrap().phase, ObservedPhase::Failed, "killed");
    }
}
