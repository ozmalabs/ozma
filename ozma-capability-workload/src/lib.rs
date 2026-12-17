// SPDX-License-Identifier: AGPL-3.0-only
//! Self-supervising workload backend for process capabilities on
//! conventional hosts (plan node B4).
//!
//! Two layers:
//!
//! * [`NativeProcessBackend`] implements
//!   [`ozma_capability::workload::WorkloadBackend`] (the OzmaOS-shaped
//!   `capabilities` / `inspect` / `apply` / `prepare_launch` trait). It spawns
//!   workers from locally registered [`LaunchSpec`]s, keeps a durable
//!   per-instance journal under the controller state dir, verifies process
//!   identity by PID, start time and boot ID, and fences (SIGTERM, SIGKILL,
//!   wait) before anything replaces a worker. It is synchronous like the
//!   trait.
//! * [`Supervisor`] is the async process manager on top: launch, readiness
//!   through the host lifecycle (`hello`, then register/health/serve),
//!   exit and connection-loss detection, restart with backoff and a restart
//!   budget, re-adoption of running workers after a controller restart, and
//!   status reporting. Backend calls run on `spawn_blocking`.
//!
//! One process manager owns each instance: the state dir is locked
//! exclusively, so two controllers cannot supervise the same workers.
//! Under OzmaOS the controller does not use this crate; it submits workloads
//! to `ozmad` (plan node O1) through the same trait.

pub mod cgroup;
pub mod journal;
pub mod logs;
pub mod native;
#[cfg(unix)]
pub mod ozmad;
pub mod proc;
pub mod report;
pub mod spec;
pub mod supervisor;

pub use cgroup::CgroupMode;
pub use logs::LogPolicy;
pub use native::{NativeConfig, NativeProcessBackend};
#[cfg(unix)]
pub use ozmad::{
    O1ControlGrantSource, O1ControlToken, O1Operation, OzmadWorkloadBackend,
    OzmadWorkloadBinding, QualifiedRef,
};
pub use report::{CapabilityReport, EnforcementMode, EvidenceLevel};
pub use spec::{LaunchRegistry, LaunchSpec, Limits, WorkerUser};
pub use supervisor::{
    InstanceState, InstanceStatus, RestartPolicy, Supervisor, ProcessSupervisorBackend, SupervisorConfig, SupervisorError,
    SupervisorEvent,
};

pub(crate) fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}
