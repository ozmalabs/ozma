// SPDX-License-Identifier: AGPL-3.0-only
//! The grid capability split out of the legacy controller (plan node P1).
//!
//! Core-local configuration `grid.implementation` selects who serves the
//! fifteen grid routes (`capabilities/grid/manifest.json`, a copy of the
//! K-grid contract):
//!
//! * `legacy`: the Python controller, as in B3. The grid code runs inside
//!   it, owned by the core through the launcher's control path.
//! * `python`: `controller/grid.py` in its own Python worker
//!   (`capabilities/grid-python/`, S-grid), supervised by the workload backend.
//! * `rust`: the `ozma-grid` crate (R-grid.impl), as a supervised process or
//!   attached in process (`grid.rust_mode`).
//!
//! # Routing
//!
//! The edge routes by precedence, the A4.3 rule: the grid manifest's static
//! templates outrank the legacy tail `/{rest:path}` at the first segment,
//! and routes of different shapes never conflict, so loading the grid
//! manifest next to the legacy one passes the set check unchanged. The
//! legacy manifest could not exclude the grid paths instead: the template
//! grammar has no negation, and enumerating every other legacy path would
//! mean a manifest of 900 routes that changes with every controller
//! revision. Paths and methods the grid manifest does not list (`HEAD`,
//! `OPTIONS`, a trailing slash) keep resolving to the legacy tail, as
//! before.
//!
//! While the grid is split out, the legacy controller must not serve grid
//! state either. The launcher replaces `GridService` in `main.py` with a
//! switch that holds no state and answers `503 Grid service not available`
//! (what `build_app(grid=None)` answers) until the core gives it the
//! storage lease; the core does so only when `grid.implementation` is
//! `legacy`. So whatever reaches the legacy app on a grid path finds no
//! second owner.
//!
//! # Switching
//!
//! [`GridManager::switch`] moves the grid between implementations while
//! requests run, with one live owner at every step:
//!
//! 1. close the [`GridGate`]: new grid requests answer `unavailable` (503)
//!    at the edge, so none can reach either implementation;
//! 2. wait for the requests in flight (bounded by the drain timeout); each
//!    ends committed (answered) or `uncertain` (fenced by the old owner's
//!    drain or connection loss), never dropped silently;
//! 3. stop the old owner: release the legacy switch, or drain, unregister
//!    and terminate the worker (supervisor, confirmed exit), or unload the
//!    in-process generation;
//! 4. move the storage lease: a new epoch in the lease marker, so a stale
//!    owner's writes are refused;
//! 5. start the new owner and wait until it serves; then open the gate.
//!
//! Every step is appended to `<state>/grid/owners.jsonl` with what is live
//! at that moment (legacy switch state as the launcher reports it,
//! supervisor status, live workload records, in-process generation). A
//! failed start re-acquires the previous implementation with a new epoch;
//! if that fails too the gate stays closed.

use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{bail, Context};
use bytes::Bytes;
use ozma_capability::host::{CallBody, Host, HttpCall, HttpOutcome, ReplyBody};
use ozma_capability::manifest::{LeaseKind, Manifest, ManifestDocument, Method};
use ozma_capability::routes::{resolve, Resolution, TemplateMatcher};
use ozma_capability::scopes::Scope;
use ozma_capability_workload::supervisor::{InstanceState, InstanceStatus, Supervisor};
use ozma_grid::{EgressGrant, GridCapability, GridConfig, LeaseGrant, LeaseMarker};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::sync::Notify;
use tracing::{info, warn};

pub const GRID_ID: &str = "grid";
/// The K-grid manifest (unsigned source), copied into this crate.
pub const GRID_MANIFEST_SOURCE: &str = include_str!("../capabilities/grid/manifest.json");
/// The Python worker, embedded so the artifact started is the one hashed.
pub const PYTHON_WORKER_SOURCE: &str = include_str!("../capabilities/grid-python/ozma_grid_capability.py");
pub const PYTHON_WORKER_FILE: &str = "ozma_grid_capability.py";
/// Default file name of the Rust worker, next to the controller binary.
pub const RUST_WORKER_FILE: &str = "ozma-grid-capability";
/// Control path of the legacy launcher's grid switch; the edge refuses
/// client requests under `/_ozma/legacy/` and strips client `x-ozma-legacy-*`.
pub const CONTROL_PATH: &str = "/_ozma/legacy/grid";
pub const CONTROL_HEADER: &str = "x-ozma-legacy-control";
pub const DEFAULT_DRAIN_MS: u64 = 30_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Implementation {
    Legacy,
    Python,
    Rust,
}

