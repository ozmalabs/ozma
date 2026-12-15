// SPDX-License-Identifier: AGPL-3.0-only
//! Generic capability selection (plan node B6, generalising P1's grid).
//!
//! Core-local configuration `capabilities.<id>.implementation` chooses who
//! serves a capability's routes: `legacy` (the Python controller, the
//! default for every capability), `python` (its own Python worker),
//! `rust-process` (a Rust worker process) or `rust-inproc` (a Rust
//! capability in the core). What exists for each capability is in
//! [`crate::catalog`].
//!
//! # Routing
//!
//! [`RouteTable`] resolves a request over the legacy manifest and the
//! contract manifests of every capability in the catalog, by precedence
//! (A4.3): a capability's static templates outrank the legacy tail
//! `/{rest:path}`. The legacy manifest cannot exclude them instead (no
//! negation in the template grammar). A request that resolves to a
//! capability's route goes through that capability's [`Gate`] and on to its
//! current implementation, the legacy capability included.
//!
//! # One switch procedure
//!
//! [`CapabilityManager::switch`] moves a capability between
//! implementations while requests run, with one live owner at every step
//! (the A4.4 hand-off for leases that forbid overlap):
//!
//! 1. close the gate: new requests for the capability's routes answer
//!    `unavailable` (503) at the edge;
//! 2. drain: wait for the requests in flight (bounded by
//!    `drain_timeout_ms`);
//! 3. fence the old owner: release the legacy stand-ins (launcher control
//!    path), or drain, unregister and terminate the worker (supervisor,
//!    confirmed exit), or unload the in-process generation;
//! 4. hand off the leases: every exclusive lease moves to the new holder in
//!    the host [`LeaseTable`] with a new epoch, which the core writes into
//!    each storage area (marker and A4.4 epoch record) so a stale owner's
//!    writes are refused; shared leases move without an epoch;
//! 5. start the new owner and wait until it serves; open the gate.
//!
//! Every step is appended to `<state>/<id>/owners.jsonl` with what is live
//! at that moment, observed (launcher stand-in state, supervisor status,
//! workload records, in-process generation). A failed start hands the
//! leases back to the previous implementation and starts it again; if that
//! fails too the gate stays closed.

use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{bail, Context};
use bytes::Bytes;
use ozma_capability::host::{CallBody, Host, HttpCall, HttpOutcome, ReplyBody};
use ozma_capability::leases::{Holder, LeaseTable, StorageMarker};
use ozma_capability::manifest::{LeaseUse, Manifest, ManifestDocument, Method, ALL_METHODS};
use ozma_capability::routes::{resolve, Resolution, TemplateMatcher};
use ozma_capability::scopes::Scope;
use ozma_capability_workload::supervisor::{InstanceState, InstanceStatus, Supervisor};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::sync::Notify;
use tracing::{info, warn};

use crate::catalog::InprocFactory;
use crate::delivery::{EnvGrant, LeaseValue, PlannedLease};

/// Control path of the legacy launcher's stand-ins; the edge refuses client
/// requests under `/_ozma/legacy/` and strips client `x-ozma-legacy-*`.
pub const CONTROL_PATH: &str = "/_ozma/legacy/capability";
pub const CONTROL_HEADER: &str = "x-ozma-legacy-control";
pub const DEFAULT_DRAIN_MS: u64 = 30_000;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Implementation {
    #[default]
    Legacy,
    Python,
    RustProcess,
    RustInproc,
}

impl Implementation {
    /// The configuration value.
    pub fn as_str(self) -> &'static str {
        match self {
            Implementation::Legacy => "legacy",
            Implementation::Python => "python",
            Implementation::RustProcess => "rust-process",
            Implementation::RustInproc => "rust-inproc",
        }
    }

    /// The owner's name in lease markers, audit lines and the journal
    /// (`legacy`, `python`, `rust`), as P1 recorded it.
    pub fn holder(self) -> &'static str {
        match self {
            Implementation::Legacy => "legacy",
            Implementation::Python => "python",
            Implementation::RustProcess | Implementation::RustInproc => "rust",
        }
    }

    /// Whether it runs as a supervised worker process.
    pub fn supervised(self) -> bool {
        matches!(self, Implementation::Python | Implementation::RustProcess)
    }
}

