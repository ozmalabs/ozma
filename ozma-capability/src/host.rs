// SPDX-License-Identifier: AGPL-3.0-only
//! The capability host: admission, generations, lifecycle, hot update with
//! rollback, generation fencing, launch handles, routing of `http`, `rpc`
//! and `event` with scope, `requires` and `on_behalf_of` checks, receipts
//! for requests from capabilities, and the event bus.
//!
//! The host never calls a capability directly: every exchange goes through
//! a [`Conn`] (one generation's connection), whether the capability runs
//! in-process ([`Host::attach_in_process`]) or as a process over the Unix
//! socket ([`Host::serve_unix`]).

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use bytes::Bytes;
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use tokio::sync::{mpsc, oneshot, watch, Notify};
use tokio::time::Instant;
use tracing::{debug, info, warn};

use crate::capability::{Capability, WsMessage};
use crate::client::CapabilityRuntime;
use crate::context::{Caller, CoreLiteral, Delegated, EventContext, HttpContext, Principal, Publisher, RpcContext, SessionId};
use crate::fault::{Fault, FaultError};
use crate::manifest::{Abi, Manifest, ManifestDocument, ManifestError, Method, Route, TopicRef};
use crate::protocol::{
    check_on_behalf_of, Binding, CoreConnection, InflightAuthority, ReceiveError, Received,
};
use crate::receipts::{Begin, ReceiptScope, Receipts};
use crate::routes::{resolve, Resolution, RouteShape};
use crate::scopes::Scope;
use crate::session::{
    ack_value, lock, now_ms, secret_token, Ack, Chunk, ChunkStream, IdGen, Outstanding, StreamOut,
    StreamPort, Waiter, Writer,
};
use crate::set::{check_update, verify_set, CoreDescriptor, RoutePolicy, SetRules};
use crate::signing::ManifestVerifier;
use crate::streams::{CLOSE_ABORTED, CLOSE_TOO_BIG};
use crate::transport::Endpoint;
use crate::wire::{
    drain_frame_timeout_ms, EventPayload, HttpPayload, HttpResult, LifecyclePayload, Operation,
    Phase, Request, RequestEnvelope, RpcPayload, Sent, WireResult, EVENT_TIMEOUT_MS,
    INLINE_BODY_BYTES, MAX_TIMEOUT_MS,
};
use crate::Rules;

/// WebSocket close code when the principal's session or credential is revoked.
pub const CLOSE_POLICY: u16 = 1008;

/// Headers the core removes before forwarding.
pub const STRIPPED_HEADERS: [&str; 3] = ["authorization", "cookie", "proxy-authorization"];

/// Host configuration.
#[derive(Clone)]
pub struct HostConfig {
    pub core: CoreDescriptor,
    pub route_policy: RoutePolicy,
    pub rules: Rules,
    pub receipt_ttl_ms: u64,
    pub stream_window: u32,
    /// Bounded queue per event subscriber; overflow drops the oldest.
    pub event_queue: usize,
    /// How long `activate` waits for a process capability to connect.
    pub connect_timeout: Duration,
    /// Peer UIDs allowed on the Unix socket. `None`: the core's own UID.
    pub allowed_uids: Option<Vec<u32>>,
}

impl HostConfig {
    pub fn new(core: CoreDescriptor) -> Self {
        Self {
            core,
            route_policy: RoutePolicy::default(),
            rules: Rules::default(),
            receipt_ttl_ms: 600_000,
            stream_window: 8,
            event_queue: 256,
            connect_timeout: Duration::from_secs(10),
            allowed_uids: None,
        }
    }

    pub fn abi(&self) -> Abi {
        self.core.contract
    }
}

/// A call to a contract the core provides.
#[derive(Debug, Clone)]
pub struct CoreCall {
    pub caller: Caller,
    pub contract: String,
    pub major: u32,
    pub method: String,
    pub args: Map<String, Value>,
    pub delegated: Option<Delegated>,
}

/// The core's own contracts (`org.ozma.controller.core` and similar).
#[async_trait]
pub trait CoreService: Send + Sync + 'static {
    async fn call(&self, call: CoreCall) -> Result<Value, FaultError>;
}

/// A core with no contract methods: every call is `unsupported`.
#[derive(Debug, Default)]
pub struct NoCoreService;

#[async_trait]
impl CoreService for NoCoreService {
    async fn call(&self, call: CoreCall) -> Result<Value, FaultError> {
        Err(FaultError::new(
            Fault::Unsupported,
            format!("{}.{} is not implemented", call.contract, call.method),
        ))
    }
}

/// Host errors.
#[derive(Debug, Clone, thiserror::Error)]
pub enum HostError {
    #[error(transparent)]
    Manifest(#[from] ManifestError),
    #[error(transparent)]
    Fault(#[from] FaultError),
    #[error("{capability} is in use by {dependents:?}")]
    InUse {
        capability: String,
        dependents: Vec<String>,
    },
}

impl HostError {
    pub fn fault(&self) -> Fault {
        match self {
            HostError::Manifest(_) => Fault::InvalidRequest,
            HostError::Fault(f) => f.fault,
            HostError::InUse { .. } => Fault::Conflict,
        }
    }
}

/// An admitted generation, ready to be started.
#[derive(Debug, Clone)]
pub struct Ticket {
    pub capability: String,
    pub generation: u64,
    /// Secret. Deliver via `OZMA_CAPABILITY_LAUNCH_HANDLE`, never argv.
    pub launch_handle: String,
    pub manifest: Arc<Manifest>,
}

/// Host-side phase of a generation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GenerationPhase {
    Admitted,
    Registered,
    Serving,
    Draining,
    Unregistered,
}

struct Generation {
    manifest: Arc<Manifest>,
    phase: GenerationPhase,
    conn: Option<Arc<Conn>>,
    handle: String,
    connected: Option<oneshot::Sender<()>>,
    connected_rx: Option<oneshot::Receiver<()>>,
    /// Fenced by the workload backend: no connection may bind any more.
    fenced: bool,
}

#[derive(Default)]
struct CapabilityEntry {
    active: Option<u64>,
    generations: BTreeMap<u64, Generation>,
}

impl CapabilityEntry {
    /// The manifest that counts for set checks: the active generation's,
    /// or the newest staged one before anything serves.
    fn loaded(&self) -> Option<&Arc<Manifest>> {
        if let Some(g) = self.active.and_then(|a| self.generations.get(&a)) {
            return Some(&g.manifest);
        }
        self.generations
            .values()
            .rev()
            .find(|g| g.phase != GenerationPhase::Unregistered)
            .map(|g| &g.manifest)
    }

    fn active_conn(&self) -> Option<(u64, Arc<Conn>, Arc<Manifest>)> {
        let a = self.active?;
        let g = self.generations.get(&a)?;
        if g.phase != GenerationPhase::Serving {
            return None;
        }
        Some((a, g.conn.clone()?, g.manifest.clone()))
    }
}

#[derive(Default)]
struct State {
    next_generation: u64,
    capabilities: BTreeMap<String, CapabilityEntry>,
    handles: HashMap<String, Binding>,
}

/// The capability host. Cheap to clone.
#[derive(Clone)]
pub struct Host {
    inner: Arc<HostInner>,
}

struct HostInner {
    config: HostConfig,
    verifier: ManifestVerifier,
    core_service: Arc<dyn CoreService>,
    state: Mutex<State>,
    ids: IdGen,
    receipts: Mutex<Receipts>,
    bus: Bus,
    socket: Mutex<Option<std::path::PathBuf>>,
}

/// Authenticated caller, as the edge's auth layer established it.
#[derive(Debug, Clone)]
pub struct Authenticated {
    pub principal: Principal,
    /// Granted scopes, unexpanded.
    pub scopes: Vec<Scope>,
    pub session: Option<SessionId>,
}

/// Request body handed to [`Host::http`].
#[derive(Debug)]
pub enum CallBody {
    Empty,
    Bytes(Bytes),
    /// Streamed (larger than 32 KiB or of unknown length). An `Err` aborts it.
    Stream(mpsc::Receiver<Result<Bytes, ()>>),
}

/// One request from the edge.
#[derive(Debug)]
pub struct HttpCall {
    pub method: Method,
    /// Raw, percent-encoded path as received.
    pub path: String,
    pub query: String,
    /// Lowercase names.
    pub headers: Vec<(String, String)>,
    pub body: CallBody,
    pub content_length: Option<u64>,
    pub auth: Option<Authenticated>,
    /// A client-chosen request ID for retries (receipt replay); otherwise
    /// the core assigns a fresh one.
    pub request_id: Option<String>,
}

/// A WebSocket accepted by a capability.
pub struct WsPipe {
    pub to_capability: mpsc::Sender<WsMessage>,
    pub from_capability: ChunkStream,
    pub headers: Vec<(String, String)>,
}

impl std::fmt::Debug for WsPipe {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("WsPipe")
    }
}