impl Implementation {
    pub fn as_str(self) -> &'static str {
        match self {
            Implementation::Legacy => "legacy",
            Implementation::Python => "python",
            Implementation::Rust => "rust",
        }
    }
}

impl std::fmt::Display for Implementation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum RustMode {
    #[default]
    Process,
    InProcess,
}

fn default_true() -> bool {
    true
}

fn default_drain() -> u64 {
    DEFAULT_DRAIN_MS
}

/// `grid` section of the core-local configuration.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GridSettings {
    #[serde(default = "default_impl")]
    pub implementation: Implementation,
    #[serde(default)]
    pub rust_mode: RustMode,
    /// The Rust worker binary (default: `ozma-grid-capability` next to the controller).
    #[serde(default)]
    pub rust_worker: Option<PathBuf>,
    /// Interpreter of the Python worker (default `--python`); needs FastAPI,
    /// zeroconf and jsonschema.
    #[serde(default)]
    pub python: Option<PathBuf>,
    /// Directory holding `grid.py` for the Python worker (default `--controller-dir`).
    #[serde(default)]
    pub controller_dir: Option<PathBuf>,
    /// The storage lease `grid` (default `<controller-dir>/grid_data`, the legacy location).
    #[serde(default)]
    pub storage: Option<PathBuf>,
    /// Values for the `grid` settings lease (`grid.name`, `grid.port`).
    #[serde(default)]
    pub settings: BTreeMap<String, Value>,
    /// Egress profiles: name → allowed destinations (see `ozma_grid::EgressGrant`).
    /// Without a `grid-desks` entry the profile allows every destination,
    /// which is what the legacy controller does.
    #[serde(default)]
    pub egress: BTreeMap<String, Vec<String>>,
    /// Grant the shared `udp:5353` port lease (the mDNS announcement).
    #[serde(default = "default_true")]
    pub mdns: bool,
    #[serde(default = "default_drain")]
    pub drain_timeout_ms: u64,
}

fn default_impl() -> Implementation {
    Implementation::Legacy
}

impl Default for GridSettings {
    fn default() -> Self {
        serde_json::from_value(json!({})).expect("defaults")
    }
}

// ── Routes ──────────────────────────────────────────────────────────────

/// A grid route as the edge needs it.
#[derive(Debug, Clone)]
pub struct GridRoute {
    pub id: String,
    pub scope: Scope,
}

/// Which requests resolve to a grid route rather than the legacy tail
/// (the host's resolution over both manifests).
#[derive(Debug, Clone)]
pub struct GridRoutes {
    grid: Arc<Manifest>,
    legacy: Arc<Manifest>,
}

impl GridRoutes {
    pub fn new(grid: Arc<Manifest>, legacy: Arc<Manifest>) -> Self {
        Self { grid, legacy }
    }

    pub fn classify(&self, method: Method, path: &str) -> Option<GridRoute> {
        let candidates = self
            .grid
            .routes
            .iter()
            .enumerate()
            .map(|(i, r)| (Some(i), r.shape()))
            .chain(self.legacy.routes.iter().map(|r| (None, r.shape())));
        match resolve(&TemplateMatcher, candidates, method, path) {
            Resolution::Route(Some(i), _) => {
                let r = &self.grid.routes[i];
                Some(GridRoute {
                    id: r.id.clone(),
                    scope: r.scope.unwrap_or(Scope::Admin),
                })
            }
            _ => None,
        }
    }
}

// ── Manifests ───────────────────────────────────────────────────────────