impl std::fmt::Display for Implementation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

pub fn default_drain() -> u64 {
    DEFAULT_DRAIN_MS
}

/// `capabilities.<id>` of the core-local configuration.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CapabilitySettings {
    #[serde(default)]
    pub implementation: Implementation,
    /// Interpreter of the Python worker (default `--python`).
    #[serde(default)]
    pub python: Option<PathBuf>,
    /// The Rust worker binary (default: the catalog's file name next to the controller).
    #[serde(default)]
    pub rust_worker: Option<PathBuf>,
    /// Directory holding the legacy modules the Python worker imports (default `--controller-dir`).
    #[serde(default)]
    pub controller_dir: Option<PathBuf>,
    /// Storage leases: resource ID → directory (default: the legacy
    /// controller's directory for it, so every implementation shares the
    /// existing state).
    #[serde(default)]
    pub storage: BTreeMap<String, PathBuf>,
    /// Values for the capability's `setting` leases (`settings.get`).
    #[serde(default)]
    pub settings: BTreeMap<String, Value>,
    /// Egress profiles: name → allowed destinations. Without an entry the
    /// profile allows every destination, as the legacy controller does.
    #[serde(default)]
    pub egress: BTreeMap<String, Vec<String>>,
    /// Port leases: resource ID → granted (default true).
    #[serde(default)]
    pub ports: BTreeMap<String, bool>,
    #[serde(default = "default_drain")]
    pub drain_timeout_ms: u64,
    /// How process workers receive their grants: in `register` (ABI 1.1,
    /// default) or in `OZMA_LEASES` (1.0 workers).
    #[serde(default)]
    pub lease_delivery: crate::delivery::LeaseDelivery,
}

impl Default for CapabilitySettings {
    fn default() -> Self {
        serde_json::from_value(json!({})).expect("defaults")
    }
}

// ── Routes ──────────────────────────────────────────────────────────────

/// A route of a capability in the catalog.
#[derive(Debug, Clone)]
pub struct SplitRoute {
    pub capability: String,
    pub id: String,
    pub scope: Scope,
}

/// Which requests resolve to a catalog capability's route rather than the
/// legacy tail (the host's resolution over all the manifests).
#[derive(Debug, Clone)]
pub struct RouteTable {
    capabilities: Vec<Arc<Manifest>>,
    legacy: Arc<Manifest>,
}

impl RouteTable {
    pub fn new(capabilities: Vec<Arc<Manifest>>, legacy: Arc<Manifest>) -> Self {
        Self { capabilities, legacy }
    }

    pub fn classify(&self, method: Method, path: &str) -> Option<SplitRoute> {
        let candidates = self
            .capabilities
            .iter()
            .enumerate()
            .flat_map(|(c, m)| m.routes.iter().enumerate().map(move |(i, r)| (Some((c, i)), r.shape())))
            .chain(self.legacy.routes.iter().map(|r| (None, r.shape())));
        match resolve(&TemplateMatcher, candidates, method, path) {
            Resolution::Route(Some((c, i)), _) => {
                let m = &self.capabilities[c];
                let r = &m.routes[i];
                Some(SplitRoute {
                    capability: m.id.clone(),
                    id: r.id.clone(),
                    scope: r.scope.unwrap_or(Scope::Admin),
                })
            }
            _ => None,
        }
    }