/// Response body from a capability.
#[derive(Debug)]
pub enum ReplyBody {
    Bytes(Bytes),
    /// Chunks until `close`; `close` 1011 or the stream ending without close
    /// means the response was aborted.
    Stream(ChunkStream),
}

/// What the edge does with a request.
#[derive(Debug)]
pub enum HttpOutcome {
    Response {
        status: u16,
        headers: Vec<(String, String)>,
        body: ReplyBody,
    },
    WebSocket(WsPipe),
    /// A core route; the edge serves it itself.
    Core { route: Option<String>, params: crate::routes::Params },
    NotFound,
    MethodNotAllowed,
    Unauthenticated,
    PayloadTooLarge,
    Fault(Fault),
}

/// A core-local event subscription.
#[derive(Debug, Clone)]
pub struct LocalEvent {
    pub topic: String,
    pub major: u32,
    pub data: Map<String, Value>,
    pub context: EventContext,
}

#[derive(Debug, Clone)]
struct BusEvent {
    publisher: Publisher,
    topic: String,
    major: u32,
    data: Map<String, Value>,
}

struct Subscriber {
    queue: Mutex<SubscriberQueue>,
    notify: Notify,
}

#[derive(Default)]
struct SubscriberQueue {
    events: VecDeque<BusEvent>,
    dropped: u64,
    seq: u64,
}

struct LocalSubscriber {
    subscription: TopicRef,
    tx: mpsc::Sender<LocalEvent>,
    seq: u64,
}

#[derive(Default)]
struct Bus {
    subscribers: Mutex<HashMap<String, Arc<Subscriber>>>,
    local: Mutex<Vec<LocalSubscriber>>,
}

/// Result of starting a generation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Activation {
    /// Serving; `replaced` is the generation it took over from.
    Serving { generation: u64, replaced: Option<u64> },
}

impl Host {
    pub fn new(config: HostConfig, verifier: ManifestVerifier, core_service: Arc<dyn CoreService>) -> Self {
        let ttl = config.receipt_ttl_ms;
        Self {
            inner: Arc::new(HostInner {
                config,
                verifier,
                core_service,
                state: Mutex::new(State::default()),
                ids: IdGen::random("c"),
                receipts: Mutex::new(Receipts::new(ttl)),
                bus: Bus::default(),
                socket: Mutex::new(None),
            }),
        }
    }

    pub fn config(&self) -> &HostConfig {
        &self.inner.config
    }

    /// Verify a manifest's signatures under the crypto policy, check the set
    /// with it added (or replacing its predecessor, for an update), assign a
    /// new generation and issue its launch handle.
    pub fn admit(&self, doc: &ManifestDocument) -> Result<Ticket, HostError> {
        self.admit_with(doc, None)
    }

    /// Admit a generation that a previous core process started and the
    /// workload backend still owns (re-adoption after a core restart): the
    /// same checks as [`Host::admit`], but with the generation number and
    /// launch handle the backend recorded, so the running worker can bind
    /// again with the handle it already holds. The generation must be unknown
    /// to this host; later generations are numbered above it.
    pub fn readmit(&self, doc: &ManifestDocument, generation: u64, launch_handle: &str) -> Result<Ticket, HostError> {
        if generation == 0 || !launch_handle.starts_with("lh-") || launch_handle.len() < 8 {
            return Err(FaultError::new(Fault::InvalidRequest, "invalid generation or launch handle").into());
        }
        self.admit_with(doc, Some((generation, launch_handle.to_string())))
    }

    /// Number later generations above `at_least`. A core that restarts calls
    /// this with the highest generation its workload backend recorded, so
    /// generation numbers are never reused across core processes.
    pub fn reserve_generations(&self, at_least: u64) {
        let mut state = lock(&self.inner.state);
        state.next_generation = state.next_generation.max(at_least);
    }

    fn admit_with(&self, doc: &ManifestDocument, assigned: Option<(u64, String)>) -> Result<Ticket, HostError> {
        self.inner.verifier.verify(doc)?;
        let manifest = Arc::new(doc.manifest.clone());
        let rules = &self.inner.config.rules;
        let set_rules = SetRules {
            routes: &*rules.routes,
            topics: &*rules.topics,
            policy: &self.inner.config.route_policy,
        };
        let mut state = lock(&self.inner.state);
        let loaded: Vec<Arc<Manifest>> = state
            .capabilities
            .values()
            .filter_map(|c| c.loaded().cloned())
            .collect();
        let loaded_refs: Vec<&Manifest> = loaded.iter().map(|m| &**m).collect();
        let existing = state.capabilities.get(&manifest.id);
        if let Some(entry) = existing {
            let staged = entry.generations.iter().any(|(g, gen)| {
                Some(*g) != entry.active
                    && matches!(gen.phase, GenerationPhase::Admitted | GenerationPhase::Registered)
            });
            if staged && entry.active.is_some() {
                return Err(FaultError::new(Fault::Conflict, format!("{} has an update staged", manifest.id)).into());
            }
            check_update(&loaded_refs, &manifest, &self.inner.config.core, &set_rules)?;
        } else {
            let mut set = loaded_refs.clone();
            set.push(&manifest);
            verify_set(&set, &self.inner.config.core, &set_rules)?;
        }
        let (generation, launch_handle) = match assigned {
            Some((generation, handle)) => {
                let known = state
                    .capabilities
                    .values()
                    .any(|c| c.generations.contains_key(&generation));
                if known || state.handles.contains_key(&handle) {
                    return Err(FaultError::new(Fault::Conflict, format!("generation {generation} is already known")).into());
                }
                state.next_generation = state.next_generation.max(generation);
                (generation, handle)
            }
            None => {
                state.next_generation += 1;
                (state.next_generation, format!("lh-{}", secret_token(24)?))
            }
        };
        let (tx, rx) = oneshot::channel();
        state
            .capabilities
            .entry(manifest.id.clone())
            .or_default()
            .generations
            .insert(
                generation,
                Generation {
                    manifest: manifest.clone(),
                    phase: GenerationPhase::Admitted,
                    conn: None,
                    handle: launch_handle.clone(),
                    connected: Some(tx),
                    connected_rx: Some(rx),
                    fenced: false,
                },
            );
        state.handles.insert(
            launch_handle.clone(),
            Binding {
                capability: manifest.id.clone(),
                generation,
            },
        );
        info!(capability = %manifest.id, generation, "capability admitted");
        Ok(Ticket {
            capability: manifest.id.clone(),
            generation,
            launch_handle,
            manifest,
        })
    }

    /// Environment for a conventional workload backend to start the worker.
    pub fn launch_environment(&self, ticket: &Ticket) -> Vec<(String, String)> {
        let socket = lock(&self.inner.socket)
            .as_ref()
            .map(|p| p.display().to_string())
            .unwrap_or_default();
        vec![
            (crate::wire::ENV_SOCKET.to_string(), socket),
            (crate::wire::ENV_LAUNCH_HANDLE.to_string(), ticket.launch_handle.clone()),
        ]
    }

    /// Connect an in-process Rust capability to an admitted generation.
    pub fn attach_in_process(&self, ticket: &Ticket, capability: Arc<dyn Capability>) -> Arc<CapabilityRuntime> {
        let runtime = CapabilityRuntime::with_rules(ticket.manifest.clone(), capability, self.inner.config.rules.clone());
        self.attach_runtime(ticket, runtime.clone());
        runtime
    }

    /// Connect an in-process capability and return its bound connection
    /// (whose [`crate::client::CoreClient`] makes calls through the host).
    pub async fn connect_in_process(
        &self,
        ticket: &Ticket,
        capability: Arc<dyn Capability>,
    ) -> Result<crate::client::Connection, FaultError> {
        let runtime = CapabilityRuntime::with_rules(ticket.manifest.clone(), capability, self.inner.config.rules.clone());
        let (core_end, cap_end) = crate::transport::in_process();
        let host = self.clone();
        crate::spawn_named(&format!("ozma-capability-host-{}", ticket.capability), async move {
            host.serve_connection(core_end, None).await;
        });
        runtime.connect_endpoint(cap_end, &ticket.launch_handle).await
    }