/// The grid manifest object for one deployment: the contract's manifest
/// with the fields the build step sets (implementation, entrypoint,
/// artifact digest, worker group). Routes, scopes, requirements,
/// resources and dispatch stay as the contract has them.
pub fn manifest_for(implementation: Implementation, mode: RustMode, artifact_sha256: Option<&str>) -> anyhow::Result<Value> {
    let source: Value = serde_json::from_str(GRID_MANIFEST_SOURCE)?;
    let mut m = source.get("manifest").cloned().context("grid manifest source")?;
    let o = m.as_object_mut().context("grid manifest object")?;
    let (kind, entrypoint) = match (implementation, mode) {
        (Implementation::Python, _) => ("python-process", format!("ozma-controller/capabilities/grid-python/{PYTHON_WORKER_FILE}")),
        (Implementation::Rust, RustMode::Process) => ("rust-process", RUST_WORKER_FILE.to_string()),
        (Implementation::Rust, RustMode::InProcess) => ("rust-inproc", "ozma_grid::GridCapability".to_string()),
        (Implementation::Legacy, _) => bail!("the legacy implementation has no grid manifest of its own"),
    };
    o.insert("implementation".into(), json!(kind));
    o.insert("entrypoint".into(), json!(entrypoint));
    match implementation {
        Implementation::Python => {
            o.insert("worker_group".into(), json!("grid"));
        }
        _ => {
            o.remove("worker_group");
        }
    }
    match artifact_sha256 {
        Some(d) => o.insert("artifact_sha256".into(), json!(d)),
        None => o.remove("artifact_sha256"),
    };
    Ok(m)
}

/// An unsigned document (placeholder signature; sign before admission).
pub fn document(manifest: Value) -> anyhow::Result<ManifestDocument> {
    ManifestDocument::from_value(json!({
        "schema": "org.ozma.controller-capability/1",
        "manifest": manifest,
        "signatures": [{"algorithm": "ml-dsa-65", "key_id": "unsigned", "signature": "00"}]
    }))
    .map_err(|e| anyhow::anyhow!("grid manifest: {e}"))
}

/// The leases the core grants a grid instance, from the manifest's
/// resources and core-local policy.
pub fn lease_grant(manifest: &Manifest, settings: &GridSettings, storage: &Path) -> LeaseGrant {
    let mut g = LeaseGrant {
        capability: manifest.id.clone(),
        ..Default::default()
    };
    for r in &manifest.resources {
        match r.kind {
            LeaseKind::Storage => {
                g.storage.insert(r.id.clone(), storage.to_path_buf());
            }
            LeaseKind::Setting => {
                g.settings.insert(r.id.clone(), r.name.clone());
            }
            LeaseKind::Port if settings.mdns || r.name != "udp:5353" => {
                g.ports.insert(r.id.clone(), r.name.clone());
            }
            LeaseKind::Network => {
                let profile = r
                    .egress
                    .as_ref()
                    .and_then(|e| serde_json::to_value(e).ok())
                    .and_then(|v| v.get("profile").and_then(Value::as_str).map(str::to_string))
                    .unwrap_or_default();
                let allow = settings
                    .egress
                    .get(&profile)
                    .cloned()
                    .unwrap_or_else(|| vec!["0.0.0.0/0:*".into(), "::/0:*".into()]);
                g.egress.insert(r.id.clone(), EgressGrant { profile, allow });
            }
            _ => {}
        }
    }
    g
}

// ── Gate ────────────────────────────────────────────────────────────────

#[derive(Debug, Default)]
struct GateState {
    serving: Option<Implementation>,
    inflight: usize,
}

/// Admission of grid requests at the edge: open for one implementation,
/// or closed while the grid moves.
#[derive(Debug, Default)]
pub struct GridGate {
    state: Mutex<GateState>,
    idle: Notify,
}

/// A grid request in flight; leaving it (drop) lets a drain finish.
pub struct Pass {
    gate: Arc<GridGate>,
    pub implementation: Implementation,
}

impl Drop for Pass {
    fn drop(&mut self) {
        let mut s = self.gate.lock();
        s.inflight -= 1;
        if s.inflight == 0 {
            self.gate.idle.notify_waiters();
        }
    }
}

