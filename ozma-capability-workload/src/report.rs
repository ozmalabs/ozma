// SPDX-License-Identifier: AGPL-3.0-only
//! Capability inventory per the native host adapter contract
//! (`ozmaos/docs/native-host-adapter-contract.md`): each entry names the
//! adapter, backend, enforcement, persistence boundary and evidence level.
//! Best-effort process separation is never reported as hard isolation, and
//! a limit that is configured but not enforced is reported as such.

use std::path::PathBuf;

use ozma_capability::workload::{BackendKind, EnforcementLevel, WorkloadCapability};
use serde::Serialize;

pub const ADAPTER: &str = "ozma-capability-workload/native-process";

/// How workers are contained.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case", tag = "mode")]
pub enum EnforcementMode {
    /// Each worker in its own cgroup v2 leaf under `base`.
    Cgroup2 { base: PathBuf, controllers: Vec<String> },
    /// Dedicated process group per worker; `reason` says why not cgroup v2.
    ProcessGroup { reason: String },
    /// No native supervision on this OS.
    Unsupported { reason: String },
}

/// Evidence labels of the native host adapter contract.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum EvidenceLevel {
    ModelTested,
    NativeHostTested,
    HostQualified,
}

/// Which crash boundary the backend's state survives.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PersistenceBoundary {
    /// Desired/observed records are fsync'd per transition and survive a
    /// controller crash or restart.
    pub journal_survives_controller_restart: bool,
    /// Workers keep running across a controller restart (they are in their
    /// own process group or cgroup leaf), as long as the controller's own
    /// service manager does not kill them with it.
    pub workers_survive_controller_restart: bool,
    /// Records carry the boot ID; nothing survives a host reboot, and a
    /// record from another boot is treated as exited.
    pub survives_host_reboot: bool,
    /// Request receipts are the capability's own; this backend keeps none.
    pub receipts: &'static str,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ReportEntry {
    pub capability: WorkloadCapability,
    pub enforcement: EnforcementLevel,
    pub mechanism: String,
    pub caveat: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CapabilityReport {
    pub adapter: &'static str,
    pub backend: BackendKind,
    pub os: &'static str,
    pub mode: EnforcementMode,
    pub entries: Vec<ReportEntry>,
    pub persistence: PersistenceBoundary,
    /// `None` when nothing was executed on this OS.
    pub evidence: Option<EvidenceLevel>,
}

impl CapabilityReport {
    pub fn enforcement(&self, capability: WorkloadCapability) -> EnforcementLevel {
        self.entries
            .iter()
            .find(|e| e.capability == capability)
            .map(|e| e.enforcement)
            .unwrap_or(EnforcementLevel::Unsupported)
    }
}