    /// The methods catalog routes serve at `path` (implicit HEAD with GET),
    /// and the capability, for preflights. `None` when no catalog route
    /// wins the path for any method.
    pub fn methods_at(&self, path: &str) -> Option<(String, Vec<Method>)> {
        let mut capability = None;
        let mut methods = Vec::new();
        for m in ALL_METHODS {
            if let Some(r) = self.classify(m, path) {
                capability.get_or_insert(r.capability);
                methods.push(m);
            }
        }
        if methods.contains(&Method::Get) && !methods.contains(&Method::Head) {
            methods.push(Method::Head);
        }
        let order = |m: &Method| ALL_METHODS.iter().position(|x| x == m);
        methods.sort_by_key(order);
        capability.map(|c| (c, methods))
    }
}

// ── Gate ────────────────────────────────────────────────────────────────

#[derive(Debug, Default)]
struct GateState {
    serving: Option<Implementation>,
    inflight: usize,
}

/// Admission of a capability's requests at the edge: open for one
/// implementation, or closed while it moves.
#[derive(Debug, Default)]
pub struct Gate {
    state: Mutex<GateState>,
    idle: Notify,
}

/// A request in flight; dropping it lets a drain finish.
pub struct Pass {
    gate: Arc<Gate>,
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

impl Gate {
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

/// Who may own the capability's state right now.
#[derive(Debug, Clone, Serialize)]
pub struct Owners {
    /// The legacy launcher's stand-ins for the capability, as it reports
    /// them (`None`: no answer).
    pub legacy_active: Option<bool>,
    /// Supervisor status of the capability's worker, when one is supervised.
    pub worker: Option<InstanceStatus>,
    /// Workload records of the capability that may be live.
    pub live_workloads: Vec<Value>,
    /// Active in-process generation.
    pub in_process_generation: Option<u64>,
    /// Implementations that may hold the capability's state: at most one.
    pub live: Vec<String>,
    /// The implementation the gate admits (`None`: closed).
    pub gate: Option<&'static str>,
    pub inflight: usize,
    /// The capability's leases in the host table: resource, epoch, holders.
    pub leases: Vec<Value>,
}

impl Owners {
    /// The journal form; `legacy_<id>_active` repeats `legacy_active` under
    /// P1's name (`legacy_grid_active`) for its tools.
    fn to_value(&self, capability: &str) -> Value {
        let mut v = serde_json::to_value(self).unwrap_or(Value::Null);
        if let Some(o) = v.as_object_mut() {
            o.insert(format!("legacy_{capability}_active"), json!(self.legacy_active));
        }
        v
    }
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
            warn!(%e, "owner journal write failed");
        }
    }
}

// ── Manager ─────────────────────────────────────────────────────────────

/// Everything the manager needs to start each implementation.
pub struct ManagerParts {
    pub id: String,
    pub host: Host,
    pub supervisor: Supervisor,
    pub gate: Arc<Gate>,
    pub settings: CapabilitySettings,
    pub state_dir: PathBuf,
    /// Signed documents per startable implementation (`legacy` has none).
    pub docs: BTreeMap<Implementation, ManifestDocument>,
    pub leases: Vec<PlannedLease>,
    pub table: LeaseTable,
    pub inproc: Option<InprocFactory>,
}

struct MgrState {
    current: Option<Implementation>,
    /// Who holds the capability's leases in the table.
    holder: Option<Implementation>,
}

pub struct CapabilityManager {
    p: ManagerParts,
    env: EnvGrant,
    state: tokio::sync::Mutex<MgrState>,
    /// Generations started, and for which implementation.
    generations: Mutex<BTreeMap<u64, Implementation>>,
    journal: Mutex<Journal>,
}

fn status_live(s: &InstanceStatus) -> bool {
    matches!(s.state, InstanceState::Starting | InstanceState::Running | InstanceState::Stopping | InstanceState::Lost)
}

/// The report of one switch.
#[derive(Debug, Clone, Default, Serialize)]
pub struct SwitchReport {
    pub unavailable_ms: u64,
    pub in_flight_left_after_drain: usize,
}