impl GridGate {
    fn lock(&self) -> std::sync::MutexGuard<'_, GateState> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn enter(self: &Arc<Self>) -> Option<Pass> {
        let mut s = self.lock();
        let implementation = s.serving?;
        s.inflight += 1;
        Some(Pass {
            gate: self.clone(),
            implementation,
        })
    }

    pub fn serving(&self) -> Option<Implementation> {
        self.lock().serving
    }

    pub fn inflight(&self) -> usize {
        self.lock().inflight
    }

    pub fn open(&self, implementation: Implementation) {
        self.lock().serving = Some(implementation);
    }

    pub fn close(&self) -> Option<Implementation> {
        self.lock().serving.take()
    }

    /// Wait until no request is in flight or `timeout` passes; the number
    /// still in flight.
    pub async fn drained(&self, timeout: Duration) -> usize {
        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            let notified = self.idle.notified();
            let n = self.inflight();
            if n == 0 {
                return 0;
            }
            if tokio::time::timeout_at(deadline, notified).await.is_err() {
                return self.inflight();
            }
        }
    }
}

// ── Owner journal ───────────────────────────────────────────────────────

/// Who may own grid state right now.
#[derive(Debug, Clone, Serialize)]
pub struct Owners {
    /// The legacy launcher's switch, as it reports it (`None`: no answer).
    pub legacy_grid_active: Option<bool>,
    /// Supervisor status of the grid worker, when one is supervised.
    pub worker: Option<InstanceStatus>,
    /// Workload records of the grid capability that may be live.
    pub live_workloads: Vec<Value>,
    /// Active in-process generation.
    pub in_process_generation: Option<u64>,
    /// Implementations that may hold grid state: at most one.
    pub live: Vec<String>,
    pub gate: Option<Implementation>,
    pub inflight: usize,
}

struct Journal {
    file: std::fs::File,
    seq: u64,
}

impl Journal {
    fn open(path: &Path) -> anyhow::Result<Self> {
        use std::os::unix::fs::OpenOptionsExt;
        let seq = std::fs::read_to_string(path).map(|t| t.lines().count() as u64).unwrap_or(0);
        let file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .mode(0o600)
            .open(path)
            .with_context(|| format!("open {}", path.display()))?;
        Ok(Self { file, seq })
    }

    fn append(&mut self, mut entry: Value) {
        self.seq += 1;
        if let Some(o) = entry.as_object_mut() {
            o.insert("seq".into(), json!(self.seq));
            let ms = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_millis() as u64)
                .unwrap_or(0);
            o.insert("unix_ms".into(), json!(ms));
        }
        let mut line = entry.to_string();
        line.push('\n');
        if let Err(e) = self.file.write_all(line.as_bytes()).and_then(|()| self.file.sync_data()) {
            warn!(%e, "grid owner journal write failed");
        }
    }
}

// ── Manager ─────────────────────────────────────────────────────────────

/// Everything the manager needs to start each implementation.
pub struct GridParts {
    pub host: Host,
    pub supervisor: Supervisor,
    pub gate: Arc<GridGate>,
    pub settings: GridSettings,
    pub storage: PathBuf,
    pub state_dir: PathBuf,
    /// Signed documents per startable implementation (`legacy` has none).
    pub python_doc: Option<ManifestDocument>,
    pub rust_doc: Option<ManifestDocument>,
    pub leases: LeaseGrant,
}

struct MgrState {
    current: Option<Implementation>,
    epoch: u64,
}

pub struct GridManager {
    p: GridParts,
    state: tokio::sync::Mutex<MgrState>,
    /// Generations started, and for which implementation.
    generations: Mutex<BTreeMap<u64, Implementation>>,
    journal: Mutex<Journal>,
}

fn status_live(s: &InstanceStatus) -> bool {
    matches!(s.state, InstanceState::Starting | InstanceState::Running | InstanceState::Stopping | InstanceState::Lost)
}