    /// Connect an existing runtime (for example one that keeps its instance
    /// receipts across generations) to an admitted generation.
    pub fn attach_runtime(&self, ticket: &Ticket, runtime: Arc<CapabilityRuntime>) {
        let (core_end, cap_end) = crate::transport::in_process();
        let host = self.clone();
        crate::spawn_named(&format!("ozma-capability-host-{}", ticket.capability), async move {
            host.serve_connection(core_end, None).await;
        });
        let handle = ticket.launch_handle.clone();
        let name = ticket.capability.clone();
        crate::spawn_named(&format!("ozma-capability-inproc-{name}"), async move {
            match runtime.connect_endpoint(cap_end, &handle).await {
                Ok(mut c) => c.closed().await,
                Err(e) => warn!(capability = %name, %e, "in-process capability failed to connect"),
            }
        });
    }

    /// Listen on a Unix socket for process capabilities. The socket is made
    /// readable and writable by the owner only.
    #[cfg(unix)]
    pub fn serve_unix(&self, path: impl AsRef<std::path::Path>) -> std::io::Result<tokio::task::JoinHandle<()>> {
        use std::os::unix::fs::PermissionsExt;
        let path = path.as_ref().to_path_buf();
        let _ = std::fs::remove_file(&path);
        let listener = tokio::net::UnixListener::bind(&path)?;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))?;
        *lock(&self.inner.socket) = Some(path.clone());
        let host = self.clone();
        // SAFETY: geteuid has no preconditions and cannot fail.
        let own_uid = unsafe { libc::geteuid() };
        let allowed = self.inner.config.allowed_uids.clone().unwrap_or_else(|| vec![own_uid]);
        Ok(crate::spawn_named("ozma-capability-listener", async move {
            loop {
                let (stream, _) = match listener.accept().await {
                    Ok(s) => s,
                    Err(e) => {
                        warn!(%e, "capability socket accept failed");
                        continue;
                    }
                };
                let peer = match crate::transport::unix::peer_credentials(&stream) {
                    Ok(p) => p,
                    Err(e) => {
                        warn!(%e, "no peer credentials; closing");
                        continue;
                    }
                };
                if !allowed.contains(&peer.uid) {
                    warn!(uid = peer.uid, pid = peer.pid, "peer uid not allowed; closing");
                    continue;
                }
                let endpoint = crate::transport::unix::framed(stream, &format!("pid{}", peer.pid));
                let host = host.clone();
                crate::spawn_named("ozma-capability-host-conn", async move {
                    host.serve_connection(endpoint, Some(peer)).await;
                });
            }
        }))
    }

    async fn serve_connection(&self, endpoint: Endpoint, peer: Option<ozma_broker_contracts::PeerCredentials>) {
        let Endpoint { tx, mut rx } = endpoint;
        let config = &self.inner.config;
        let writer = Writer::new(tx);
        let mut proto = CoreConnection::new(config.abi(), config.receipt_ttl_ms, config.stream_window);
        // Hello.
        let first = match tokio::time::timeout(config.connect_timeout, rx.recv()).await {
            Ok(Some(Ok(body))) => body,
            _ => return,
        };
        let inner = self.inner.clone();
        let lookup = |h: &str| lock(&inner.state).handles.get(h).cloned();
        let manifest_of = |b: &Binding| {
            lock(&inner.state)
                .capabilities
                .get(&b.capability)
                .and_then(|c| c.generations.get(&b.generation))
                .map(|g| g.manifest.clone())
        };
        let (binding, hello_id, result) = match proto.receive_body(&first, &lookup, &manifest_of) {
            Ok(Received::Hello {
                request_id,
                result,
                binding,
            }) => (binding, request_id, result),
            Err(ReceiveError::Refuse(r)) => {
                let _ = writer.respond(&r.request_id, &Err(r.fault.fault)).await;
                // A refused hello leaves the connection unbound; close it.
                writer.close();
                return;
            }
            _ => {
                writer.close();
                return;
            }
        };
        let Some(manifest) = proto.manifest.clone() else {
            writer.close();
            return;
        };
        let (closed_tx, _) = watch::channel(false);
        let conn = Arc::new(Conn {
            closed_tx,
            binding: binding.clone(),
            manifest,
            writer,
            proto: Mutex::new(proto),
            waiters: Outstanding::default(),
            feeds: Mutex::new(HashMap::new()),
            authority: Mutex::new(HashMap::new()),
            websockets: Mutex::new(HashMap::new()),
            closed: AtomicBool::new(false),
            window: config.stream_window as usize,
        });
        let bound = {
            let mut state = lock(&self.inner.state);
            match state
                .capabilities
                .get_mut(&binding.capability)
                .and_then(|c| c.generations.get_mut(&binding.generation))
            {
                Some(g) if g.conn.is_none() && !g.fenced && g.phase != GenerationPhase::Unregistered => {
                    g.conn = Some(conn.clone());
                    Some(g.connected.take())
                }
                _ => None,
            }
        };
        let Some(connected) = bound else {
            // One connection per generation.
            let _ = conn.writer.respond(&hello_id, &Err(Fault::Conflict)).await;
            conn.close();
            return;
        };
        let hello = serde_json::to_value(&result).unwrap_or(Value::Null);
        let _ = conn.writer.respond(&hello_id, &Ok(hello)).await;
        // Only now may `activate` send `register`: the hello reply must be
        // on the wire first.
        if let Some(tx) = connected {
            let _ = tx.send(());
        }
        debug!(capability = %binding.capability, generation = binding.generation, pid = peer.map(|p| p.pid), "capability connected");
        while let Some(frame) = rx.recv().await {
            let Ok(body) = frame else { break };
            if conn.closed.load(Ordering::SeqCst) {
                break;
            }
            let received = lock(&conn.proto).receive_body(&body, &lookup, &manifest_of);
            match received {
                Err(ReceiveError::Close(reason)) => {
                    warn!(capability = %binding.capability, %reason, "closing capability connection");
                    break;
                }
                Err(ReceiveError::Refuse(r)) => {
                    let _ = conn.writer.respond(&r.request_id, &Err(r.fault.fault)).await;
                }
                Ok(Received::Discard) | Ok(Received::Hello { .. }) => {}
                Ok(Received::Response { request_id, result, .. }) => {
                    conn.waiters.resolve(&request_id, result);
                }
                Ok(Received::Request(env)) => self.on_capability_request(&conn, env),
            }
        }
        conn.lost();
        warn!(capability = %binding.capability, generation = binding.generation, "capability connection lost; its routes answer unavailable");
    }

    fn on_capability_request(&self, conn: &Arc<Conn>, env: RequestEnvelope) {
        match &env.request {
            Request::Stream(p) => conn.feed(&env.request_id, p),
            // Delivery is ordered per publisher and topic: publish in the
            // order the frames arrived, not from a task per frame.
            Request::Event(_) => self.publish_in_order(conn, env),
            Request::Rpc(_) => {
                let host = self.clone();
                let conn = conn.clone();
                crate::spawn_named("ozma-capability-host-request", async move {
                    host.serve_capability_request(conn, env).await;
                });
            }
            _ => {}
        }
    }

    /// Publish a capability's event from the connection's read loop, with
    /// the same receipt rules as other requests from capabilities.
    fn publish_in_order(&self, conn: &Arc<Conn>, env: RequestEnvelope) {
        let Request::Event(p) = &env.request else { return };
        let caller = Caller {
            capability: conn.binding.capability.clone(),
            generation: conn.binding.generation,
        };
        let scope = ReceiptScope::Instance(caller.capability.clone());
        let digest = env.digest();
        let begin = lock(&self.inner.receipts).begin(&scope, &env.request_id, digest, now_ms());
        match begin {
            Begin::Run => {
                self.inner
                    .bus_publish(Publisher::Capability(caller), &p.topic, p.major, p.data.clone());
                let result = ack_value();
                lock(&self.inner.receipts).commit(&scope, &env.request_id, digest, result.clone(), now_ms());
                conn.writer.respond_soon(&env.request_id, result);
            }
            Begin::Replay(r) => conn.writer.respond_soon(&env.request_id, r),
            Begin::Wait(w) => {
                let timeout_ms = env.request.timeout_ms().unwrap_or(EVENT_TIMEOUT_MS);
                let deadline = Instant::now() + Duration::from_millis(timeout_ms);
                let conn = conn.clone();
                crate::spawn_named("ozma-capability-host-request", async move {
                    if let Some(r) = crate::receipts::wait_result(w, deadline).await {
                        if Instant::now() < deadline {
                            let _ = conn.writer.respond(&env.request_id, &r).await;
                        }
                    }
                });
            }
        }
    }

    async fn serve_capability_request(&self, conn: Arc<Conn>, env: RequestEnvelope) {
        let caller = Caller {
            capability: conn.binding.capability.clone(),
            generation: conn.binding.generation,
        };
        let timeout_ms = env.request.timeout_ms().unwrap_or(EVENT_TIMEOUT_MS);
        let deadline = Instant::now() + Duration::from_millis(timeout_ms);
        // Checks with no receipt: routing (unavailable, denied) and on_behalf_of.
        let plan = match &env.request {
            Request::Rpc(p) => self.plan_rpc(&conn, p),
            Request::Event(_) => Ok(Plan::Publish),
            _ => Err(Fault::InvalidRequest.into()),
        };
        let plan = match plan {
            Ok(p) => p,
            Err(f) => {
                let _ = conn.writer.respond(&env.request_id, &Err(f.fault)).await;
                return;
            }
        };
        let scope = ReceiptScope::Instance(caller.capability.clone());
        let digest = env.digest();
        let begin = lock(&self.inner.receipts).begin(&scope, &env.request_id, digest, now_ms());
        let result = match begin {
            Begin::Replay(r) => r,
            Begin::Wait(w) => match crate::receipts::wait_result(w, deadline).await {
                Some(r) => r,
                None => return,
            },
            Begin::Run => {
                let result = self.execute(&caller, &env, plan, deadline).await;
                if result == Err(Fault::Uncertain) {
                    // The forwarded outcome is unknown. Keep no receipt here,
                    // so a retry re-forwards with the same forwarded ID and
                    // the provider's receipt decides.
                    lock(&self.inner.receipts).cancel(&scope, &env.request_id, digest, false, now_ms());
                } else {
                    lock(&self.inner.receipts).commit(&scope, &env.request_id, digest, result.clone(), now_ms());
                }
                result
            }
        };
        if Instant::now() < deadline {
            let _ = conn.writer.respond(&env.request_id, &result).await;
        }
    }

    fn plan_rpc(&self, conn: &Arc<Conn>, p: &RpcPayload) -> Result<Plan, FaultError> {
        // `requires` and methods were checked when the frame was received.
        let delegated = match &p.on_behalf_of {
            Some(obo) => {
                let row = lock(&conn.authority).get(obo).cloned();
                Some(check_on_behalf_of(row.as_ref(), obo, conn.binding.generation)?)
            }
            None => None,
        };
        if self
            .inner
            .config
            .core
            .contracts
            .iter()
            .any(|c| c.contract == p.contract && c.major == p.major)
        {
            return Ok(Plan::Core(delegated));
        }
        let state = lock(&self.inner.state);
        let provider = state.capabilities.iter().find_map(|(id, c)| {
            let (_, conn, m) = c.active_conn()?;
            m.provides_contract(&p.contract, p.major).then(|| (id.clone(), conn))
        });
        match provider {
            Some((_, conn)) => Ok(Plan::Forward(conn, delegated)),
            None => Err(FaultError::new(
                Fault::Unavailable,
                format!("no serving provider of {}/{}", p.contract, p.major),
            )),
        }
    }

    async fn execute(&self, caller: &Caller, env: &RequestEnvelope, plan: Plan, deadline: Instant) -> WireResult {
        match (&env.request, plan) {
            (Request::Event(p), Plan::Publish) => {
                self.inner.bus_publish(
                    Publisher::Capability(caller.clone()),
                    &p.topic,
                    p.major,
                    p.data.clone(),
                );
                ack_value()
            }
            (Request::Rpc(p), Plan::Core(delegated)) => {
                let call = CoreCall {
                    caller: caller.clone(),
                    contract: p.contract.clone(),
                    major: p.major,
                    method: p.method.clone(),
                    args: p.args.clone(),
                    delegated,
                };
                match tokio::time::timeout_at(deadline, self.inner.core_service.call(call)).await {
                    Ok(r) => r.map_err(|e| e.fault),
                    Err(_) => Err(Fault::Uncertain),
                }
            }
            (Request::Rpc(p), Plan::Forward(provider, delegated)) => {
                let forwarded = forwarded_id(&caller.capability, &env.request_id);
                let context = RpcContext {
                    caller: caller.clone(),
                    principal: delegated.as_ref().map(|d| d.principal.clone()),
                    scopes: delegated.as_ref().map(|d| d.scopes.clone()),
                    session: delegated.as_ref().and_then(|d| d.session.clone()),
                };
                if let Some(d) = &delegated {
                    lock(&provider.authority).insert(
                        forwarded.clone(),
                        InflightAuthority {
                            operation: Operation::Rpc,
                            generation: provider.binding.generation,
                            websocket: None,
                            answered: false,
                            principal: Some(d.principal.clone()),
                            scopes: Some(d.scopes.clone()),
                            session: d.session.clone(),
                        },
                    );
                }
                let timeout_ms = deadline
                    .saturating_duration_since(Instant::now())
                    .as_millis()
                    .clamp(1, u128::from(MAX_TIMEOUT_MS)) as u64;
                let out = RequestEnvelope::new(
                    forwarded.clone(),
                    Request::Rpc(RpcPayload {
                        contract: p.contract.clone(),
                        major: p.major,
                        method: p.method.clone(),
                        args: p.args.clone(),
                        timeout_ms,
                        on_behalf_of: None,
                        context: Some(context),
                    }),
                );
                let r = provider.call(out, Sent::Rpc, timeout_ms).await;
                lock(&provider.authority).remove(&forwarded);
                r
            }
            _ => Err(Fault::InvalidRequest),
        }
    }

    /// Run register → health → serve on an admitted generation. For an
    /// update, the previous generation keeps serving until the new one is
    /// healthy; then the route table swaps in one step and the old one
    /// drains and unregisters. On failure the new generation is unregistered
    /// and the old one keeps serving (rollback).
    pub async fn activate(&self, ticket: &Ticket) -> Result<Activation, HostError> {
        let result = self.start_generation(ticket).await;
        match result {
            Ok(replaced) => {
                if let Some(old) = replaced {
                    let host = self.clone();
                    let capability = ticket.capability.clone();
                    crate::spawn_named("ozma-capability-retire", async move {
                        host.retire(&capability, old).await;
                    });
                }
                Ok(Activation::Serving {
                    generation: ticket.generation,
                    replaced,
                })
            }
            Err(e) => {
                warn!(capability = %ticket.capability, generation = ticket.generation, %e, "activation failed; rolling back");
                self.unregister_generation(&ticket.capability, ticket.generation).await;
                self.forget_if_empty(&ticket.capability);
                Err(e)
            }
        }
    }

    async fn start_generation(&self, ticket: &Ticket) -> Result<Option<u64>, HostError> {
        let rx = {
            let mut state = lock(&self.inner.state);
            let g = self.generation_mut(&mut state, &ticket.capability, ticket.generation)?;
            g.connected_rx.take()
        };
        if let Some(rx) = rx {
            if tokio::time::timeout(self.inner.config.connect_timeout, rx).await.is_err() {
                return Err(FaultError::new(Fault::Unavailable, "capability did not connect").into());
            }
        }
        let conn = self.conn_of(&ticket.capability, ticket.generation)?;
        let health_ms = ticket.manifest.health_timeout_ms();
        self.lifecycle(&conn, Phase::Register, health_ms).await?;
        self.set_phase(&ticket.capability, ticket.generation, GenerationPhase::Registered);
        self.lifecycle(&conn, Phase::Health, health_ms).await?;
        self.lifecycle(&conn, Phase::Serve, health_ms).await?;
        // Atomic swap of the route table, providers and subscriptions.
        let replaced = {
            let mut state = lock(&self.inner.state);
            let entry = state
                .capabilities
                .get_mut(&ticket.capability)
                .ok_or_else(|| FaultError::new(Fault::NotFound, "capability removed"))?;
            let old = entry.active.replace(ticket.generation);
            if let Some(g) = entry.generations.get_mut(&ticket.generation) {
                g.phase = GenerationPhase::Serving;
            }
            if let Some(g) = old.and_then(|o| entry.generations.get_mut(&o)) {
                g.phase = GenerationPhase::Draining;
            }
            old
        };
        self.inner.ensure_subscriber(&ticket.capability, self.clone());
        info!(capability = %ticket.capability, generation = ticket.generation, ?replaced, "capability serving");
        Ok(replaced)
    }

    async fn lifecycle(&self, conn: &Arc<Conn>, phase: Phase, timeout_ms: u64) -> Result<Value, FaultError> {
        let env = RequestEnvelope::new(
            self.inner.ids.next(),
            Request::Lifecycle(LifecyclePayload {
                phase,
                generation: conn.binding.generation,
                timeout_ms: timeout_ms.clamp(1, MAX_TIMEOUT_MS),
            }),
        );
        conn.call(env, Sent::Lifecycle(phase), timeout_ms)
            .await
            .map_err(|f| FaultError::new(f, format!("lifecycle {phase:?} failed")))
    }

    /// Drain then unregister a generation that left the route table.
    async fn retire(&self, capability: &str, generation: u64) {
        if let Ok(conn) = self.conn_of(capability, generation) {
            let drain_ms = conn.manifest.drain_timeout_ms();
            let frame_ms = drain_frame_timeout_ms(drain_ms);
            let _ = self.lifecycle(&conn, Phase::Drain, frame_ms).await;
            // Drain answered or its deadline passed: whatever the core still
            // has outstanding on this generation is fenced.
            let lost = conn.fence();
            if !lost.is_empty() {
                debug!(capability, generation, ?lost, "fenced as uncertain");
            }
        }
        self.unregister_generation(capability, generation).await;
    }

    async fn unregister_generation(&self, capability: &str, generation: u64) {
        if let Ok(conn) = self.conn_of(capability, generation) {
            let _ = self.lifecycle(&conn, Phase::Unregister, 5_000).await;
            conn.fence();
            conn.close();
        }
        let mut state = lock(&self.inner.state);
        let handle = state
            .capabilities
            .get_mut(capability)
            .and_then(|c| {
                if c.active == Some(generation) {
                    c.active = None;
                }
                c.generations.get_mut(&generation)
            })
            .map(|g| {
                g.phase = GenerationPhase::Unregistered;
                g.conn = None;
                g.handle.clone()
            });
        if let Some(h) = handle {
            state.handles.remove(&h);
        }
        info!(capability, generation, "capability generation unregistered; launch handle revoked");
    }

    /// Unload a capability. Refused while other loaded capabilities require
    /// a contract it provides.
    pub async fn unload(&self, capability: &str) -> Result<(), HostError> {
        let generations: Vec<u64> = {
            let state = lock(&self.inner.state);
            let entry = state
                .capabilities
                .get(capability)
                .ok_or_else(|| FaultError::new(Fault::NotFound, format!("{capability} is not loaded")))?;
            let dependents = Self::dependents_of(&state, capability);
            if !dependents.is_empty() {
                return Err(HostError::InUse {
                    capability: capability.into(),
                    dependents,
                });
            }
            let _ = entry;
            entry_generations(&state, capability)
        };
        {
            let mut state = lock(&self.inner.state);
            if let Some(entry) = state.capabilities.get_mut(capability) {
                if let Some(a) = entry.active.take() {
                    if let Some(g) = entry.generations.get_mut(&a) {
                        g.phase = GenerationPhase::Draining;
                    }
                }
            }
        }
        for g in generations {
            self.retire(capability, g).await;
        }
        lock(&self.inner.state).capabilities.remove(capability);
        lock(&self.inner.bus.subscribers).remove(capability);
        Ok(())
    }

    /// Reference counts: loaded capabilities that require a contract this
    /// one provides.
    pub fn dependents(&self, capability: &str) -> Vec<String> {
        Self::dependents_of(&lock(&self.inner.state), capability)
    }

    fn dependents_of(state: &State, capability: &str) -> Vec<String> {
        let Some(m) = state.capabilities.get(capability).and_then(|c| c.loaded()) else {
            return Vec::new();
        };
        state
            .capabilities
            .iter()
            .filter(|(id, _)| id.as_str() != capability)
            .filter_map(|(id, c)| {
                let other = c.loaded()?;
                other
                    .requires
                    .iter()
                    .any(|r| m.provides_contract(&r.contract, r.major))
                    .then(|| id.clone())
            })
            .collect()
    }

    fn forget_if_empty(&self, capability: &str) {
        let mut state = lock(&self.inner.state);
        let empty = state.capabilities.get(capability).is_some_and(|c| {
            c.active.is_none()
                && c.generations
                    .values()
                    .all(|g| g.phase == GenerationPhase::Unregistered)
        });
        if empty {
            state.capabilities.remove(capability);
        }
    }

    /// The serving generation of a capability.
    pub fn active_generation(&self, capability: &str) -> Option<u64> {
        lock(&self.inner.state).capabilities.get(capability)?.active
    }

    /// Phase of a generation.
    pub fn phase(&self, capability: &str, generation: u64) -> Option<GenerationPhase> {
        Some(
            lock(&self.inner.state)
                .capabilities
                .get(capability)?
                .generations
                .get(&generation)?
                .phase,
        )
    }

    /// Whether a launch handle is currently valid.
    pub fn handle_valid(&self, handle: &str) -> bool {
        lock(&self.inner.state).handles.contains_key(handle)
    }

    /// A receiver that turns `true` when the generation's connection closes
    /// (worker gone, socket closed, fenced or unregistered). `None` while the
    /// generation is unknown or not yet connected.
    pub fn connection_closed(&self, capability: &str, generation: u64) -> Option<watch::Receiver<bool>> {
        let mut state = lock(&self.inner.state);
        let g = self.generation_mut(&mut state, capability, generation).ok()?;
        g.conn.as_ref().map(|c| c.closed_tx.subscribe())
    }

    /// Fence a generation whose worker the workload backend lost or is about
    /// to kill: every request outstanding on it resolves `uncertain`, later
    /// replies are discarded, its routes answer `unavailable` until a new
    /// generation serves, and no connection can bind to it any more (a
    /// pending [`Host::activate`] fails at once). Returns the fenced request
    /// IDs. Idempotent.
    pub fn fence_generation(&self, capability: &str, generation: u64) -> Vec<String> {
        let conn = {
            let mut state = lock(&self.inner.state);
            let Ok(g) = self.generation_mut(&mut state, capability, generation) else {
                return Vec::new();
            };
            g.fenced = true;
            g.connected.take();
            g.conn.clone()
        };
        match conn {
            Some(c) => {
                let fenced = c.lost();
                if !fenced.is_empty() {
                    warn!(capability, generation, ?fenced, "generation fenced; outstanding requests are uncertain");
                }
                fenced
            }
            None => Vec::new(),
        }
    }

    fn generation_mut<'a>(&self, state: &'a mut State, capability: &str, generation: u64) -> Result<&'a mut Generation, FaultError> {
        state
            .capabilities
            .get_mut(capability)
            .and_then(|c| c.generations.get_mut(&generation))
            .ok_or_else(|| FaultError::new(Fault::NotFound, format!("{capability} generation {generation}")))
    }

    fn set_phase(&self, capability: &str, generation: u64, phase: GenerationPhase) {
        if let Ok(g) = self.generation_mut(&mut lock(&self.inner.state), capability, generation) {
            g.phase = phase;
        }
    }

    fn conn_of(&self, capability: &str, generation: u64) -> Result<Arc<Conn>, FaultError> {
        let mut state = lock(&self.inner.state);
        self.generation_mut(&mut state, capability, generation)?
            .conn
            .clone()
            .ok_or_else(|| FaultError::new(Fault::Unavailable, format!("{capability} generation {generation} is not connected")))
    }

    /// Publish a core event on a topic in the core's table.
    pub fn publish_core(&self, topic: &str, major: u32, data: Map<String, Value>) -> Result<(), FaultError> {
        let t = TopicRef {
            topic: topic.into(),
            major,
        };
        if !self.inner.config.core.topics.contains(&t) {
            return Err(FaultError::new(Fault::Denied, format!("{topic}/{major} is not a core topic")));
        }
        self.inner.bus_publish(Publisher::Core(CoreLiteral), topic, major, data);
        Ok(())
    }

    /// Subscribe a core component. Each local subscriber has its own bounded
    /// queue and receives every matching event.
    pub fn subscribe_local(&self, subscription: TopicRef, capacity: usize) -> mpsc::Receiver<LocalEvent> {
        let (tx, rx) = mpsc::channel(capacity.max(1));
        lock(&self.inner.bus.local).push(LocalSubscriber {
            subscription,
            tx,
            seq: 0,
        });
        rx
    }

    /// The principal's session ended or its credential was revoked: close
    /// every WebSocket opened under it with 1008, which ends the authority
    /// `on_behalf_of` could copy from it. Returns how many were closed.
    pub fn revoke_session(&self, session: &SessionId) -> usize {
        let conns: Vec<Arc<Conn>> = lock(&self.inner.state)
            .capabilities
            .values()
            .flat_map(|c| c.generations.values().filter_map(|g| g.conn.clone()))
            .collect();
        conns.iter().map(|c| c.revoke_session(session)).sum()
    }

    /// Verify a stored manifest again (on reopen): the earlier result does
    /// not survive a policy, registry or trust change.
    pub fn reverify(&self, doc: &ManifestDocument) -> Result<(), HostError> {
        self.inner.verifier.verify(doc)?;
        Ok(())
    }

    /// Whether `method path` resolves to one of the core's reserved routes.
    pub fn is_core_route(&self, method: Method, path: &str) -> bool {
        let rules = &self.inner.config.rules;
        let state = lock(&self.inner.state);
        let mut candidates: Vec<(bool, RouteShape<'_>)> = self
            .inner
            .config
            .core
            .reserved_routes
            .iter()
            .map(|r| (true, r.shape()))
            .collect();
        let manifests: Vec<Arc<Manifest>> = state
            .capabilities
            .values()
            .filter_map(|c| c.active_conn().map(|(_, _, m)| m))
            .collect();
        drop(state);
        for m in &manifests {
            candidates.extend(m.routes.iter().map(|r| (false, r.shape())));
        }
        matches!(resolve(&*rules.routes, candidates, method, path), Resolution::Route(true, _))
    }

    /// Who serves `method path`, as [`Host::http`] would resolve it now:
    /// the core, a capability's route (with whether its generation is
    /// connected), or no route. The edge asks before dispatch, for example
    /// to choose how to treat credentials.
    pub fn route_owner(&self, method: Method, path: &str) -> RouteLookup {
        match self.resolve_route(method, path) {
            Resolved::NotFound => RouteLookup::NotFound,
            Resolved::MethodNotAllowed => RouteLookup::MethodNotAllowed,
            Resolved::Core { route, .. } => RouteLookup::Core { route },
            Resolved::Capability { capability, generation, manifest, index, conn } => RouteLookup::Capability(RouteOwner {
                capability,
                generation,
                route: manifest.routes[index].clone(),
                connected: conn.is_some(),
            }),
        }
    }

    fn resolve_route(&self, method: Method, path: &str) -> Resolved {
        let rules = &self.inner.config.rules;
        #[derive(Clone)]
        enum Owner {
            Core(Option<String>),
            Capability(String, u64, usize),
        }
        // Routes of a serving generation stay in the table while its worker
        // is gone, so its requests get a typed `unavailable` (503), not 404.
        let snapshot: Vec<ServingEntry> = {
            let state = lock(&self.inner.state);
            state
                .capabilities
                .iter()
                .filter_map(|(id, c)| {
                    let a = c.active?;
                    let g = c.generations.get(&a)?;
                    let conn = g.conn.clone().filter(|conn| !conn.closed.load(Ordering::SeqCst));
                    Some((id.clone(), a, g.manifest.clone(), conn))
                })
                .collect()
        };
        let core_routes = &self.inner.config.core.reserved_routes;
        let mut candidates: Vec<(Owner, RouteShape<'_>)> = core_routes
            .iter()
            .map(|r| (Owner::Core(r.id.clone()), r.shape()))
            .collect();
        for (id, g, m, _) in &snapshot {
            for (i, r) in m.routes.iter().enumerate() {
                candidates.push((Owner::Capability(id.clone(), *g, i), r.shape()));
            }
        }
        let owner = match resolve(&*rules.routes, candidates, method, path) {
            Resolution::NotFound => return Resolved::NotFound,
            Resolution::MethodNotAllowed => return Resolved::MethodNotAllowed,
            Resolution::Route(Owner::Core(route), params) => return Resolved::Core { route, params },
            Resolution::Route(Owner::Capability(id, g, i), _) => (id, g, i),
        };
        match snapshot.into_iter().find(|(id, g, _, _)| *id == owner.0 && *g == owner.1) {
            Some((capability, generation, manifest, conn)) => Resolved::Capability {
                capability,
                generation,
                manifest,
                index: owner.2,
                conn,
            },
            None => Resolved::NotFound,
        }
    }

    /// Dispatch one edge request.
    pub async fn http(&self, call: HttpCall) -> HttpOutcome {
        let rules = &self.inner.config.rules;
        let (generation, manifest, conn, index) = match self.resolve_route(call.method, &call.path) {
            Resolved::NotFound => return HttpOutcome::NotFound,
            Resolved::MethodNotAllowed => return HttpOutcome::MethodNotAllowed,
            Resolved::Core { route, params } => return HttpOutcome::Core { route, params },
            Resolved::Capability { conn: None, .. } => return HttpOutcome::Fault(Fault::Unavailable),
            Resolved::Capability {
                generation,
                manifest,
                conn: Some(conn),
                index,
                ..
            } => (generation, manifest, conn, index),
        };
        let route = manifest.routes[index].clone();
        let context = match (&call.auth, route.is_unauthenticated()) {
            (_, true) => HttpContext::anonymous(),
            (None, false) => return HttpOutcome::Unauthenticated,
            (Some(auth), false) => {
                HttpContext::authenticated(auth.principal.clone(), auth.scopes.clone(), auth.session.clone())
            }
        };
        // The same check the capability end repeats (scope hierarchy).
        if let Err(f) = crate::protocol::check_context(&route, &context, rules.scopes) {
            return HttpOutcome::Fault(f.fault);
        }
        if let (Some(len), Some(max)) = (call.content_length, route.max_body_bytes) {
            if len > max {
                return HttpOutcome::PayloadTooLarge;
            }
        }
        let request_id = match &call.request_id {
            Some(r) if crate::naming::valid_request_id(r) => r.clone(),
            _ => self.inner.ids.next(),
        };
        self.forward_http(conn, generation, route, context, request_id, call).await
    }

    async fn forward_http(
        &self,
        conn: Arc<Conn>,
        generation: u64,
        route: Route,
        context: HttpContext,
        request_id: String,
        call: HttpCall,
    ) -> HttpOutcome {
        let headers: Vec<(String, String)> = call
            .headers
            .into_iter()
            .map(|(n, v)| (n.to_ascii_lowercase(), v))
            .filter(|(n, _)| !STRIPPED_HEADERS.contains(&n.as_str()))
            .collect();
        let (body_b64, stream_body) = match call.body {
            CallBody::Empty => (None, None),
            CallBody::Bytes(b) if b.len() <= INLINE_BODY_BYTES => (Some(crate::wire::b64_encode(&b)), None),
            CallBody::Bytes(b) => {
                let (tx, rx) = mpsc::channel(1);
                let _ = tx.try_send(Ok(b));
                (None, Some(rx))
            }
            CallBody::Stream(rx) => (None, Some(rx)),
        };
        let timeout_ms = route.timeout_ms();
        let env = RequestEnvelope::new(
            request_id.clone(),
            Request::Http(HttpPayload {
                route: route.id.clone(),
                method: call.method,
                path: call.path,
                query: Some(call.query),
                headers,
                body_b64,
                streamed: stream_body.as_ref().map(|_| true),
                timeout_ms,
                context: context.clone(),
            }),
        );
        lock(&conn.authority).insert(
            request_id.clone(),
            InflightAuthority {
                operation: Operation::Http,
                generation,
                websocket: None,
                answered: false,
                principal: context.principal.clone(),
                scopes: context.scopes.clone(),
                session: context.session.clone(),
            },
        );
        // Open the response side before the capability can answer.
        let response_stream = conn.open_feed(&request_id);
        let sent = Sent::Http(route.kind);
        let (tx, rx) = oneshot::channel();
        lock(&conn.proto).outstanding.insert(request_id.clone(), sent.clone());
        conn.waiters.insert(&request_id, sent, Waiter::Result(tx));
        if conn.writer.request(&env).await.is_err() {
            conn.forget(&request_id);
            return HttpOutcome::Fault(Fault::Unavailable);
        }
        if let Some(body) = stream_body {
            let conn = conn.clone();
            let stream = request_id.clone();
            let limit = route.max_body_bytes;
            crate::spawn_named("ozma-capability-request-body", async move {
                pump_request_body(conn, stream, body, limit, timeout_ms).await;
            });
        }
        let result = match tokio::time::timeout(Duration::from_millis(timeout_ms), rx).await {
            Ok(Ok(r)) => r,
            Ok(Err(_)) => Err(Fault::Uncertain),
            Err(_) => {
                conn.forget(&request_id);
                Err(Fault::Uncertain)
            }
        };
        let upgraded = matches!(&result, Ok(v) if v.get("status") == Some(&Value::from(101)));
        if upgraded {
            // The socket's authority stays nameable until its first close.
            if let Some(a) = lock(&conn.authority).get_mut(&request_id) {
                a.websocket = Some(true);
            }
        } else {
            lock(&conn.authority).remove(&request_id);
        }
        let value = match result {
            Ok(v) => v,
            Err(f) => {
                conn.close_feed(&request_id);
                return HttpOutcome::Fault(f);
            }
        };
        let Ok(result) = serde_json::from_value::<HttpResult>(value) else {
            conn.close_feed(&request_id);
            return HttpOutcome::Fault(Fault::BackendUnavailable);
        };
        if result.status == 101 {
            let (to_tx, to_rx) = mpsc::channel(conn.window);
            lock(&conn.websockets).insert(request_id.clone(), (context.session.clone(), to_tx.clone()));
            let pump_conn = conn.clone();
            let stream = request_id.clone();
            crate::spawn_named("ozma-capability-ws-out", async move {
                pump_websocket(pump_conn, stream, to_rx, timeout_ms).await;
            });
            return HttpOutcome::WebSocket(WsPipe {
                to_capability: to_tx,
                from_capability: response_stream,
                headers: result.headers,
            });
        }
        if result.streamed == Some(true) {
            return HttpOutcome::Response {
                status: result.status,
                headers: result.headers,
                body: ReplyBody::Stream(response_stream),
            };
        }
        conn.close_feed(&request_id);
        let body = match result.body_b64.as_deref().map(crate::wire::b64_decode) {
            Some(Ok(b)) => Bytes::from(b),
            Some(Err(_)) => return HttpOutcome::Fault(Fault::BackendUnavailable),
            None => Bytes::new(),
        };
        HttpOutcome::Response {
            status: result.status,
            headers: result.headers,
            body: ReplyBody::Bytes(body),
        }
    }
}

fn entry_generations(state: &State, capability: &str) -> Vec<u64> {
    state
        .capabilities
        .get(capability)
        .map(|c| {
            c.generations
                .iter()
                .filter(|(_, g)| g.phase != GenerationPhase::Unregistered)
                .map(|(g, _)| *g)
                .collect()
        })
        .unwrap_or_default()
}

/// The ID the core uses to forward a capability's call: stable for retries
/// of the same request, distinct from IDs the core generates.
fn forwarded_id(caller: &str, request_id: &str) -> String {
    let digest = Sha256::digest(format!("{caller}\0{request_id}").as_bytes());
    let hex: String = digest[..16].iter().map(|b| format!("{b:02x}")).collect();
    format!("f-{hex}")
}

enum Plan {
    Core(Option<Delegated>),
    Forward(Arc<Conn>, Option<Delegated>),
    Publish,
}

async fn pump_request_body(
    conn: Arc<Conn>,
    stream: String,
    mut body: mpsc::Receiver<Result<Bytes, ()>>,
    limit: Option<u64>,
    ack_timeout_ms: u64,
) {
    let out = StreamOut::new(&stream, conn.window, ack_timeout_ms);
    let mut sent: u64 = 0;
    loop {
        match body.recv().await {
            Some(Ok(bytes)) => {
                for chunk in bytes.chunks(INLINE_BODY_BYTES) {
                    sent += chunk.len() as u64;
                    if out.send(&*conn, Chunk::Data(Bytes::copy_from_slice(chunk))).await.is_err() {
                        return;
                    }
                    if limit.is_some_and(|l| sent > l) {
                        // Forward no more body past max_body_bytes.
                        let _ = out.finish(&*conn, Some(CLOSE_TOO_BIG)).await;
                        return;
                    }
                }
            }
            Some(Err(())) => {
                let _ = out.finish(&*conn, Some(CLOSE_ABORTED)).await;
                return;
            }
            None => {
                let _ = out.finish(&*conn, None).await;
                return;
            }
        }
    }
}

async fn pump_websocket(conn: Arc<Conn>, stream: String, rx: mpsc::Receiver<WsMessage>, ack_timeout_ms: u64) {
    pump_websocket_inner(&conn, &stream, rx, ack_timeout_ms).await;
    conn.websocket_closed(&stream);
}

async fn pump_websocket_inner(conn: &Arc<Conn>, stream: &str, mut rx: mpsc::Receiver<WsMessage>, ack_timeout_ms: u64) {
    let conn = conn.clone();
    let out = StreamOut::new(stream, conn.window, ack_timeout_ms);
    while let Some(message) = rx.recv().await {
        let chunk = match message {
            WsMessage::Text(t) if t.len() <= INLINE_BODY_BYTES => Chunk::Text(t),
            WsMessage::Binary(b) if b.len() <= INLINE_BODY_BYTES => Chunk::Binary(b),
            WsMessage::Close(code) => {
                let _ = out.finish(&*conn, Some(code.unwrap_or(1000))).await;
                return;
            }
            _ => {
                let _ = out.finish(&*conn, Some(CLOSE_TOO_BIG)).await;
                return;
            }
        };
        if out.send(&*conn, chunk).await.is_err() {
            return;
        }
    }
    let _ = out.finish(&*conn, Some(1000)).await;
}

impl HostInner {
    fn bus_publish(&self, publisher: Publisher, topic: &str, major: u32, data: Map<String, Value>) {
        let t = TopicRef {
            topic: topic.into(),
            major,
        };
        let topics = &*self.config.rules.topics;
        let event = BusEvent {
            publisher: publisher.clone(),
            topic: topic.into(),
            major,
            data: data.clone(),
        };
        // Fan out: every subscribing capability gets its own copy.
        let targets: Vec<String> = lock(&self.state)
            .capabilities
            .iter()
            .filter_map(|(id, c)| {
                let (_, _, m) = c.active_conn()?;
                m.events.subscribe.iter().any(|s| topics.matches(s, &t)).then(|| id.clone())
            })
            .collect();
        let subscribers = lock(&self.bus.subscribers);
        for id in targets {
            if let Some(sub) = subscribers.get(&id) {
                let mut q = lock(&sub.queue);
                if q.events.len() >= self.config.event_queue.max(1) {
                    q.events.pop_front();
                    q.dropped += 1;
                }
                q.events.push_back(event.clone());
                drop(q);
                sub.notify.notify_one();
            }
        }
        drop(subscribers);
        let mut local = lock(&self.bus.local);
        local.retain(|l| !l.tx.is_closed());
        for l in local.iter_mut() {
            if topics.matches(&l.subscription, &t) {
                let context = EventContext {
                    publisher: publisher.clone(),
                    seq: l.seq,
                    dropped: None,
                };
                l.seq += 1;
                if l.tx
                    .try_send(LocalEvent {
                        topic: topic.into(),
                        major,
                        data: data.clone(),
                        context,
                    })
                    .is_err()
                {
                    warn!(topic, "local event subscriber full; event dropped");
                }
            }
        }
    }

    fn ensure_subscriber(&self, capability: &str, host: Host) {
        let mut subs = lock(&self.bus.subscribers);
        if subs.contains_key(capability) {
            return;
        }
        let sub = Arc::new(Subscriber {
            queue: Mutex::new(SubscriberQueue::default()),
            notify: Notify::new(),
        });
        subs.insert(capability.to_string(), sub.clone());
        let capability = capability.to_string();
        crate::spawn_named(&format!("ozma-capability-events-{capability}"), async move {
            deliver_events(host, capability, sub).await;
        });
    }
}

/// One delivery task per subscribing capability: ordered, acknowledged,
/// with `seq` and `dropped` per subscriber.
async fn deliver_events(host: Host, capability: String, sub: Arc<Subscriber>) {
    loop {
        let next = {
            let mut q = lock(&sub.queue);
            q.events.pop_front().map(|e| {
                let seq = q.seq;
                q.seq += 1;
                let dropped = std::mem::take(&mut q.dropped);
                (e, seq, dropped)
            })
        };
        let Some((event, seq, dropped)) = next else {
            if !lock(&host.inner.bus.subscribers).contains_key(&capability) {
                return;
            }
            sub.notify.notified().await;
            continue;
        };
        let conn = lock(&host.inner.state)
            .capabilities
            .get(&capability)
            .and_then(CapabilityEntry::active_conn);
        let Some((_, conn, _)) = conn else {
            debug!(%capability, topic = %event.topic, "subscriber not serving; event dropped");
            continue;
        };
        let env = RequestEnvelope::new(
            host.inner.ids.next(),
            Request::Event(EventPayload {
                topic: event.topic.clone(),
                major: event.major,
                data: event.data,
                context: Some(EventContext {
                    publisher: event.publisher,
                    seq,
                    dropped: (dropped > 0).then_some(dropped),
                }),
                timeout_ms: Some(EVENT_TIMEOUT_MS),
            }),
        );
        if let Err(f) = conn.call(env, Sent::Event, EVENT_TIMEOUT_MS).await {
            debug!(%capability, topic = %event.topic, ?f, "event delivery failed");
        }
    }
}

/// A serving generation in the route snapshot: capability, generation,
/// manifest and its live connection, if any.
type ServingEntry = (String, u64, Arc<Manifest>, Option<Arc<Conn>>);

enum Resolved {
    NotFound,
    MethodNotAllowed,
    Core {
        route: Option<String>,
        params: crate::routes::Params,
    },
    Capability {
        capability: String,
        generation: u64,
        manifest: Arc<Manifest>,
        index: usize,
        conn: Option<Arc<Conn>>,
    },
}

/// The owner of a route ([`Host::route_owner`]).
#[derive(Debug, Clone)]
pub struct RouteOwner {
    pub capability: String,
    pub generation: u64,
    pub route: crate::manifest::Route,
    /// Whether the generation's connection is open (otherwise its routes
    /// answer `unavailable`).
    pub connected: bool,
}

/// [`Host::route_owner`]'s answer.
#[derive(Debug, Clone)]
pub enum RouteLookup {
    Core { route: Option<String> },
    Capability(RouteOwner),
    MethodNotAllowed,
    NotFound,
}

/// An open WebSocket: its session and the sender toward the capability.
type OpenWebSocket = (Option<SessionId>, mpsc::Sender<WsMessage>);

/// The core end of one generation's connection.
pub struct Conn {
    /// Set once when the connection closes (lost, fenced or unregistered).
    closed_tx: watch::Sender<bool>,
    binding: Binding,
    manifest: Arc<Manifest>,
    writer: Writer,
    proto: Mutex<CoreConnection>,
    waiters: Outstanding,
    feeds: Mutex<HashMap<String, mpsc::Sender<(Chunk, Ack)>>>,
    /// Requests the core has in flight to this generation, for on_behalf_of.
    authority: Mutex<HashMap<String, InflightAuthority>>,
    /// Open WebSockets: session and the sender toward the capability.
    websockets: Mutex<HashMap<String, OpenWebSocket>>,
    closed: AtomicBool,
    window: usize,
}

impl StreamPort for Conn {
    fn next_id(&self) -> String {
        // Stream frames use the host's generator through the binding prefix.
        format!("s{}-{}", self.binding.generation, crate::session::random_token(8))
    }

    fn writer(&self) -> &Writer {
        &self.writer
    }

    fn register(&self, request_id: &str, waiter: Waiter) {
        lock(&self.proto).outstanding.insert(request_id.to_string(), Sent::Stream);
        self.waiters.insert(request_id, Sent::Stream, waiter);
    }

    fn unregister(&self, request_id: &str) {
        self.forget(request_id);
    }
}

impl Conn {
    fn forget(&self, request_id: &str) {
        lock(&self.proto).outstanding.remove(request_id);
        self.waiters.forget(request_id);
    }

    async fn call(&self, env: RequestEnvelope, sent: Sent, timeout_ms: u64) -> WireResult {
        let (tx, rx) = oneshot::channel();
        lock(&self.proto).outstanding.insert(env.request_id.clone(), sent.clone());
        self.waiters.insert(&env.request_id, sent, Waiter::Result(tx));
        if self.writer.request(&env).await.is_err() {
            self.forget(&env.request_id);
            return Err(Fault::Unavailable);
        }
        match tokio::time::timeout(Duration::from_millis(timeout_ms), rx).await {
            Ok(Ok(r)) => r,
            Ok(Err(_)) => Err(Fault::Uncertain),
            Err(_) => {
                self.forget(&env.request_id);
                Err(Fault::Uncertain)
            }
        }
    }

    fn open_feed(&self, stream: &str) -> ChunkStream {
        let (tx, rx) = ChunkStream::channel(self.window);
        lock(&self.proto).streams.open(stream);
        lock(&self.feeds).insert(stream.to_string(), tx);
        rx
    }

    fn close_feed(&self, stream: &str) {
        lock(&self.proto).streams.close(stream);
        lock(&self.feeds).remove(stream);
    }

    fn feed(self: &Arc<Self>, request_id: &str, p: &crate::wire::StreamPayload) {
        let chunk = match Chunk::from_payload(p) {
            Ok(c) => c,
            Err(f) => {
                self.writer.respond_soon(request_id, Err(f.fault));
                return;
            }
        };
        let me = self.clone();
        let stream = p.stream.clone();
        let rid = request_id.to_string();
        let ack = Ack::new(move || {
            lock(&me.proto).streams.consumed(&stream);
            me.writer.respond_soon(&rid, ack_value());
        });
        let closing = matches!(chunk, Chunk::Close(_));
        let mut feeds = lock(&self.feeds);
        if let Some(tx) = feeds.get(&p.stream) {
            if tx.try_send((chunk, ack)).is_err() {
                warn!(stream = %p.stream, "response stream overflow");
            }
        }
        if closing {
            feeds.remove(&p.stream);
            drop(feeds);
            self.websocket_closed(&p.stream);
        }
    }

    /// From the first close in either direction, a WebSocket upgrade can no
    /// longer be named by `on_behalf_of`.
    fn websocket_closed(&self, stream: &str) {
        if lock(&self.websockets).remove(stream).is_some() {
            lock(&self.authority).remove(stream);
        }
    }

    /// Close every WebSocket opened under `session` with 1008, both ways.
    fn revoke_session(&self, session: &SessionId) -> usize {
        let streams: Vec<(String, mpsc::Sender<WsMessage>)> = lock(&self.websockets)
            .iter()
            .filter(|(_, (s, _))| s.as_ref() == Some(session))
            .map(|(k, (_, tx))| (k.clone(), tx.clone()))
            .collect();
        for (stream, to_capability) in &streams {
            if let Some(tx) = lock(&self.feeds).remove(stream) {
                let _ = tx.try_send((Chunk::Close(Some(CLOSE_POLICY)), Ack::new(|| {})));
            }
            let _ = to_capability.try_send(WsMessage::Close(Some(CLOSE_POLICY)));
            self.websocket_closed(stream);
        }
        streams.len()
    }

    /// Resolve everything outstanding on this generation as `uncertain`;
    /// later replies are discarded. Returns the request IDs fenced.
    fn fence(&self) -> Vec<String> {
        lock(&self.proto).outstanding.clear();
        lock(&self.feeds).clear();
        self.waiters.fail_all(Fault::Uncertain)
    }

    /// Revoke: close the connection; any later frame closes it.
    fn close(&self) {
        self.closed.store(true, Ordering::SeqCst);
        lock(&self.proto).closed = true;
        self.writer.close();
        self.closed_tx.send_replace(true);
    }

    fn lost(&self) -> Vec<String> {
        let fenced = self.fence();
        self.close();
        fenced
    }
}