impl CapabilityManager {
    pub fn new(p: ManagerParts) -> anyhow::Result<Arc<Self>> {
        crate::devkey::ensure_private_dir(&p.state_dir)?;
        for l in &p.leases {
            if let LeaseValue::Storage(dir) = &l.value {
                std::fs::create_dir_all(dir).with_context(|| format!("{} storage {}", p.id, dir.display()))?;
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
                // Epochs continue from the area's marker.
                let seen = StorageMarker::read(dir)
                    .map(|m| m.epoch)
                    .unwrap_or(0)
                    .max(StorageMarker::read_epoch(dir).unwrap_or(0));
                p.table.seed_epoch(&l.key, seen);
            }
        }
        let journal = Journal::open(&p.state_dir.join("owners.jsonl"))?;
        let env = crate::delivery::env_grant(&p.id, &p.leases);
        Ok(Arc::new(Self {
            env,
            p,
            state: tokio::sync::Mutex::new(MgrState { current: None, holder: None }),
            generations: Mutex::new(BTreeMap::new()),
            journal: Mutex::new(journal),
        }))
    }

    pub fn id(&self) -> &str {
        &self.p.id
    }

    pub fn gate(&self) -> Arc<Gate> {
        self.p.gate.clone()
    }

    pub fn drain_timeout(&self) -> Duration {
        Duration::from_millis(self.p.settings.drain_timeout_ms)
    }

    pub async fn current(&self) -> Option<Implementation> {
        self.state.lock().await.current
    }

    pub fn journal_path(&self) -> PathBuf {
        self.p.state_dir.join("owners.jsonl")
    }

    fn note_generation(&self, generation: u64, implementation: Implementation) {
        self.generations
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(generation, implementation);
    }

    fn holder(&self, implementation: Implementation) -> Holder {
        Holder::new(self.p.id.clone(), implementation.holder())
    }

