// SPDX-License-Identifier: AGPL-3.0-only
//! The async process manager: one named task per capability instance.
//!
//! Start: re-adopt the recorded worker when its identity verifies and it
//! binds to the host again with its launch handle within `adopt_timeout`;
//! otherwise fence it, then admit a new generation and spawn. Readiness is
//! the host lifecycle (`hello`, register, health, serve), never a sleep.
//!
//! Supervision: a pidfd (or the poll tick) reports exit, the host's
//! connection watch reports a closed socket. Either way the generation is
//! fenced in the host first (outstanding requests resolve `uncertain`,
//! routes answer `unavailable`), then the process is terminated and its
//! exit confirmed, and only then does a replacement start, after backoff,
//! within the restart budget. When termination cannot be confirmed the
//! instance is `lost` and nothing replaces it. When the budget is spent the
//! instance is `failed`; its routes keep answering `unavailable`.

use std::collections::{BTreeSet, HashMap, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ozma_capability::host::{Host, HostError, Ticket};
use ozma_capability::manifest::ManifestDocument;
use ozma_capability::workload::{
    BackendKind, DesiredPhase, LaunchSecret, WorkloadBackend, WorkloadDesired, WorkloadError, WorkloadId,
    WorkloadRequirements,
};
use serde::Serialize;
use tokio::sync::{mpsc, oneshot, watch};
use tokio::time::Instant;
use tracing::{info, warn};

use crate::journal::RecordState;
use crate::native::{Claim, Exit, NativeProcessBackend, WorkloadView};
use crate::report::CapabilityReport;

/// Restart budget and backoff.
#[derive(Debug, Clone)]
pub struct RestartPolicy {
    /// Restarts allowed within `window`; the next failure marks the
    /// instance failed.
    pub max_restarts: u32,
    pub window: Duration,
    pub initial_backoff: Duration,
    pub max_backoff: Duration,
    /// Random spread of each delay, as a fraction (0.2 = ±20 %).
    pub jitter: f64,
    /// A generation that served this long resets the budget.
    pub stable_after: Duration,
}

impl Default for RestartPolicy {
    fn default() -> Self {
        Self {
            max_restarts: 5,
            window: Duration::from_secs(60),
            initial_backoff: Duration::from_millis(200),
            max_backoff: Duration::from_secs(30),
            jitter: 0.2,
            stable_after: Duration::from_secs(30),
        }
    }
}

impl RestartPolicy {
    /// Delay before restart `attempt` (1-based).
    pub fn backoff(&self, attempt: u32) -> Duration {
        let base = self
            .initial_backoff
            .saturating_mul(1u32.checked_shl(attempt.saturating_sub(1)).unwrap_or(u32::MAX))
            .min(self.max_backoff);
        let mut b = [0u8; 2];
        let _ = getrandom::getrandom(&mut b);
        let unit = f64::from(u16::from_ne_bytes(b)) / f64::from(u16::MAX); // 0..=1
        let factor = 1.0 + self.jitter.clamp(0.0, 1.0) * (unit * 2.0 - 1.0);
        base.mul_f64(factor.max(0.0)).min(self.max_backoff)
    }
}

#[derive(Debug, Clone)]
pub struct SupervisorConfig {
    pub restart: RestartPolicy,
    /// How long a recorded worker has to bind again after a controller
    /// restart before it is fenced and replaced.
    pub adopt_timeout: Duration,
    /// Exit polling (when no pidfd) and log rotation interval.
    pub poll_interval: Duration,
    /// Hard requirements every workload carries.
    pub requirements: WorkloadRequirements,
}

impl Default for SupervisorConfig {
    fn default() -> Self {
        Self {
            restart: RestartPolicy::default(),
            adopt_timeout: Duration::from_secs(10),
            poll_interval: Duration::from_millis(500),
            requirements: WorkloadRequirements::default(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum InstanceState {
    Starting,
    Running,
    /// Waiting to restart.
    Backoff,
    Stopping,
    Stopped,
    /// Restart budget spent, or a non-transient start error.
    Failed,
    /// Termination or ownership of a worker could not be established; no
    /// replacement will start.
    Lost,
}

impl InstanceState {
    fn settled(self) -> bool {
        matches!(self, Self::Running | Self::Stopped | Self::Failed | Self::Lost)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct InstanceStatus {
    pub capability: String,
    pub state: InstanceState,
    pub generation: Option<u64>,
    pub pid: Option<u32>,
    pub restarts: u32,
    /// The current generation was re-adopted, not spawned by this process.
    pub adopted: bool,
    pub reason: Option<String>,
}

impl InstanceStatus {
    /// Whether the capability serves. Anything else answers `unavailable`.
    pub fn available(&self) -> bool {
        self.state == InstanceState::Running
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case", tag = "event")]
pub enum SupervisorEvent {
    Spawned { generation: u64, pid: Option<u32> },
    Adopted { generation: u64, pid: u32 },
    AdoptionFailed { generation: u64, pid: u32, reason: String },
    Ready { generation: u64 },
    StartFailed { generation: Option<u64>, reason: String },
    Exited { generation: u64, code: Option<i32> },
    ConnectionLost { generation: u64 },
    /// The generation was fenced in the host (`uncertain` lists requests
    /// that resolved uncertain) and its process terminated (`confirmed`).
    Fenced { generation: u64, pid: Option<u32>, uncertain: Vec<String>, confirmed: bool },
    Backoff { attempt: u32, delay_ms: u64 },
    BudgetExhausted { restarts: u32 },
    Stopped { generation: Option<u64> },
    Lost { reason: String },
}

#[derive(Debug, thiserror::Error)]
pub enum SupervisorError {
    #[error(transparent)]
    Workload(#[from] WorkloadError),
    #[error(transparent)]
    Host(#[from] HostError),
    #[error("{0} is already supervised")]
    AlreadySupervised(String),
    #[error("{0} is not supervised")]
    NotSupervised(String),
    #[error("invalid {0}")]
    Invalid(&'static str),
    #[error("supervisor task ended: {0}")]
    Task(String),
}

const HISTORY: usize = 256;

type History = Arc<Mutex<VecDeque<SupervisorEvent>>>;

enum Control {
    Stop(oneshot::Sender<Result<(), SupervisorError>>),
}

/// Lifecycle operations the supervisor needs beyond desired/observed state.
pub trait ProcessSupervisorBackend: WorkloadBackend + Send + 'static {
    fn generation_high_water(&self) -> u64;
    fn report(&self) -> CapabilityReport;
    fn stop_timeouts(&self) -> (Duration, Duration);
    fn claim(&mut self, capability: &str) -> Result<Claim, WorkloadError>;
    fn mark_registered(&mut self, id: &WorkloadId) -> Result<(), WorkloadError>;
    fn pid(&self, id: &WorkloadId) -> Option<u32>;
    fn prune(&mut self, capability: &str, keep_generation: u64);
    fn rotate_logs(&self, capability: &str);
    fn refresh(&mut self, id: &WorkloadId) -> Result<Exit, WorkloadError>;
    fn begin_stop(&mut self, id: &WorkloadId, requested: bool) -> Result<(), WorkloadError>;
    fn signal(&mut self, id: &WorkloadId, signal: i32) -> Result<Exit, WorkloadError>;
    fn give_up(&mut self, id: &WorkloadId, reason: &str) -> Result<(), WorkloadError>;
    fn fence_unclaimed(&mut self, keep: &BTreeSet<String>) -> Result<Vec<WorkloadId>, WorkloadError>;
    fn views(&self) -> Vec<WorkloadView>;
    fn spawns(&self, capability: &str) -> u64;
}

struct Instance {
    status: watch::Receiver<InstanceStatus>,
    history: History,
    control: mpsc::Sender<Control>,
    task: tokio::task::JoinHandle<()>,
}

struct Inner<B: ProcessSupervisorBackend> {
    host: Host,
    backend: Arc<Mutex<B>>,
    config: SupervisorConfig,
    stop_grace: Duration,
    kill_wait: Duration,
    report: CapabilityReport,
    instances: Mutex<HashMap<String, Instance>>,
}

/// The process manager for one controller. Cheap to clone.
pub struct Supervisor<B: ProcessSupervisorBackend = NativeProcessBackend> {
    inner: Arc<Inner<B>>,
}

// Handles share the running owner; the backend itself need not be cloneable.
impl<B: ProcessSupervisorBackend> Clone for Supervisor<B> {
    fn clone(&self) -> Self {
        Self { inner: Arc::clone(&self.inner) }
    }
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

async fn with_backend<B: ProcessSupervisorBackend, T, F>(backend: &Arc<Mutex<B>>, f: F) -> Result<T, SupervisorError>
where
    F: FnOnce(&mut B) -> Result<T, WorkloadError> + Send + 'static,
    T: Send + 'static,
{
    let b = backend.clone();
    tokio::task::spawn_blocking(move || f(&mut lock(&b)))
        .await
        .map_err(|e| SupervisorError::Task(e.to_string()))?
        .map_err(SupervisorError::from)
}

impl<B: ProcessSupervisorBackend> Supervisor<B> {
    /// Take ownership of a backend (whose state dir is locked) for `host`.
    /// Later generations are numbered above anything the journal recorded.
    pub fn new(host: Host, backend: B, config: SupervisorConfig) -> Self {
        host.reserve_generations(backend.generation_high_water());
        let report = backend.report();
        let (stop_grace, kill_wait) = backend.stop_timeouts();
        Self {
            inner: Arc::new(Inner {
                host,
                backend: Arc::new(Mutex::new(backend)),
                config,
                stop_grace,
                kill_wait,
                report,
                instances: Mutex::new(HashMap::new()),
            }),
        }
    }

    pub fn host(&self) -> &Host {
        &self.inner.host
    }

    /// Enforcement mode, persistence boundary and evidence level.
    pub fn report(&self) -> &CapabilityReport {
        &self.inner.report
    }

    /// Start supervising a capability and wait until it serves, or until
    /// the supervisor gives up (`failed` or `lost`).
    pub async fn start(&self, doc: ManifestDocument) -> Result<InstanceStatus, SupervisorError> {
        let capability = doc.manifest.id.clone();
        let digest = doc
            .manifest
            .artifact_sha256
            .clone()
            .ok_or(SupervisorError::Invalid("manifest without artifact_sha256"))?
            .to_ascii_lowercase();
        let mut status_rx = {
            let mut instances = lock(&self.inner.instances);
            if let Some(i) = instances.get(&capability) {
                if !matches!(i.status.borrow().state, InstanceState::Stopped) || !i.task.is_finished() {
                    return Err(SupervisorError::AlreadySupervised(capability));
                }
            }
            let (status_tx, status_rx) = watch::channel(InstanceStatus {
                capability: capability.clone(),
                state: InstanceState::Starting,
                generation: None,
                pid: None,
                restarts: 0,
                adopted: false,
                reason: None,
            });
            let history: History = Arc::new(Mutex::new(VecDeque::new()));
            let (control_tx, control_rx) = mpsc::channel(4);
            let run = Run {
                inner: self.inner.clone(),
                capability: capability.clone(),
                digest,
                doc,
                status: status_tx,
                history: history.clone(),
                control: control_rx,
            };
            let task = ozma_capability::spawn_named(&format!("ozma-workload-{capability}"), run.run());
            instances.insert(
                capability.clone(),
                Instance {
                    status: status_rx.clone(),
                    history,
                    control: control_tx,
                    task,
                },
            );
            status_rx
        };
        let s = status_rx
            .wait_for(|s| s.state.settled())
            .await
            .map_err(|_| SupervisorError::Task("supervisor task ended".into()))?
            .clone();
        Ok(s)
    }

    /// Stop a capability: unload it from the host (drain, unregister), then
    /// terminate its worker and confirm exit. Refused while dependents use it.
    pub async fn stop(&self, capability: &str) -> Result<(), SupervisorError> {
        let control = {
            let instances = lock(&self.inner.instances);
            instances
                .get(capability)
                .map(|i| i.control.clone())
                .ok_or_else(|| SupervisorError::NotSupervised(capability.into()))?
        };
        let (tx, rx) = oneshot::channel();
        if control.send(Control::Stop(tx)).await.is_err() {
            return Ok(()); // already ended (stopped)
        }
        rx.await.map_err(|_| SupervisorError::Task("supervisor task ended".into()))?
    }

    pub fn status(&self, capability: &str) -> Option<InstanceStatus> {
        lock(&self.inner.instances)
            .get(capability)
            .map(|i| i.status.borrow().clone())
    }

    pub fn watch(&self, capability: &str) -> Option<watch::Receiver<InstanceStatus>> {
        lock(&self.inner.instances).get(capability).map(|i| i.status.clone())
    }

    /// Recent supervision events of a capability, oldest first.
    pub fn history(&self, capability: &str) -> Vec<SupervisorEvent> {
        lock(&self.inner.instances)
            .get(capability)
            .map(|i| lock(&i.history).iter().cloned().collect())
            .unwrap_or_default()
    }

    /// Workers this controller process spawned for a capability.
    pub async fn spawns(&self, capability: &str) -> Result<u64, SupervisorError> {
        let c = capability.to_string();
        with_backend(&self.inner.backend, move |b| Ok(b.spawns(&c))).await
    }

    pub async fn workloads(&self) -> Result<Vec<WorkloadView>, SupervisorError> {
        with_backend(&self.inner.backend, |b| Ok(b.views())).await
    }

    /// After starting every configured capability: fence recorded workers
    /// of capabilities nobody asked for.
    pub async fn fence_unclaimed(&self) -> Result<Vec<WorkloadId>, SupervisorError> {
        let keep: BTreeSet<String> = lock(&self.inner.instances).keys().cloned().collect();
        with_backend(&self.inner.backend, move |b| b.fence_unclaimed(&keep)).await
    }

    /// Stop supervising without touching workers (controller shutdown for a
    /// restart or handover). Workers keep running and the journal keeps
    /// them; the next controller re-adopts them. Releases the state dir
    /// lock once every backend call has returned.
    pub async fn detach(self) {
        let tasks: Vec<_> = lock(&self.inner.instances).drain().map(|(_, i)| i.task).collect();
        for t in &tasks {
            t.abort();
        }
        for t in tasks {
            let _ = t.await;
        }
        let backend = self.inner.backend.clone();
        drop(self);
        while Arc::strong_count(&backend) > 1 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }
}

/// A generation that serves.
struct Gen {
    ticket: Ticket,
    id: WorkloadId,
    pid: Option<u32>,
    started: Instant,
}

enum LaunchError {
    /// Transient: counts against the budget, then retries.
    Retry(String),
    /// Not transient (admission, artifact, requirements).
    Fatal(String),
    /// No replacement may start.
    Lost(String),
}

enum Outcome {
    Stop(oneshot::Sender<Result<(), SupervisorError>>),
    Exited(Exit),
    ConnectionLost,
    Detached,
}

struct Run<B: ProcessSupervisorBackend> {
    inner: Arc<Inner<B>>,
    capability: String,
    digest: String,
    doc: ManifestDocument,
    status: watch::Sender<InstanceStatus>,
    history: History,
    control: mpsc::Receiver<Control>,
}

impl<B: ProcessSupervisorBackend> Run<B> {
    fn event(&self, e: SupervisorEvent) {
        info!(capability = %self.capability, event = ?e, "supervisor");
        let mut h = lock(&self.history);
        if h.len() == HISTORY {
            h.pop_front();
        }
        h.push_back(e);
    }

    fn set(&self, f: impl FnOnce(&mut InstanceStatus)) {
        self.status.send_modify(f);
    }

    async fn backend<T, F>(&self, f: F) -> Result<T, SupervisorError>
    where
        F: FnOnce(&mut B) -> Result<T, WorkloadError> + Send + 'static,
        T: Send + 'static,
    {
        with_backend(&self.inner.backend, f).await
    }

    async fn run(mut self) {
        let policy = self.inner.config.restart.clone();
        let mut window: VecDeque<Instant> = VecDeque::new();
        let mut restarts = 0u32;
        let mut first = true;
        loop {
            self.set(|s| {
                s.state = InstanceState::Starting;
                s.reason = None;
            });
            let launched = if std::mem::take(&mut first) {
                self.first_launch().await
            } else {
                self.spawn_new().await
            };
            let reason = match launched {
                Ok(gen) => {
                    self.set(|s| {
                        s.state = InstanceState::Running;
                        s.generation = Some(gen.ticket.generation);
                        s.pid = gen.pid;
                    });
                    let outcome = self.supervise(&gen).await;
                    match outcome {
                        Outcome::Detached => return,
                        Outcome::Stop(reply) => {
                            let r = self.terminate_stopped(&gen).await;
                            if r.is_ok() {
                                self.stopped(Some(gen.ticket.generation));
                                let _ = reply.send(r);
                                return;
                            }
                            // Termination unconfirmed: the instance is lost.
                            let _ = reply.send(r);
                            return self.lost("worker did not exit on stop".into()).await;
                        }
                        Outcome::Exited(exit) => {
                            let code = match exit {
                                Exit::Exited(c) => c,
                                _ => None,
                            };
                            self.event(SupervisorEvent::Exited {
                                generation: gen.ticket.generation,
                                code,
                            });
                        }
                        Outcome::ConnectionLost => {
                            self.event(SupervisorEvent::ConnectionLost {
                                generation: gen.ticket.generation,
                            });
                        }
                    }
                    if !self.fence(gen.ticket.generation, &gen.id, gen.pid).await {
                        return self.lost("worker termination could not be confirmed".into()).await;
                    }
                    if gen.started.elapsed() >= policy.stable_after {
                        window.clear();
                    }
                    "worker exited or lost its connection".to_string()
                }
                Err(LaunchError::Fatal(reason)) => {
                    self.set(|s| {
                        s.state = InstanceState::Failed;
                        s.reason = Some(reason.clone());
                        s.pid = None;
                    });
                    return self.park().await;
                }
                Err(LaunchError::Lost(reason)) => return self.lost(reason).await,
                Err(LaunchError::Retry(reason)) => reason,
            };
            // Restart accounting.
            let now = Instant::now();
            while window.front().is_some_and(|t| now.duration_since(*t) > policy.window) {
                window.pop_front();
            }
            if window.len() as u32 >= policy.max_restarts {
                self.event(SupervisorEvent::BudgetExhausted { restarts });
                warn!(capability = %self.capability, restarts, "restart budget exhausted; capability unavailable");
                self.set(|s| {
                    s.state = InstanceState::Failed;
                    s.reason = Some(format!("restart budget exhausted: {reason}"));
                    s.pid = None;
                });
                return self.park().await;
            }
            window.push_back(now);
            restarts += 1;
            let delay = policy.backoff(window.len() as u32);
            self.event(SupervisorEvent::Backoff {
                attempt: window.len() as u32,
                delay_ms: delay.as_millis() as u64,
            });
            self.set(|s| {
                s.state = InstanceState::Backoff;
                s.restarts = restarts;
                s.pid = None;
                s.reason = Some(reason.clone());
            });
            tokio::select! {
                _ = tokio::time::sleep(delay) => {}
                ctl = self.control.recv() => match ctl {
                    Some(Control::Stop(reply)) => {
                        let r = self.unload().await;
                        if r.is_ok() {
                            self.stopped(None);
                            let _ = reply.send(r);
                            return;
                        }
                        let _ = reply.send(r);
                        return self.park().await;
                    }
                    None => return,
                }
            }
        }
    }

    fn stopped(&self, generation: Option<u64>) {
        self.event(SupervisorEvent::Stopped { generation });
        self.set(|s| {
            s.state = InstanceState::Stopped;
            s.pid = None;
        });
    }

    async fn lost(&mut self, reason: String) {
        warn!(capability = %self.capability, %reason, "capability lost; no replacement will start");
        self.event(SupervisorEvent::Lost { reason: reason.clone() });
        self.set(|s| {
            s.state = InstanceState::Lost;
            s.reason = Some(reason);
        });
        self.park().await;
    }

    /// Nothing runs; answer stop requests until stopped.
    async fn park(&mut self) {
        while let Some(Control::Stop(reply)) = self.control.recv().await {
            let r = self.unload().await;
            if r.is_ok() && self.status.borrow().state != InstanceState::Lost {
                self.stopped(None);
                let _ = reply.send(r);
                return;
            }
            let _ = reply.send(r);
        }
    }

    async fn unload(&self) -> Result<(), SupervisorError> {
        match self.inner.host.unload(&self.capability).await {
            Ok(()) => Ok(()),
            Err(HostError::InUse { capability, dependents }) => Err(HostError::InUse { capability, dependents }.into()),
            Err(_) => Ok(()), // not loaded
        }
    }

    async fn first_launch(&mut self) -> Result<Gen, LaunchError> {
        let cap = self.capability.clone();
        let claim = self
            .backend(move |b| b.claim(&cap))
            .await
            .map_err(|e| LaunchError::Retry(e.to_string()))?;
        match claim {
            Claim::None => self.spawn_new().await,
            Claim::Lost { reason, .. } => Err(LaunchError::Lost(reason)),
            Claim::Verified {
                id,
                generation,
                artifact_digest,
                launch_handle,
                pid,
                registered,
            } => {
                let readmitted = if artifact_digest != self.digest {
                    Err("recorded worker runs another artifact".to_string())
                } else {
                    // A worker that reached register reconnects with
                    // hello.readmit (ABI 1.1) and is re-adopted, not
                    // replaced; one that had not connects with a plain hello.
                    self.inner
                        .host
                        .readmit(&self.doc, generation, &launch_handle, registered)
                        .map_err(|e| e.to_string())
                };
                let result = match readmitted {
                    Ok(ticket) => self.ready(ticket, id.clone(), Some(pid), true).await,
                    Err(reason) => {
                        self.event(SupervisorEvent::AdoptionFailed { generation, pid, reason });
                        if self.fence(generation, &id, Some(pid)).await {
                            Err(LaunchError::Retry("adoption refused".into()))
                        } else {
                            Err(LaunchError::Lost("recorded worker did not exit".into()))
                        }
                    }
                };
                match result {
                    Ok(g) => Ok(g),
                    // The recorded worker was fenced; start a fresh one.
                    Err(LaunchError::Retry(_)) => self.spawn_new().await,
                    Err(e) => Err(e),
                }
            }
        }
    }

    async fn spawn_new(&mut self) -> Result<Gen, LaunchError> {
        let ticket = self
            .inner
            .host
            .admit(&self.doc)
            .map_err(|e| LaunchError::Fatal(format!("admission: {e}")))?;
        let generation = ticket.generation;
        let id = WorkloadId::for_generation(&self.capability, generation).map_err(|e| LaunchError::Fatal(e.to_string()))?;
        let desired = WorkloadDesired {
            id: id.clone(),
            revision: 1,
            backend: BackendKind::NativeProcess,
            phase: DesiredPhase::Running,
            artifact_digest: self.digest.clone(),
            requirements: self.inner.config.requirements.clone(),
            admission_reservation_id: None,
        };
        let secret = LaunchSecret {
            environment: self.inner.host.launch_environment(&ticket),
        };
        let id2 = id.clone();
        let spawned = self
            .backend(move |b| {
                if let Err(error) = b.prepare_launch(&id2, secret) {
                    let _ = b.cancel_launch(&id2);
                    return Err(error);
                }
                if let Err(error) = b.apply(&desired) {
                    let _ = b.cancel_launch(&id2);
                    return Err(error);
                }
                Ok(b.pid(&id2))
            })
            .await;
        let pid = match spawned {
            Ok(pid) => pid,
            Err(e) => {
                // Roll the admitted generation back in the host.
                self.inner.host.fence_generation(&self.capability, generation);
                let _ = self.inner.host.activate(&ticket).await;
                let reason = e.to_string();
                self.event(SupervisorEvent::StartFailed {
                    generation: Some(generation),
                    reason: reason.clone(),
                });
                return Err(match e {
                    SupervisorError::Workload(WorkloadError::Lost) => LaunchError::Lost(reason),
                    SupervisorError::Workload(
                        WorkloadError::RequirementsUnsatisfied(_) | WorkloadError::Invalid(_),
                    ) => LaunchError::Fatal(reason),
                    SupervisorError::Workload(WorkloadError::Backend(m))
                        if m.contains("artifact") || m.contains("dedicated") =>
                    {
                        LaunchError::Fatal(reason)
                    }
                    _ => LaunchError::Retry(reason),
                });
            }
        };
        self.event(SupervisorEvent::Spawned { generation, pid });
        self.set(|s| s.pid = pid);
        // Keep the journal small: older terminal generations go.
        let cap = self.capability.clone();
        let _ = self.backend(move |b| {
            b.prune(&cap, generation);
            Ok(())
        })
        .await;
        self.ready(ticket, id, pid, false).await
    }

    /// Readiness through the host lifecycle, raced against the worker's
    /// exit (and, for adoption, a deadline). On failure the worker is fenced.
    async fn ready(&mut self, ticket: Ticket, id: WorkloadId, pid: Option<u32>, adopted: bool) -> Result<Gen, LaunchError> {
        let generation = ticket.generation;
        let host = self.inner.host.clone();
        let deadline = tokio::time::sleep(if adopted {
            self.inner.config.adopt_timeout
        } else {
            Duration::from_secs(24 * 3600)
        });
        tokio::pin!(deadline);
        let result = {
            let act = host.activate(&ticket);
            tokio::pin!(act);
            let exited = self.wait_exit(&id);
            tokio::pin!(exited);
            tokio::select! {
                r = &mut act => r,
                _ = &mut exited => {
                    host.fence_generation(&self.capability, generation);
                    act.await
                }
                _ = &mut deadline => {
                    host.fence_generation(&self.capability, generation);
                    act.await
                }
            }
        };
        match result {
            Ok(_) => {
                // Durable registration record for readmit after a restart.
                let rid = id.clone();
                if let Err(e) = self.backend(move |b| b.mark_registered(&rid)).await {
                    warn!(capability = %self.capability, generation, %e, "could not record the registration");
                }
                if adopted {
                    self.event(SupervisorEvent::Adopted {
                        generation,
                        pid: pid.unwrap_or_default(),
                    });
                } else {
                    self.event(SupervisorEvent::Ready { generation });
                }
                self.set(|s| s.adopted = adopted);
                Ok(Gen {
                    ticket,
                    id,
                    pid,
                    started: Instant::now(),
                })
            }
            Err(e) => {
                let reason = format!("not ready: {e}");
                if adopted {
                    self.event(SupervisorEvent::AdoptionFailed {
                        generation,
                        pid: pid.unwrap_or_default(),
                        reason: reason.clone(),
                    });
                } else {
                    self.event(SupervisorEvent::StartFailed {
                        generation: Some(generation),
                        reason: reason.clone(),
                    });
                }
                if self.fence(generation, &id, pid).await {
                    Err(LaunchError::Retry(reason))
                } else {
                    Err(LaunchError::Lost(format!("{reason}; worker did not exit")))
                }
            }
        }
    }

    /// Resolves when the worker's exit is confirmed (or it turns uncertain).
    /// Also rotates the capability's log on every poll. Owns its inputs so
    /// it can run alongside other borrows of the run state.
    fn wait_exit(&self, id: &WorkloadId) -> impl std::future::Future<Output = Exit> + Send + 'static {
        let inner = self.inner.clone();
        let capability = self.capability.clone();
        let id = id.clone();
        async move {
            let mut tick = tokio::time::interval(inner.config.poll_interval);
            tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                tick.tick().await;
                let i = id.clone();
                let cap = capability.clone();
                match with_backend(&inner.backend, move |b| {
                    b.rotate_logs(&cap);
                    b.refresh(&i)
                })
                .await
                {
                    Ok(Exit::Running) => {}
                    Ok(x) => return x,
                    Err(e) => warn!(%capability, %e, "workload refresh failed"),
                }
            }
        }
    }

    async fn supervise(&mut self, gen: &Gen) -> Outcome {
        let generation = gen.ticket.generation;
        let mut closed = self.inner.host.connection_closed(&self.capability, generation);
        loop {
            let exited = self.wait_exit(&gen.id);
            tokio::pin!(exited);
            let ctl = tokio::select! {
                x = &mut exited => return Outcome::Exited(x),
                _ = async {
                    if let Some(c) = closed.as_mut() {
                        let _ = c.wait_for(|v| *v).await;
                    }
                } => {
                    // A worker that died closes its socket first; give the
                    // exit a moment so it is reported as an exit.
                    return match tokio::time::timeout(Duration::from_millis(200), &mut exited).await {
                        Ok(x) => Outcome::Exited(x),
                        Err(_) => Outcome::ConnectionLost,
                    };
                }
                ctl = self.control.recv() => ctl,
            };
            match ctl {
                None => return Outcome::Detached,
                Some(Control::Stop(reply)) => {
                    self.set(|s| s.state = InstanceState::Stopping);
                    match self.unload().await {
                        Ok(()) => return Outcome::Stop(reply),
                        Err(e) => {
                            let _ = reply.send(Err(e));
                            self.set(|s| s.state = InstanceState::Running);
                            // The connection watch may have been consumed.
                            closed = self.inner.host.connection_closed(&self.capability, generation);
                        }
                    }
                }
            }
        }
    }

    /// Fence a generation: in the host first (outstanding requests become
    /// uncertain, routes unavailable), then terminate the process and
    /// confirm its exit. Returns whether termination was confirmed.
    async fn fence(&self, generation: u64, id: &WorkloadId, pid: Option<u32>) -> bool {
        let uncertain = self.inner.host.fence_generation(&self.capability, generation);
        let confirmed = self.terminate(id, RecordState::Exited).await;
        self.event(SupervisorEvent::Fenced {
            generation,
            pid,
            uncertain,
            confirmed,
        });
        confirmed
    }

    async fn terminate_stopped(&self, gen: &Gen) -> Result<(), SupervisorError> {
        self.inner.host.fence_generation(&self.capability, gen.ticket.generation);
        if self.terminate(&gen.id, RecordState::Stopped).await {
            Ok(())
        } else {
            Err(SupervisorError::Workload(WorkloadError::Lost))
        }
    }

    /// SIGTERM, grace, SIGKILL, wait; without holding the backend across
    /// the waits.
    async fn terminate(&self, id: &WorkloadId, terminal: RecordState) -> bool {
        let i = id.clone();
        let requested = terminal == RecordState::Stopped;
        if self.backend(move |b| b.begin_stop(&i, requested)).await.is_err() {
            return false;
        }
        #[cfg(unix)]
        let steps = [(libc::SIGTERM, self.inner.stop_grace), (libc::SIGKILL, self.inner.kill_wait)];
        #[cfg(not(unix))]
        let steps = [(15, self.inner.stop_grace), (9, self.inner.kill_wait)];
        for (signal, wait) in steps {
            let i = id.clone();
            match self.backend(move |b| b.signal(&i, signal)).await {
                Ok(Exit::Running) => {}
                Ok(Exit::Exited(_)) => return true,
                Ok(Exit::Uncertain) | Err(_) => return false,
            }
            let deadline = Instant::now() + wait;
            while Instant::now() < deadline {
                tokio::time::sleep(Duration::from_millis(20)).await;
                let i = id.clone();
                match self.backend(move |b| b.refresh(&i)).await {
                    Ok(Exit::Running) => {}
                    Ok(Exit::Exited(_)) => return true,
                    Ok(Exit::Uncertain) | Err(_) => return false,
                }
            }
        }
        let i = id.clone();
        let _ = self.backend(move |b| b.give_up(&i, "worker did not exit after SIGKILL")).await;
        false
    }
}

impl ProcessSupervisorBackend for NativeProcessBackend {
    fn generation_high_water(&self) -> u64 { NativeProcessBackend::generation_high_water(self) }
    fn report(&self) -> CapabilityReport { NativeProcessBackend::report(self) }
    fn stop_timeouts(&self) -> (Duration, Duration) { (self.config().stop_grace, self.config().kill_wait) }
    fn claim(&mut self, c: &str) -> Result<Claim, WorkloadError> { NativeProcessBackend::claim(self, c) }
    fn mark_registered(&mut self, id: &WorkloadId) -> Result<(), WorkloadError> {
        NativeProcessBackend::mark_registered(self, id)
    }
    fn pid(&self, id: &WorkloadId) -> Option<u32> { NativeProcessBackend::pid(self, id) }
    fn prune(&mut self, c: &str, g: u64) { NativeProcessBackend::prune(self, c, g) }
    fn rotate_logs(&self, c: &str) { NativeProcessBackend::rotate_logs(self, c) }
    fn refresh(&mut self, id: &WorkloadId) -> Result<Exit, WorkloadError> { NativeProcessBackend::refresh(self, id) }
    fn begin_stop(&mut self, id: &WorkloadId, requested: bool) -> Result<(), WorkloadError> { NativeProcessBackend::begin_stop(self, id, requested) }
    fn signal(&mut self, id: &WorkloadId, s: i32) -> Result<Exit, WorkloadError> { NativeProcessBackend::signal(self, id, s) }
    fn give_up(&mut self, id: &WorkloadId, reason: &str) -> Result<(), WorkloadError> { NativeProcessBackend::give_up(self, id, reason) }
    fn fence_unclaimed(&mut self, keep: &BTreeSet<String>) -> Result<Vec<WorkloadId>, WorkloadError> { NativeProcessBackend::fence_unclaimed(self, keep) }
    fn views(&self) -> Vec<WorkloadView> { NativeProcessBackend::views(self) }
    fn spawns(&self, c: &str) -> u64 { NativeProcessBackend::spawns(self, c) }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct RecordingBackend {
        native: NativeProcessBackend,
        spawns_calls: Arc<std::sync::atomic::AtomicUsize>,
        views_calls: Arc<std::sync::atomic::AtomicUsize>,
    }

    impl WorkloadBackend for RecordingBackend {
        fn capabilities(&self) -> ozma_capability::workload::BackendCapabilities {
            self.native.capabilities()
        }
        fn inspect(&mut self, id: &WorkloadId) -> Result<ozma_capability::workload::WorkloadObserved, WorkloadError> {
            self.native.inspect(id)
        }
        fn apply(&mut self, desired: &WorkloadDesired) -> Result<(), WorkloadError> {
            self.native.apply(desired)
        }
        fn prepare_launch(&mut self, id: &WorkloadId, secret: LaunchSecret) -> Result<(), WorkloadError> {
            self.native.prepare_launch(id, secret)
        }
        fn cancel_launch(&mut self, id: &WorkloadId) -> Result<(), WorkloadError> {
            self.native.cancel_launch(id)
        }
    }

    impl ProcessSupervisorBackend for RecordingBackend {
        fn generation_high_water(&self) -> u64 { self.native.generation_high_water() }
        fn report(&self) -> CapabilityReport { self.native.report() }
        fn stop_timeouts(&self) -> (Duration, Duration) { (self.native.config().stop_grace, self.native.config().kill_wait) }
        fn claim(&mut self, capability: &str) -> Result<Claim, WorkloadError> { self.native.claim(capability) }
        fn mark_registered(&mut self, id: &WorkloadId) -> Result<(), WorkloadError> {
            self.native.mark_registered(id)
        }
        fn pid(&self, id: &WorkloadId) -> Option<u32> { self.native.pid(id) }
        fn prune(&mut self, capability: &str, generation: u64) { self.native.prune(capability, generation) }
        fn rotate_logs(&self, capability: &str) { self.native.rotate_logs(capability) }
        fn refresh(&mut self, id: &WorkloadId) -> Result<Exit, WorkloadError> { self.native.refresh(id) }
        fn begin_stop(&mut self, id: &WorkloadId, requested: bool) -> Result<(), WorkloadError> { self.native.begin_stop(id, requested) }
        fn signal(&mut self, id: &WorkloadId, signal: i32) -> Result<Exit, WorkloadError> { self.native.signal(id, signal) }
        fn give_up(&mut self, id: &WorkloadId, reason: &str) -> Result<(), WorkloadError> { self.native.give_up(id, reason) }
        fn fence_unclaimed(&mut self, keep: &BTreeSet<String>) -> Result<Vec<WorkloadId>, WorkloadError> { self.native.fence_unclaimed(keep) }
        fn views(&self) -> Vec<WorkloadView> {
            self.views_calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            self.native.views()
        }
        fn spawns(&self, capability: &str) -> u64 {
            self.spawns_calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            self.native.spawns(capability)
        }
    }

    #[test]
    fn backoff_grows_and_is_capped() {
        let p = RestartPolicy {
            jitter: 0.0,
            initial_backoff: Duration::from_millis(100),
            max_backoff: Duration::from_millis(1000),
            ..RestartPolicy::default()
        };
        assert_eq!(p.backoff(1), Duration::from_millis(100));
        assert_eq!(p.backoff(2), Duration::from_millis(200));
        assert_eq!(p.backoff(4), Duration::from_millis(800));
        assert_eq!(p.backoff(5), Duration::from_millis(1000));
        assert_eq!(p.backoff(40), Duration::from_millis(1000));
        let j = RestartPolicy { jitter: 0.5, ..p };
        for _ in 0..50 {
            let d = j.backoff(2);
            assert!(d >= Duration::from_millis(100) && d <= Duration::from_millis(300));
        }
    }

    #[tokio::test]
    async fn supervisor_uses_injected_backend_for_queries_and_fencing() {
        let dir = tempfile::tempdir().unwrap();
        let native = NativeProcessBackend::open(
            crate::native::NativeConfig::new(dir.path()),
            crate::spec::LaunchRegistry::default(),
        ).unwrap();
        let spawns_calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let views_calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let backend = RecordingBackend {
            native,
            spawns_calls: spawns_calls.clone(),
            views_calls: views_calls.clone(),
        };
        let core = ozma_capability::set::CoreDescriptor::from_value(&serde_json::json!({
            "contract": {"major": 1, "minor": 0}, "contracts": [], "topics": [], "reserved_routes": []
        })).unwrap();
        let host = Host::new(
            ozma_capability::host::HostConfig::new(core),
            ozma_capability::signing::ManifestVerifier::default_policy(&[]).unwrap(),
            Arc::new(ozma_capability::host::NoCoreService),
        );
        let supervisor = Supervisor::new(host, backend, SupervisorConfig::default());

        assert_eq!(supervisor.spawns("demo").await.unwrap(), 0);
        assert!(supervisor.workloads().await.unwrap().is_empty());
        assert!(supervisor.fence_unclaimed().await.unwrap().is_empty());
        assert_eq!(spawns_calls.load(std::sync::atomic::Ordering::SeqCst), 1);
        assert_eq!(views_calls.load(std::sync::atomic::Ordering::SeqCst), 1);
        supervisor.detach().await;
    }
}