impl GridManager {
    pub fn new(p: GridParts) -> anyhow::Result<Arc<Self>> {
        crate::devkey::ensure_private_dir(&p.state_dir)?;
        std::fs::create_dir_all(&p.storage).with_context(|| format!("grid storage {}", p.storage.display()))?;
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&p.storage, std::fs::Permissions::from_mode(0o700))?;
        }
        let epoch = LeaseMarker::read(&p.storage).map(|m| m.epoch).unwrap_or(0);
        let journal = Journal::open(&p.state_dir.join("owners.jsonl"))?;
        Ok(Arc::new(Self {
            p,
            state: tokio::sync::Mutex::new(MgrState { current: None, epoch }),
            generations: Mutex::new(BTreeMap::new()),
            journal: Mutex::new(journal),
        }))
    }

    /// Whether the implementation runs as a supervised worker process.
    fn supervised(&self, implementation: Implementation) -> bool {
        implementation == Implementation::Python
            || (implementation == Implementation::Rust && self.p.settings.rust_mode == RustMode::Process)
    }

    fn note_generation(&self, generation: u64, implementation: Implementation) {
        self.generations
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(generation, implementation);
    }

    pub fn gate(&self) -> Arc<GridGate> {
        self.p.gate.clone()
    }

    pub async fn current(&self) -> Option<Implementation> {
        self.state.lock().await.current
    }

    pub fn journal_path(&self) -> PathBuf {
        self.p.state_dir.join("owners.jsonl")
    }

    /// Ask the legacy launcher's grid switch (`{"own": bool}` or a status query).
    async fn legacy_control(&self, body: Value) -> anyhow::Result<Value> {
        let bytes = Bytes::from(body.to_string());
        let outcome = self
            .p
            .host
            .http(HttpCall {
                method: Method::Post,
                path: CONTROL_PATH.into(),
                query: String::new(),
                headers: vec![
                    ("content-type".into(), "application/json".into()),
                    (CONTROL_HEADER.into(), "grid".into()),
                ],
                content_length: Some(bytes.len() as u64),
                body: CallBody::Bytes(bytes),
                auth: None,
                request_id: None,
            })
            .await;
        match outcome {
            HttpOutcome::Response {
                status: 200,
                body: ReplyBody::Bytes(b),
                ..
            } => Ok(serde_json::from_slice(&b)?),
            HttpOutcome::Response { status, .. } => bail!("legacy grid switch answered {status}"),
            HttpOutcome::Fault(f) => bail!("legacy grid switch: {f:?}"),
            _ => bail!("legacy grid switch: no route"),
        }
    }

    /// What is live now (observed, not remembered).
    pub async fn owners(&self) -> Owners {
        let legacy_grid_active = match tokio::time::timeout(Duration::from_secs(5), self.legacy_control(json!({"query": true}))).await {
            Ok(Ok(v)) => v.get("active").and_then(Value::as_bool),
            _ => None,
        };
        let worker = self.p.supervisor.status(GRID_ID);
        let views = self.p.supervisor.workloads().await.unwrap_or_default();
        let generations = self.generations.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let mut live = Vec::new();
        if legacy_grid_active == Some(true) {
            live.push("legacy".to_string());
        }
        let mut live_workloads = Vec::new();
        for v in views.iter().filter(|v| v.capability == GRID_ID) {
            let may_be_live = !v.state.is_terminal();
            if may_be_live {
                // A restart by the supervisor keeps the implementation of the
                // last generation started.
                let imp = generations
                    .get(&v.generation)
                    .or_else(|| generations.range(..v.generation).next_back().map(|(_, i)| i))
                    .map(|i| i.as_str())
                    .unwrap_or("unknown");
                live.push(format!("{imp} (generation {}, pid {:?})", v.generation, v.pid));
                live_workloads.push(json!({"generation": v.generation, "state": v.state, "pid": v.pid, "implementation": imp}));
            }
        }
        let in_process_generation = if self.p.settings.rust_mode == RustMode::InProcess {
            self.p
                .host
                .active_generation(GRID_ID)
                .filter(|g| generations.get(g) == Some(&Implementation::Rust))
        } else {
            None
        };
        if let Some(g) = in_process_generation {
            live.push(format!("rust in-process (generation {g})"));
        }
        if let Some(w) = &worker {
            if status_live(w) && live_workloads.is_empty() {
                live.push(format!("worker {:?} (generation {:?})", w.state, w.generation));
            }
        }
        Owners {
            legacy_grid_active,
            worker,
            live_workloads,
            in_process_generation,
            live,
            gate: self.p.gate.serving(),
            inflight: self.p.gate.inflight(),
        }
    }

    async fn record(&self, step: &str, extra: Value) {
        let owners = self.owners().await;
        if owners.live.len() > 1 {
            warn!(?owners.live, "more than one live grid owner");
        }
        let mut entry = json!({"step": step, "owners": owners});
        if let (Some(o), Value::Object(x)) = (entry.as_object_mut(), extra) {
            o.extend(x);
        }
        info!(target: "ozma_controller::grid", entry = %entry, "grid owner journal");
        self.journal.lock().unwrap_or_else(|e| e.into_inner()).append(entry);
    }

    /// Initial acquisition at start-up (gate closed until it serves).
    pub async fn start(&self, implementation: Implementation) -> anyhow::Result<()> {
        let mut st = self.state.lock().await;
        self.record("start-begin", json!({"to": implementation})).await;
        self.acquire(&mut st, implementation).await?;
        st.current = Some(implementation);
        self.p.gate.open(implementation);
        self.record("serving", json!({"implementation": implementation, "epoch": st.epoch})).await;
        Ok(())
    }

    /// Move the grid to `to` (see the module docs).
    pub async fn switch(&self, to: Implementation) -> anyhow::Result<SwitchReport> {
        let started = Instant::now();
        let mut st = self.state.lock().await;
        let from = st.current;
        if from == Some(to) {
            self.record("switch-unchanged", json!({"implementation": to})).await;
            return Ok(SwitchReport::default());
        }
        self.record("switch-begin", json!({"from": from, "to": to})).await;
        self.p.gate.close();
        self.record("gate-closed", json!({"from": from, "to": to})).await;
        let left = self.p.gate.drained(Duration::from_millis(self.p.settings.drain_timeout_ms)).await;
        self.record("drained", json!({"in_flight_left": left})).await;
        if let Some(old) = from {
            if let Err(e) = self.release(&mut st, old).await {
                // The old owner is not proven gone: nothing else may start.
                self.record("release-failed", json!({"implementation": old, "error": e.to_string()})).await;
                bail!("releasing {old} failed ({e}); the grid stays unavailable");
            }
            st.current = None;
            self.record("released", json!({"implementation": old})).await;
        }
        match self.acquire(&mut st, to).await {
            Ok(()) => {
                st.current = Some(to);
                self.p.gate.open(to);
                self.record("serving", json!({"implementation": to, "epoch": st.epoch})).await;
                Ok(SwitchReport {
                    unavailable_ms: started.elapsed().as_millis() as u64,
                    in_flight_left_after_drain: left,
                })
            }
            Err(e) => {
                self.record("start-failed", json!({"implementation": to, "error": e.to_string()})).await;
                if let Some(old) = from {
                    if self.acquire(&mut st, old).await.is_ok() {
                        st.current = Some(old);
                        self.p.gate.open(old);
                        self.record("serving", json!({"implementation": old, "epoch": st.epoch, "rolled_back": true})).await;
                    }
                }
                Err(e.context(format!("starting {to}")))
            }
        }
    }

    /// The legacy worker restarted: if it owned the grid, give the new
    /// generation the lease again.
    pub async fn legacy_restarted(&self) {
        let mut st = self.state.lock().await;
        if st.current != Some(Implementation::Legacy) {
            return;
        }
        self.p.gate.close();
        self.record("legacy-restarted", json!({})).await;
        match self.acquire(&mut st, Implementation::Legacy).await {
            Ok(()) => {
                self.p.gate.open(Implementation::Legacy);
                self.record("serving", json!({"implementation": "legacy", "epoch": st.epoch})).await;
            }
            Err(e) => {
                st.current = None;
                self.record("start-failed", json!({"implementation": "legacy", "error": e.to_string()})).await;
            }
        }
    }

    /// Stop the current owner (controller shutdown).
    pub async fn shutdown(&self) {
        let mut st = self.state.lock().await;
        self.p.gate.close();
        if let Some(cur) = st.current.take() {
            if cur != Implementation::Legacy {
                let _ = self.release(&mut st, cur).await;
            }
            self.record("shutdown", json!({"implementation": cur})).await;
        }
    }

    async fn grant(&self, st: &mut MgrState, holder: Implementation) -> anyhow::Result<()> {
        st.epoch += 1;
        LeaseMarker {
            capability: GRID_ID.into(),
            resource: "state".into(),
            holder: holder.as_str().into(),
            epoch: st.epoch,
        }
        .write(&self.p.storage)
        .context("write the storage lease marker")?;
        self.record("lease-granted", json!({"holder": holder, "epoch": st.epoch, "storage": self.p.storage})).await;
        Ok(())
    }

    async fn acquire(&self, st: &mut MgrState, implementation: Implementation) -> anyhow::Result<()> {
        self.grant(st, implementation).await?;
        match implementation {
            Implementation::Legacy => {
                let r = self
                    .legacy_control(json!({"own": true, "dir": self.p.storage, "epoch": st.epoch}))
                    .await?;
                if r.get("present") == Some(&Value::Bool(false)) {
                    // `--legacy-asgi-app`: no main.py, so no grid inside the legacy app.
                    warn!("the legacy app has no grid switch; grid paths are served by the app as it is");
                    return Ok(());
                }
                if r.get("active") != Some(&Value::Bool(true)) {
                    bail!("legacy grid switch did not activate: {r}");
                }
            }
            _ if self.supervised(implementation) => {
                let doc = match implementation {
                    Implementation::Python => self.p.python_doc.clone(),
                    _ => self.p.rust_doc.clone(),
                }
                .with_context(|| format!("no {implementation} grid worker is configured"))?;
                let status = self.p.supervisor.start(doc).await?;
                if let Some(g) = status.generation {
                    self.note_generation(g, implementation);
                }
                if status.state != InstanceState::Running {
                    let _ = self.p.supervisor.stop(GRID_ID).await;
                    bail!("grid worker {:?}: {}", status.state, status.reason.unwrap_or_default());
                }
            }
            _ => {
                let doc = self.p.rust_doc.clone().context("no in-process grid manifest")?;
                let ticket = self.p.host.admit(&doc)?;
                let cap = Arc::new(GridCapability::new(GridConfig {
                    leases: self.p.leases.clone(),
                    holder: implementation.as_str().into(),
                }));
                self.p.host.attach_in_process(&ticket, cap);
                self.note_generation(ticket.generation, implementation);
                if let Err(e) = self.p.host.activate(&ticket).await {
                    let _ = self.p.host.unload(GRID_ID).await;
                    bail!("in-process grid did not activate: {e}");
                }
            }
        }
        Ok(())
    }

    async fn release(&self, _st: &mut MgrState, implementation: Implementation) -> anyhow::Result<()> {
        match implementation {
            Implementation::Legacy => {
                let r = self.legacy_control(json!({"own": false})).await?;
                if r.get("present") != Some(&Value::Bool(false)) && r.get("active") != Some(&Value::Bool(false)) {
                    bail!("legacy grid switch did not release: {r}");
                }
            }
            _ if self.supervised(implementation) => {
                self.p.supervisor.stop(GRID_ID).await?;
                let s = self.p.supervisor.status(GRID_ID);
                if s.as_ref().is_some_and(status_live) {
                    bail!("grid worker still {:?}", s.map(|s| s.state));
                }
            }
            _ => {
                self.p.host.unload(GRID_ID).await?;
            }
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct SwitchReport {
    pub unavailable_ms: u64,
    pub in_flight_left_after_drain: usize,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn routes() -> GridRoutes {
        let grid = document(manifest_for(Implementation::Rust, RustMode::Process, None).unwrap()).unwrap();
        let legacy = crate::legacy::document(&crate::legacy::launcher_digest()).unwrap();
        GridRoutes::new(Arc::new(grid.manifest), Arc::new(legacy.manifest))
    }

    #[test]
    fn grid_paths_outrank_the_legacy_tail() {
        let r = routes();
        let id = |m, p| r.classify(m, p).map(|g| g.id);
        assert_eq!(id(Method::Get, "/api/v1/grid/state").as_deref(), Some("grid.state.read"));
        assert_eq!(id(Method::Delete, "/api/v1/grid/claims/m%2F1").as_deref(), Some("grid.claims.mark_id.write"));
        assert_eq!(id(Method::Put, "/api/v1/grid/desks/a").as_deref(), Some("grid.desks.desk_id.write"));
        assert_eq!(r.classify(Method::Put, "/api/v1/grid/desks/a").unwrap().scope, Scope::Write);
        // Methods and paths the grid does not list stay legacy's.
        assert_eq!(id(Method::Head, "/api/v1/grid/state"), None);
        assert_eq!(id(Method::Patch, "/api/v1/grid/desks"), None);
        assert_eq!(id(Method::Get, "/api/v1/grid/desks/a/b"), None);
        assert_eq!(id(Method::Get, "/api/v1/gridx"), None);
        assert_eq!(id(Method::Get, "/api/v1/nodes"), None);
    }

    #[test]
    fn manifests_keep_the_contract_and_pass_the_set_rules() {
        use ozma_capability::set::{verify_set, SetRules};
        let source: Value = serde_json::from_str(GRID_MANIFEST_SOURCE).unwrap();
        for (imp, mode) in [
            (Implementation::Python, RustMode::Process),
            (Implementation::Rust, RustMode::Process),
            (Implementation::Rust, RustMode::InProcess),
        ] {
            let m = manifest_for(imp, mode, Some(&"ab".repeat(32))).unwrap();
            for k in ["routes", "requires", "provides", "resources", "events", "dispatch", "id"] {
                assert_eq!(m[k], source["manifest"][k], "{imp} {k}");
            }
            let grid = document(m).unwrap();
            let legacy = crate::legacy::document(&crate::legacy::launcher_digest()).unwrap();
            let policy = crate::legacy::route_policy();
            let rules = SetRules {
                routes: &TemplateMatcher,
                topics: &ozma_capability::topics::WildcardTopics,
                policy: &policy,
            };
            verify_set(&[&legacy.manifest, &grid.manifest], &crate::legacy::core_descriptor(), &rules).unwrap();
        }
    }

    #[test]
    fn leases_from_manifest_and_policy() {
        let grid = document(manifest_for(Implementation::Rust, RustMode::Process, None).unwrap()).unwrap();
        let mut s = GridSettings::default();
        let g = lease_grant(&grid.manifest, &s, Path::new("/x"));
        assert_eq!(g.storage["state"], PathBuf::from("/x"));
        assert_eq!(g.settings["settings"], "grid");
        assert_eq!(g.ports["mdns"], "udp:5353");
        assert_eq!(g.egress["desk-health"].profile, "grid-desks");
        assert!(g.egress["desk-health"].allows("198.51.100.7", 7380, &[]));
        s.mdns = false;
        s.egress.insert("grid-desks".into(), vec!["192.0.2.0/24:7380".into()]);
        let g = lease_grant(&grid.manifest, &s, Path::new("/x"));
        assert!(!g.ports.contains_key("mdns"));
        assert!(!g.egress["desk-health"].allows("198.51.100.7", 7380, &[]));
    }

    #[tokio::test]
    async fn gate_drains_and_refuses_while_closed() {
        let gate = Arc::new(GridGate::default());
        assert!(gate.enter().is_none());
        gate.open(Implementation::Rust);
        let pass = gate.enter().unwrap();
        assert_eq!(pass.implementation, Implementation::Rust);
        gate.close();
        assert!(gate.enter().is_none());
        assert_eq!(gate.drained(Duration::from_millis(20)).await, 1);
        let g2 = gate.clone();
        let t = tokio::spawn(async move { g2.drained(Duration::from_secs(5)).await });
        tokio::time::sleep(Duration::from_millis(20)).await;
        drop(pass);
        assert_eq!(t.await.unwrap(), 0);
    }
}