    /// Ask the legacy launcher's stand-ins for this capability.
    async fn legacy_control(&self, mut body: Value) -> anyhow::Result<Value> {
        if let Some(o) = body.as_object_mut() {
            o.insert("capability".into(), json!(self.p.id));
        }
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
                    (CONTROL_HEADER.into(), "capability".into()),
                ],
                content_length: Some(bytes.len() as u64),
                body: CallBody::Bytes(bytes),
                auth: None,
                request_id: None,
                upgrade: false,
                client_cert: None,
            })
            .await;
        match outcome {
            HttpOutcome::Response {
                status: 200,
                body: ReplyBody::Bytes(b),
                ..
            } => Ok(serde_json::from_slice(&b)?),
            HttpOutcome::Response { status, body, .. } => {
                let text = match body {
                    ReplyBody::Bytes(b) => String::from_utf8_lossy(&b).into_owned(),
                    ReplyBody::Stream(_) => String::new(),
                };
                bail!("legacy stand-ins for {} answered {status}: {text}", self.p.id)
            }
            HttpOutcome::Fault(f) => bail!("legacy stand-ins for {}: {f:?}", self.p.id),
            _ => bail!("legacy stand-ins for {}: no route", self.p.id),
        }
    }

    /// What is live now (observed, not remembered).
    pub async fn owners(&self) -> Owners {
        let id = self.p.id.as_str();
        let legacy_active = match tokio::time::timeout(Duration::from_secs(5), self.legacy_control(json!({"query": true}))).await {
            Ok(Ok(v)) => v.get("active").and_then(Value::as_bool),
            _ => None,
        };
        let worker = self.p.supervisor.status(id);
        let views = self.p.supervisor.workloads().await.unwrap_or_default();
        let generations = self.generations.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let mut live = Vec::new();
        if legacy_active == Some(true) {
            live.push("legacy".to_string());
        }
        let mut live_workloads = Vec::new();
        for v in views.iter().filter(|v| v.capability == id) {
            if !v.state.is_terminal() {
                // A restart by the supervisor keeps the implementation of
                // the last generation started.
                let imp = generations
                    .get(&v.generation)
                    .or_else(|| generations.range(..v.generation).next_back().map(|(_, i)| i))
                    .map(|i| i.holder())
                    .unwrap_or("unknown");
                live.push(format!("{imp} (generation {}, pid {:?})", v.generation, v.pid));
                live_workloads.push(json!({"generation": v.generation, "state": v.state, "pid": v.pid, "implementation": imp}));
            }
        }
        let in_process_generation = self
            .p
            .host
            .active_generation(id)
            .filter(|g| generations.get(g) == Some(&Implementation::RustInproc));
        if let Some(g) = in_process_generation {
            live.push(format!("rust in-process (generation {g})"));
        }
        if let Some(w) = &worker {
            if status_live(w) && live_workloads.is_empty() {
                live.push(format!("worker {:?} (generation {:?})", w.state, w.generation));
            }
        }
        let leases = self
            .p
            .table
            .snapshot()
            .into_iter()
            .filter(|e| self.p.leases.iter().any(|l| l.key == e.key))
            .map(|e| json!({"resource": e.key, "use": e.use_, "epoch": e.epoch, "holders": e.holders}))
            .collect();
        Owners {
            legacy_active,
            worker,
            live_workloads,
            in_process_generation,
            live,
            gate: self.p.gate.serving().map(Implementation::holder),
            inflight: self.p.gate.inflight(),
            leases,
        }
    }

    async fn record(&self, step: &str, extra: Value) {
        let owners = self.owners().await;
        if owners.live.len() > 1 {
            warn!(capability = %self.p.id, ?owners.live, "more than one live owner");
        }
        let mut entry = json!({"step": step, "capability": self.p.id, "owners": owners.to_value(&self.p.id)});
        if let (Some(o), Value::Object(x)) = (entry.as_object_mut(), extra) {
            o.extend(x);
        }
        info!(target: "ozma_controller::selection", entry = %entry, "owner journal");
        self.journal.lock().unwrap_or_else(|e| e.into_inner()).append(entry);
    }

    /// Initial acquisition at start-up (gate closed until it serves).
    pub async fn start(&self, implementation: Implementation) -> anyhow::Result<()> {
        let mut st = self.state.lock().await;
        self.record("start-begin", json!({"to": implementation.holder(), "selection": implementation})).await;
        self.acquire(&mut st, implementation).await?;
        st.current = Some(implementation);
        self.p.gate.open(implementation);
        self.record("serving", self.serving_entry(implementation, false)).await;
        Ok(())
    }

    fn serving_entry(&self, implementation: Implementation, rolled_back: bool) -> Value {
        let mut v = json!({"implementation": implementation.holder(), "selection": implementation, "epoch": self.epoch()});
        if rolled_back {
            v["rolled_back"] = json!(true);
        }
        v
    }

    /// The epoch of the capability's first exclusive lease (its storage, as P1 recorded).
    fn epoch(&self) -> u64 {
        self.p
            .leases
            .iter()
            .find(|l| matches!(l.value, LeaseValue::Storage(_)))
            .or_else(|| self.p.leases.iter().find(|l| l.use_ == LeaseUse::Exclusive))
            .map_or(0, |l| self.p.table.epoch(&l.key))
    }

    /// Move the capability to `to` (see the module docs).
    pub async fn switch(&self, to: Implementation) -> anyhow::Result<SwitchReport> {
        let started = Instant::now();
        let mut st = self.state.lock().await;
        let from = st.current;
        if from == Some(to) {
            self.record("switch-unchanged", json!({"implementation": to.holder(), "selection": to})).await;
            return Ok(SwitchReport::default());
        }
        self.record(
            "switch-begin",
            json!({"from": from.map(Implementation::holder), "to": to.holder(), "selection": to}),
        )
        .await;
        self.p.gate.close();
        self.record("gate-closed", json!({"from": from.map(Implementation::holder), "to": to.holder()})).await;
        let left = self.p.gate.drained(self.drain_timeout()).await;
        self.record("drained", json!({"in_flight_left": left})).await;
        if let Some(old) = from {
            if let Err(e) = self.release(old).await {
                // The old owner is not proven gone: nothing else may start.
                self.record("release-failed", json!({"implementation": old.holder(), "error": e.to_string()})).await;
                bail!("releasing {old} of {} failed ({e}); it stays unavailable", self.p.id);
            }
            st.current = None;
            self.record("released", json!({"implementation": old.holder(), "selection": old})).await;
        }
        match self.acquire(&mut st, to).await {
            Ok(()) => {
                st.current = Some(to);
                self.p.gate.open(to);
                self.record("serving", self.serving_entry(to, false)).await;
                Ok(SwitchReport {
                    unavailable_ms: started.elapsed().as_millis() as u64,
                    in_flight_left_after_drain: left,
                })
            }
            Err(e) => {
                self.record("start-failed", json!({"implementation": to.holder(), "selection": to, "error": e.to_string()})).await;
                if let Some(old) = from {
                    if self.acquire(&mut st, old).await.is_ok() {
                        st.current = Some(old);
                        self.p.gate.open(old);
                        self.record("serving", self.serving_entry(old, true)).await;
                    }
                }
                Err(e.context(format!("starting {to} for {}", self.p.id)))
            }
        }
    }

    /// The legacy worker restarted: if it owned the capability, give the
    /// new generation the leases again (new epochs).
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
                self.record("serving", self.serving_entry(Implementation::Legacy, false)).await;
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
                let _ = self.release(cur).await;
            }
            self.record("shutdown", json!({"implementation": cur.holder(), "selection": cur})).await;
        }
    }

    /// Step 4: hand every lease to `to`'s holder.
    async fn grant(&self, st: &mut MgrState, to: Implementation) -> anyhow::Result<Value> {
        let new = self.holder(to);
        let old = st.holder.map(|i| self.holder(i));
        let mut out = serde_json::Map::new();
        for l in &self.p.leases {
            let grant = match l.use_ {
                LeaseUse::Exclusive => self.p.table.hand_off(&l.key, old.as_ref(), &new)?,
                LeaseUse::Shared => {
                    if let Some(o) = &old {
                        self.p.table.release(&l.key, o);
                    }
                    self.p.table.grant(&l.key, LeaseUse::Shared, &new)?
                }
            };
            if let LeaseValue::Storage(dir) = &l.value {
                StorageMarker::for_grant(&self.p.id, &l.id, &grant)
                    .write(dir)
                    .with_context(|| format!("write the lease marker in {}", dir.display()))?;
                out.insert(l.id.clone(), json!({"path": dir, "epoch": grant.epoch}));
            }
        }
        st.holder = Some(to);
        self.record(
            "lease-granted",
            json!({"holder": to.holder(), "epoch": self.epoch(), "storage": out}),
        )
        .await;
        Ok(Value::Object(out))
    }

    async fn acquire(&self, st: &mut MgrState, implementation: Implementation) -> anyhow::Result<()> {
        let storage = self.grant(st, implementation).await?;
        match implementation {
            Implementation::Legacy => {
                let r = self.legacy_control(json!({"own": true, "leases": storage})).await?;
                if r.get("present") == Some(&Value::Bool(false)) {
                    // `--legacy-asgi-app`: no main.py, so no stand-ins.
                    warn!(capability = %self.p.id, "the legacy app has no stand-ins; its routes are served by the app as it is");
                    return Ok(());
                }
                if r.get("active") != Some(&Value::Bool(true)) {
                    bail!("legacy stand-ins for {} did not activate: {r}", self.p.id);
                }
            }
            i if i.supervised() => {
                let doc = self.p.docs.get(&i).cloned().with_context(|| format!("no {i} worker of {} is configured", self.p.id))?;
                let status = self.p.supervisor.start(doc).await?;
                if let Some(g) = status.generation {
                    self.note_generation(g, i);
                }
                if status.state != InstanceState::Running {
                    let _ = self.p.supervisor.stop(&self.p.id).await;
                    bail!("{} worker {:?}: {}", self.p.id, status.state, status.reason.unwrap_or_default());
                }
            }
            i => {
                let doc = self.p.docs.get(&i).cloned().context("no in-process manifest")?;
                let factory = self.p.inproc.context("no in-process implementation")?;
                let ticket = self.p.host.admit(&doc)?;
                let cap = factory(self.env.clone(), i.holder())?;
                // In process the grant is a Rust value (core-local
                // delivery), so the generation speaks ABI 1.0 and gets no
                // `register` leases.
                self.p.host.attach_in_process_at(&ticket, cap, 0);
                self.note_generation(ticket.generation, i);
                if let Err(e) = self.p.host.activate(&ticket).await {
                    let _ = self.p.host.unload(&self.p.id).await;
                    bail!("in-process {} did not activate: {e}", self.p.id);
                }
            }
        }
        Ok(())
    }

    /// Step 3: fence the old owner.
    async fn release(&self, implementation: Implementation) -> anyhow::Result<()> {
        match implementation {
            Implementation::Legacy => {
                let r = self.legacy_control(json!({"own": false})).await?;
                if r.get("present") != Some(&Value::Bool(false)) && r.get("active") != Some(&Value::Bool(false)) {
                    bail!("legacy stand-ins for {} did not release: {r}", self.p.id);
                }
            }
            i if i.supervised() => {
                self.p.supervisor.stop(&self.p.id).await?;
                let s = self.p.supervisor.status(&self.p.id);
                if s.as_ref().is_some_and(status_live) {
                    bail!("{} worker still {:?}", self.p.id, s.map(|s| s.state));
                }
            }
            _ => {
                self.p.host.unload(&self.p.id).await?;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn table() -> RouteTable {
        let caps = crate::catalog::CATALOG
            .iter()
            .map(|d| Arc::new(d.reference().unwrap().manifest))
            .collect();
        let legacy = crate::legacy::document(&crate::legacy::launcher_digest(), false).unwrap();
        RouteTable::new(caps, Arc::new(legacy.manifest))
    }

    #[test]
    fn catalog_paths_outrank_the_legacy_tail() {
        let r = table();
        let id = |m, p| r.classify(m, p).map(|g| format!("{}:{}", g.capability, g.id));
        assert_eq!(id(Method::Get, "/api/v1/grid/state").as_deref(), Some("grid:grid.state.read"));
        assert_eq!(id(Method::Delete, "/api/v1/grid/claims/m%2F1").as_deref(), Some("grid:grid.claims.mark_id.write"));
        assert_eq!(r.classify(Method::Put, "/api/v1/grid/desks/a").unwrap().scope, Scope::Write);
        assert_eq!(id(Method::Post, "/api/v1/auto-configure/scan").as_deref(), Some("discovery:auto-configure.scan.write"));
        assert_eq!(id(Method::Get, "/api/v1/peers/discover").as_deref(), Some("discovery:peers.discover.read"));
        // Methods and paths no catalog route lists stay legacy's.
        assert_eq!(id(Method::Head, "/api/v1/grid/state"), None);
        assert_eq!(id(Method::Delete, "/api/v1/peers/discover"), None);
        assert_eq!(id(Method::Get, "/api/v1/peers/p1"), None);
        assert_eq!(id(Method::Get, "/api/v1/grid/desks/a/b"), None);
        assert_eq!(id(Method::Get, "/api/v1/nodes"), None);
        let (cap, methods) = r.methods_at("/api/v1/grid/desks/a").unwrap();
        assert_eq!((cap.as_str(), methods), ("grid", vec![Method::Get, Method::Head, Method::Put, Method::Delete]));
        assert!(r.methods_at("/api/v1/nodes").is_none());
    }

    #[tokio::test]
    async fn gate_drains_and_refuses_while_closed() {
        let gate = Arc::new(Gate::default());
        assert!(gate.enter().is_none());
        gate.open(Implementation::RustProcess);
        let pass = gate.enter().unwrap();
        assert_eq!(pass.implementation, Implementation::RustProcess);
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
