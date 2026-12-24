// SPDX-License-Identifier: AGPL-3.0-only
//! The capability end: runs a [`Capability`] over a connection to the core.
//!
//! [`CapabilityRuntime`] holds what outlives one connection (the manifest,
//! the handler, the instance receipts shared by all its connections).
//! [`CapabilityRuntime::connect_unix`] serves a Rust process capability over
//! the core's Unix socket; the host uses the same runtime over an in-memory
//! endpoint for in-process capabilities. [`CoreClient`] makes calls to
//! contracts and publishes events through the core.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use bytes::Bytes;
use serde_json::{json, Map, Value};
use tokio::sync::{mpsc, oneshot, watch, Notify};
use tokio::time::Instant;
use tracing::{debug, warn};

use crate::capability::{
    Body, BodyStream, Capability, Cx, EventDelivery, HandlerError, HttpRequest, HttpResponse,
    ResponseBody, RpcRequest, WebSocket, WsMessage,
};
use crate::fault::{Fault, FaultError};
use crate::lifecycle::{Lifecycle, LifecycleState};
use crate::manifest::{Manifest, RouteKind};
use crate::protocol::{check_call, check_core_request, CapabilityFrameError};
use crate::receipts::{needs_receipt, receipt_scope, Begin, ReceiptScope, Receipts};
use crate::session::{
    ack_value, lock, now_ms, Ack, Chunk, ChunkStream, IdGen, Outstanding, StreamOut, StreamPort,
    Waiter, Writer,
};
use crate::streams::{Disposition, StreamReceiver, CLOSE_ABORTED, CLOSE_TOO_BIG};
use crate::transport::{Endpoint, TransportGuard};
use crate::wire::{
    body_limit_result, check_response, drain_budget_ms, parse_envelope, Envelope, EventPayload,
    HelloPayload, HelloResult, HttpPayload, LifecyclePayload, Operation, Phase, Request,
    RequestEnvelope, RpcPayload, Sent, WireResult, INLINE_BODY_BYTES, REPLY_MARGIN_MS, BodyEnd,
};
use crate::Rules;

const HELLO_TIMEOUT: Duration = Duration::from_secs(10);
const GRACEFUL_SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(2);
const DEFAULT_CALL_TIMEOUT_MS: u64 = 30_000;
static CONNECTIONS: AtomicU64 = AtomicU64::new(1);

/// Everything about one capability instance that outlives a connection.
pub struct CapabilityRuntime {
    manifest: Arc<Manifest>,
    capability: Arc<dyn Capability>,
    rules: Rules,
    receipts: Arc<Mutex<Receipts>>,
    ids: Arc<IdGen>,
    /// The highest contract minor this runtime offers in `hello` (6: ABI
    /// 1.6, revision 9). Never below the manifest's minor.
    offer_minor: AtomicU32,
    /// Leases granted in the last `register` (ABI 1.1).
    leases: Mutex<Vec<crate::wire::LeaseGrant>>,
}

/// Detail of the `unsupported` a hello attempt ends with when the core
/// closed the connection instead of answering (a revision 4 core after a
/// refusal), followed by the minor that was refused.
const CLOSED_AT_MINOR: &str = "connection closed after refusing minor ";

/// The contract minor the Rust capability end implements.
pub const CLIENT_MINOR: u32 = 6;

enum HelloWait {
    Closed,
    Dropped,
    Timeout,
    Result(WireResult),
}

/// A hello connection that ended before it bound. With a prior refusal this
/// is the `unsupported` a reconnect caller uses to continue lower; on the
/// first attempt the peer closed before answering.
fn hello_closed(last_refused: Option<u32>) -> FaultError {
    match last_refused {
        Some(at) => FaultError::new(Fault::Unsupported, format!("{CLOSED_AT_MINOR}{at}")),
        None => FaultError::new(Fault::Unavailable, "connection closed before hello was answered"),
    }
}

/// Pick the next lower `hello` minor for a single pre-connected endpoint
/// after an `unsupported` refusal.
///
/// The protocol keeps a refused hello's connection open and unbound for at
/// most [`crate::protocol::MAX_HELLO_ATTEMPTS`] refused hellos (revision 5:
/// four, then the core closes it). `connect_unix` reconnects after each
/// refusal; an endpoint cannot reconnect, so its offers keep only as many of
/// the low minors as the remaining attempts can cover: one per attempt
/// reaches the floor exactly, and includes minor 1 before minor 0 when the
/// floor is 0 so an ABI 1.1 connection (and its readmission) is not skipped.
fn next_hello_offer(offered: u32, floor: u32, attempts: u32) -> Option<u32> {
    if offered <= floor || attempts >= crate::protocol::MAX_HELLO_ATTEMPTS {
        return None;
    }
    let highest = offered - 1;
    let remaining = crate::protocol::MAX_HELLO_ATTEMPTS - attempts;
    let next = highest.min(floor.saturating_add(remaining - 1));
    (next >= floor).then_some(next)
}

impl CapabilityRuntime {
    pub fn new(manifest: Arc<Manifest>, capability: Arc<dyn Capability>) -> Arc<Self> {
        Self::with_rules(manifest, capability, Rules::default())
    }

    pub fn with_rules(manifest: Arc<Manifest>, capability: Arc<dyn Capability>, rules: Rules) -> Arc<Self> {
        Arc::new(Self {
            manifest,
            capability,
            rules,
            receipts: Arc::new(Mutex::new(Receipts::new(600_000))),
            ids: Arc::new(IdGen::random("k")),
            offer_minor: AtomicU32::new(CLIENT_MINOR),
            leases: Mutex::new(Vec::new()),
        })
    }

    /// Offer at most `minor` in `hello` (for example 0 to speak ABI 1.0
    /// to a 1.1 core). The manifest's own minor is always offered at least.
    pub fn set_offer_minor(&self, minor: u32) {
        self.offer_minor.store(minor, Ordering::Relaxed);
    }

    fn offered(&self) -> crate::manifest::Abi {
        let m = self.manifest.contract;
        let minor = self.offer_minor.load(Ordering::Relaxed).min(CLIENT_MINOR).max(m.minor);
        crate::manifest::Abi { major: m.major, minor }
    }

    /// The leases the core granted in `register` (ABI 1.1; empty on 1.0,
    /// where delivery is core-local).
    pub fn leases(&self) -> Vec<crate::wire::LeaseGrant> {
        lock(&self.leases).clone()
    }

    pub fn manifest(&self) -> &Arc<Manifest> {
        &self.manifest
    }

    /// Connect to the core's Unix socket and serve until the connection ends.
    #[cfg(unix)]
    pub async fn connect_unix(
        self: &Arc<Self>,
        socket: impl AsRef<std::path::Path>,
        launch_handle: &str,
    ) -> Result<Connection, FaultError> {
        // Offer the highest minor first. A revision 5 core keeps the
        // connection open after `unsupported` and this end offers each
        // lower minor on it; a revision 4 core closes it, and then this end
        // connects again offering the next lower minor.
        let top = self.offered();
        let mut minor = top.minor;
        loop {
            let stream = tokio::net::UnixStream::connect(socket.as_ref())
                .await
                .map_err(|e| FaultError::new(Fault::Unavailable, format!("connect: {e}")))?;
            let (endpoint, transport) = crate::transport::unix::framed_owned(stream, &self.manifest.id);
            match self.connect_offering(endpoint, launch_handle, minor, None, true, Some(transport)).await {
                Err(e) if e.fault == Fault::Unsupported && e.detail.starts_with(CLOSED_AT_MINOR) => {
                    let at: u32 = e.detail[CLOSED_AT_MINOR.len()..].parse().unwrap_or(minor);
                    if at <= self.manifest.contract.minor {
                        return Err(e);
                    }
                    debug!(capability = %self.manifest.id, minor = at, "core closed after refusing the contract minor; reconnecting with a lower one");
                    minor = at - 1;
                }
                other => return other,
            }
        }
    }

    /// Read `OZMA_CAPABILITY_SOCKET` and `OZMA_CAPABILITY_LAUNCH_HANDLE`,
    /// remove both from the environment, and connect. Call it at start-up,
    /// before spawning children or threads that read the environment.
    #[cfg(unix)]
    pub async fn connect_from_environment(self: &Arc<Self>) -> Result<Connection, FaultError> {
        let (socket, handle) = crate::wire::take_launch_environment()?;
        self.connect_unix(socket, &handle).await
    }

    /// Run the session over an endpoint: send `hello`, then serve.
    pub async fn connect_endpoint(
        self: &Arc<Self>,
        endpoint: Endpoint,
        launch_handle: &str,
    ) -> Result<Connection, FaultError> {
        let minor = self.offered().minor;
        self.connect_offering(endpoint, launch_handle, minor, None, false, None).await
    }

    /// Reconnect a generation whose connection was lost (a controller
    /// restart) with `hello.readmit` (ABI 1.1): `generation` is the one the
    /// handle is bound to and `phase` the state the worker was in. The
    /// readmitted connection starts in `registered`; instance receipts are
    /// kept. Readmit needs ABI 1.1, so this offers minor 1.
    pub async fn reconnect_endpoint(
        self: &Arc<Self>,
        endpoint: Endpoint,
        launch_handle: &str,
        readmit: crate::wire::Readmit,
    ) -> Result<Connection, FaultError> {
        let minor = self.offered().minor.max(1);
        self.connect_offering(endpoint, launch_handle, minor, Some(readmit), false, None).await
    }

    async fn connect_offering(
        self: &Arc<Self>,
        endpoint: Endpoint,
        launch_handle: &str,
        minor: u32,
        readmit: Option<crate::wire::Readmit>,
        reconnect: bool,
        transport: Option<TransportGuard>,
    ) -> Result<Connection, FaultError> {
        let Endpoint { tx, rx } = endpoint;
        let floor = if readmit.is_some() {
            self.manifest.contract.minor.max(1)
        } else {
            self.manifest.contract.minor
        };
        let mut minor = minor.max(floor);
        let offered = crate::manifest::Abi {
            major: self.manifest.contract.major,
            minor,
        };
        let (closed_tx, closed_rx) = watch::channel(false);
        let inner = Arc::new(Inner {
            runtime: self.clone(),
            writer: Writer::new(tx),
            outstanding: Outstanding::default(),
            lifecycle: Mutex::new(None),
            streams: Mutex::new(StreamReceiver::new(8)),
            feeds: Mutex::new(HashMap::new()),
            inflight: Mutex::new(HashMap::new()),
            open_websockets: Mutex::new(Default::default()),
            idle: Notify::new(),
            connection: CONNECTIONS.fetch_add(1, Ordering::Relaxed),
            window: AtomicU64::new(8),
            closed: closed_tx,
            offered: Mutex::new(offered),
            readmit,
            core_receipts: Mutex::new(None),
            minor: AtomicU32::new(0),
            assemblers: Mutex::new(HashMap::new()),
            transport: Mutex::new(transport),
        });
        let reader = inner.clone();
        crate::spawn_named(&format!("ozma-capability-session-{}", self.manifest.id), async move {
            reader.read_loop(rx).await;
        });
        let mut link_closed = inner.closed.subscribe();
        // Revision 5: a refused hello leaves the connection open and
        // unbound, so an `unsupported` minor is followed by another hello on
        // the same connection, up to the core's MAX_HELLO_ATTEMPTS refusals.
        // A single endpoint cannot reconnect, so its offers are chosen to
        // reach the floor (manifest minimum, or 1 for readmit) within that
        // budget; connect_unix steps down one minor per attempt and resumes
        // on a new connection with the rest of the budget.
        let deadline = tokio::time::Instant::now() + HELLO_TIMEOUT;
        let mut attempts = 0u32;
        let mut last_refused = None;
        let (hello, offered) = loop {
            if *link_closed.borrow() {
                return Err(hello_closed(last_refused));
            }
            attempts += 1;
            let offered = crate::manifest::Abi { major: self.manifest.contract.major, minor };
            *lock(&inner.offered) = offered;
            let request_id = self.ids.next();
            let env = RequestEnvelope::new(
                request_id.clone(),
                Request::Hello(HelloPayload {
                    contract: offered,
                    launch_handle: launch_handle.to_string(),
                    readmit,
                }),
            );
            let (tx, rx) = oneshot::channel();
            inner.outstanding.insert(&request_id, Sent::Hello, Waiter::Result(tx));
            if let Err(e) = inner.writer.request(&env).await {
                inner.shutdown("hello send failed");
                if last_refused.is_some() {
                    return Err(hello_closed(last_refused));
                }
                return Err(e);
            }
            let outcome = tokio::select! {
                biased;
                result = tokio::time::timeout_at(deadline, rx) => match result {
                    Ok(Ok(r)) => HelloWait::Result(r),
                    Ok(Err(_)) => HelloWait::Dropped,
                    Err(_) => HelloWait::Timeout,
                },
                _ = link_closed.wait_for(|closed| *closed) => HelloWait::Closed,
            };
            let result = match outcome {
                HelloWait::Closed | HelloWait::Dropped => {
                    // The core closed the connection (a revision 4 core
                    // after a refusal): the caller reconnects lower.
                    inner.outstanding.forget(&request_id);
                    inner.shutdown("hello connection closed");
                    return Err(hello_closed(last_refused));
                }
                HelloWait::Timeout => {
                    inner.outstanding.forget(&request_id);
                    inner.shutdown("hello timed out");
                    return Err(FaultError::new(Fault::Uncertain, "hello timed out"));
                }
                HelloWait::Result(r) => r,
            };
            match result {
                Ok(v) => match serde_json::from_value::<HelloResult>(v) {
                    Ok(h) if h.check_at(h.contract.minor) => break (h, offered),
                    _ => {
                        inner.shutdown("invalid hello result");
                        return Err(FaultError::new(Fault::BackendUnavailable, "invalid hello result"));
                    }
                },
                Err(f) if f.fault == Fault::Unsupported && minor > floor => {
                    last_refused = Some(minor);
                    if reconnect {
                        // With an address, open a fresh connection for the
                        // next lower minor. This is safe whether the core keeps
                        // the refused socket open and unbound (revision 5) or
                        // closes it after the refusal (revision 4), and never
                        // sends another hello into a socket that may be closing.
                        inner.shutdown("hello refused");
                        return Err(FaultError::new(
                            Fault::Unsupported,
                            format!("{CLOSED_AT_MINOR}{minor}"),
                        ));
                    }
                    match next_hello_offer(minor, floor, attempts) {
                        Some(next) if !inner.writer.is_closed() => {
                            debug!(capability = %self.manifest.id, minor, next, "core refused contract minor; offering a lower one");
                            minor = next;
                        }
                        _ => {
                            inner.shutdown("hello refused");
                            return Err(FaultError::new(Fault::Unsupported, "hello refused"));
                        }
                    }
                }
                Err(f) => {
                    inner.shutdown("hello refused");
                    return Err(FaultError::new(f.fault, "hello refused"));
                }
            }
        };
        if hello.capability != self.manifest.id || hello.contract != offered || lock(&inner.lifecycle).is_none() {
            inner.shutdown("hello bound another capability or ABI");
            return Err(FaultError::new(
                Fault::Denied,
                "core bound the handle to another capability or ABI",
            ));
        }
        debug!(capability = %hello.capability, generation = hello.generation, "capability bound");
        Ok(Connection {
            core: CoreClient { inner },
            capability: hello.capability,
            generation: hello.generation,
            closed: closed_rx,
        })
    }
}

/// A bound connection to the core.
pub struct Connection {
    pub core: CoreClient,
    pub capability: String,
    pub generation: u64,
    closed: watch::Receiver<bool>,
}

impl Connection {
    /// Wait until the connection ends (after `unregister`, or when lost).
    pub async fn closed(&mut self) {
        let _ = self.closed.wait_for(|c| *c).await;
    }

    /// Current lifecycle state.
    pub fn state(&self) -> Option<LifecycleState> {
        lock(&self.core.inner.lifecycle).as_ref().map(Lifecycle::state)
    }
}

/// Calls into the core: `rpc` to required contracts, `event` publishes.
#[derive(Clone)]
pub struct CoreClient {
    inner: Arc<Inner>,
}

impl std::fmt::Debug for CoreClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CoreClient")
            .field("capability", &self.inner.runtime.manifest.id)
            .finish()
    }
}

/// Options of one outbound call.
#[derive(Debug, Clone, Default)]
pub struct CallOptions {
    pub timeout_ms: Option<u64>,
    /// Reuse a request ID to retry the same request (receipt replay).
    pub request_id: Option<String>,
    /// Act for the principal of a request in flight on this generation.
    pub on_behalf_of: Option<String>,
}

/// The streamed parts of a [`CoreClient::call_stream`].
#[derive(Debug, Default)]
pub struct StreamCall {
    /// The request body, sent as `stream` data frames.
    pub body: Option<mpsc::Receiver<Bytes>>,
    /// Accept a streamed result.
    pub response_stream: bool,
    pub options: CallOptions,
}

/// The answer to a [`CoreClient::call_stream`].
#[derive(Debug)]
pub enum RpcReply {
    Value(Value),
    /// `{streamed: true, ...}` and the body's chunks until `close`.
    Streamed { head: Value, body: ChunkStream },
}

impl CoreClient {
    /// Call a method of a required contract. A missing reply by the
    /// deadline is `uncertain`; retry with the same `request_id` to learn
    /// the outcome from the receipt.
    pub async fn call(&self, contract: &str, major: u32, method: &str, args: Value) -> Result<Value, FaultError> {
        self.call_with(contract, major, method, args, CallOptions::default())
            .await
            .map(|(v, _)| v)
    }

    /// [`call`](Self::call) with options; returns the value and the request ID used.
    pub async fn call_with(
        &self,
        contract: &str,
        major: u32,
        method: &str,
        args: Value,
        options: CallOptions,
    ) -> Result<(Value, String), FaultError> {
        let manifest = &self.inner.runtime.manifest;
        check_call(manifest, contract, major, method)?;
        if let Some(obo) = &options.on_behalf_of {
            if !lock(&self.inner.inflight).contains_key(obo) && !lock(&self.inner.open_websockets).contains(obo) {
                return Err(FaultError::new(Fault::Denied, format!("{obo} is not in flight")));
            }
        }
        let Value::Object(args) = args else {
            return Err(FaultError::new(Fault::InvalidRequest, "args must be an object"));
        };
        let timeout_ms = options.timeout_ms.unwrap_or(DEFAULT_CALL_TIMEOUT_MS);
        let request_id = options
            .request_id
            .unwrap_or_else(|| self.inner.runtime.ids.next());
        let env = RequestEnvelope::new(
            request_id.clone(),
            Request::Rpc(RpcPayload {
                contract: contract.into(),
                major,
                method: method.into(),
                args,
                timeout_ms,
                on_behalf_of: options.on_behalf_of,
                context: None,
                streamed: None,
                response_stream: None,
            }),
        );
        let value = self.inner.request(env, Sent::Rpc, timeout_ms).await?;
        Ok((value, request_id))
    }

    /// A streamed call (ABI 1.1 `streamed` / `response_stream`, revision
    /// 5): the request body goes as `stream` data frames on the call's
    /// request ID, and with `response_stream` the provider may answer
    /// `{streamed: true, ...}` followed by its body as data frames, which
    /// [`RpcReply::Streamed`] hands over. When the call is answered before
    /// its body is sent, the rest of the body is not sent and the stream
    /// ends with `close` 1000 (1009 after a 413).
    pub async fn call_stream(
        &self,
        contract: &str,
        major: u32,
        method: &str,
        args: Value,
        call: StreamCall,
    ) -> Result<RpcReply, FaultError> {
        let inner = &self.inner;
        if inner.minor.load(Ordering::Relaxed) < 1 {
            return Err(FaultError::new(Fault::Unsupported, "streamed rpc needs contract ABI 1.1"));
        }
        let manifest = &inner.runtime.manifest;
        check_call(manifest, contract, major, method)?;
        if let Some(obo) = &call.options.on_behalf_of {
            if !lock(&inner.inflight).contains_key(obo) && !lock(&inner.open_websockets).contains(obo) {
                return Err(FaultError::new(Fault::Denied, format!("{obo} is not in flight")));
            }
        }
        let Value::Object(args) = args else {
            return Err(FaultError::new(Fault::InvalidRequest, "args must be an object"));
        };
        let timeout_ms = call.options.timeout_ms.unwrap_or(DEFAULT_CALL_TIMEOUT_MS);
        let request_id = call.options.request_id.clone().unwrap_or_else(|| inner.runtime.ids.next());
        // The response stream must be open before the answer can arrive.
        let response = call.response_stream.then(|| {
            let (tx, stream) = ChunkStream::channel(inner.window());
            let mut streams = lock(&inner.streams);
            streams.open(&request_id);
            streams.set_kind(&request_id, crate::streams::StreamKind::Rpc);
            drop(streams);
            lock(&inner.feeds).insert(request_id.clone(), Feed { tx, limit: None, declared: None, received: 0, end: None });
            stream
        });
        let env = RequestEnvelope::new(
            request_id.clone(),
            Request::Rpc(RpcPayload {
                contract: contract.into(),
                major,
                method: method.into(),
                args,
                timeout_ms,
                on_behalf_of: call.options.on_behalf_of.clone(),
                context: None,
                streamed: call.body.as_ref().map(|_| true),
                response_stream: call.response_stream.then_some(true),
            }),
        );
        let sent = if call.response_stream { Sent::RpcStream } else { Sent::Rpc };
        let (answered_tx, answered_rx) = watch::channel(None::<u16>);
        // Body frames go out only after the call itself was written: the
        // core attaches the body's feed when it reads the call, and drops
        // frames of a stream it does not know yet.
        let (written_tx, written_rx) = oneshot::channel::<()>();
        let pump = call.body.map(|mut body| {
            let out = StreamOut::new(&request_id, inner.window(), timeout_ms);
            let port = inner.clone();
            let mut answered = answered_rx.clone();
            crate::spawn_named("ozma-capability-call-body", async move {
                if written_rx.await.is_err() {
                    return;
                }
                loop {
                    tokio::select! {
                        next = body.recv() => match next {
                            Some(b) => {
                                if out.send(&*port, Chunk::Data(b)).await.is_err() {
                                    return;
                                }
                            }
                            None => {
                                let _ = out.finish(&*port, None).await;
                                return;
                            }
                        },
                        changed = answered.changed() => {
                            // Answered before the body ended (revision 5).
                            let code = if changed.is_ok() { *answered.borrow() } else { None };
                            let _ = out.finish(&*port, Some(code.unwrap_or(crate::streams::CLOSE_NORMAL))).await;
                            return;
                        }
                    }
                }
            })
        });
        let result = inner.request_then(env, sent, timeout_ms, Some(written_tx)).await;
        if let Some(pump) = &pump {
            if !pump.is_finished() {
                let code = match &result {
                    Ok(v) => crate::wire::answered_body_close(&Ok(v.clone())),
                    Err(_) => crate::streams::CLOSE_NORMAL,
                };
                let _ = answered_tx.send(Some(code));
            }
        }
        match (result, response) {
            (Ok(v), Some(stream)) if v.get("streamed") == Some(&Value::Bool(true)) => {
                Ok(RpcReply::Streamed { head: v, body: stream })
            }
            (other, response) => {
                if response.is_some() {
                    lock(&inner.feeds).remove(&request_id);
                    let mut streams = lock(&inner.streams);
                    streams.drop_stream(&request_id);
                }
                other.map(RpcReply::Value)
            }
        }
    }

    /// Publish on a topic declared in `events.publish`.
    pub async fn publish(&self, topic: &str, major: u32, data: Value) -> Result<(), FaultError> {
        if !self.inner.runtime.manifest.publishes(topic, major) {
            return Err(FaultError::new(Fault::Denied, format!("{topic}/{major} is not in events.publish")));
        }
        let Value::Object(data) = data else {
            return Err(FaultError::new(Fault::InvalidRequest, "event data must be an object"));
        };
        let env = RequestEnvelope::new(
            self.inner.runtime.ids.next(),
            Request::Event(EventPayload {
                topic: topic.into(),
                major,
                data,
                context: None,
                timeout_ms: None,
            }),
        );
        self.inner
            .request(env, Sent::Event, crate::wire::EVENT_TIMEOUT_MS)
            .await
            .map(|_| ())
    }

    pub fn capability(&self) -> &str {
        &self.inner.runtime.manifest.id
    }

    /// The leases the core granted in `register` (ABI 1.1; empty on 1.0).
    pub fn leases(&self) -> Vec<crate::wire::LeaseGrant> {
        self.inner.runtime.leases()
    }

    /// The contract minor this connection negotiated.
    pub fn minor(&self) -> u32 {
        self.inner.minor.load(Ordering::Relaxed)
    }
}

struct InflightTask {
    abort: tokio::task::AbortHandle,
    effect: Arc<crate::capability::EffectSignal>,
    receipt: Option<(ReceiptScope, crate::canonical::Digest)>,
    /// Whether this request counts for drain (lifecycle frames do not).
    drains: bool,
}

struct Inner {
    runtime: Arc<CapabilityRuntime>,
    writer: Writer,
    outstanding: Outstanding,
    lifecycle: Mutex<Option<Lifecycle>>,
    streams: Mutex<StreamReceiver>,
    feeds: Mutex<HashMap<String, Feed>>,
    inflight: Mutex<HashMap<String, InflightTask>>,
    /// WebSocket upgrades whose socket is open (nameable by on_behalf_of).
    open_websockets: Mutex<std::collections::HashSet<String>>,
    idle: Notify,
    connection: u64,
    window: AtomicU64,
    closed: watch::Sender<bool>,
    /// The ABI offered in the latest `hello` and the negotiated minor.
    offered: Mutex<crate::manifest::Abi>,
    /// What the hello result said about the core's receipts of earlier
    /// requests (revision 5; `lost` when a 1.1 plain hello says nothing).
    core_receipts: Mutex<Option<crate::wire::CoreReceipts>>,
    /// The `hello.readmit` sent, if this connection is a reconnect.
    readmit: Option<crate::wire::Readmit>,
    minor: AtomicU32,
    /// WebSocket messages from the core being reassembled (ABI 1.1).
    assemblers: Mutex<HashMap<String, crate::wire::MessageAssembler>>,
    /// Transport tasks owned by `connect_unix`, aborted on shutdown.
    transport: Mutex<Option<TransportGuard>>,
}

/// Where the frames of an inbound stream go.
struct Feed {
    tx: mpsc::Sender<(Chunk, Ack)>,
    limit: Option<u64>,
    declared: Option<u64>,
    received: u64,
    end: Option<oneshot::Sender<BodyEnd>>,
}

impl StreamPort for Inner {
    fn next_id(&self) -> String {
        self.runtime.ids.next()
    }

    fn writer(&self) -> &Writer {
        &self.writer
    }

    fn register(&self, request_id: &str, waiter: Waiter) {
        self.outstanding.insert(request_id, Sent::Stream, waiter);
    }

    fn unregister(&self, request_id: &str) {
        self.outstanding.forget(request_id);
    }
}

fn deadline_after(ms: u64) -> Instant {
    Instant::now() + Duration::from_millis(ms)
}

fn handler_result(operation: Operation, error: HandlerError) -> WireResult {
    match error {
        // The fault and its code; the code goes out only on a 1.3 connection.
        HandlerError::Fault(f) => Err(f.into()),
        HandlerError::Failed(detail) => {
            warn!(operation = operation.as_str(), %detail, "capability handler failed");
            crate::wire::handler_error_result(operation)
        }
    }
}

impl Inner {
    fn window(&self) -> usize {
        self.window.load(Ordering::Relaxed) as usize
    }

    async fn request(&self, env: RequestEnvelope, sent: Sent, timeout_ms: u64) -> Result<Value, FaultError> {
        self.request_then(env, sent, timeout_ms, None).await
    }

    /// [`Self::request`], signalling `written` once the request frame is on
    /// the connection (a streamed call's body may follow from then on).
    async fn request_then(&self, env: RequestEnvelope, sent: Sent, timeout_ms: u64, written: Option<oneshot::Sender<()>>) -> Result<Value, FaultError> {
        let (tx, rx) = oneshot::channel();
        self.outstanding.insert(&env.request_id, sent, Waiter::Result(tx));
        if let Err(e) = self.writer.request(&env).await {
            self.outstanding.forget(&env.request_id);
            return Err(e);
        }
        if let Some(w) = written {
            let _ = w.send(());
        }
        match tokio::time::timeout(Duration::from_millis(timeout_ms), rx).await {
            Ok(Ok(Ok(v))) => Ok(v),
            Ok(Ok(Err(f))) => {
                let code = f.code.clone();
                let mut e = FaultError::new(f.fault, format!("{} refused", env.request_id));
                e.code = code;
                Err(e)
            }
            Ok(Err(_)) => Err(FaultError::new(Fault::Uncertain, "connection closed")),
            Err(_) => {
                self.outstanding.forget(&env.request_id);
                Err(FaultError::new(
                    Fault::Uncertain,
                    format!("no reply to {} by its deadline", env.request_id),
                ))
            }
        }
    }

    fn shutdown(&self, reason: &str) {
        debug!(capability = %self.runtime.manifest.id, reason, "capability connection ends");
        self.outstanding.fail_all(Fault::Uncertain);
        self.fence(None);
        lock(&self.feeds).clear();
        self.writer.close();
        if let Some(transport) = lock(&self.transport).take() {
            drop(transport);
        }
        self.closed.send_replace(true);
    }

    /// Close after a successful unregister: let the writer flush the final
    /// reply (bounded), then cancel the transport tasks.
    async fn shutdown_graceful(&self, reason: &str) {
        debug!(capability = %self.runtime.manifest.id, reason, "capability connection ends gracefully");
        self.outstanding.fail_all(Fault::Uncertain);
        self.fence(None);
        lock(&self.feeds).clear();
        self.writer.close();
        let transport = lock(&self.transport).take();
        if let Some(transport) = transport {
            transport.drain(GRACEFUL_SHUTDOWN_TIMEOUT).await;
        }
        self.closed.send_replace(true);
    }

    /// Fence in-flight requests (except `keep`): cancel their work, send no
    /// reply, and follow the cancellation rules for their receipts.
    fn fence(&self, keep: Option<&str>) {
        let fenced: Vec<(String, InflightTask)> = {
            let mut map = lock(&self.inflight);
            let ids: Vec<String> = map.keys().filter(|k| Some(k.as_str()) != keep).cloned().collect();
            ids.into_iter().filter_map(|k| map.remove(&k).map(|t| (k, t))).collect()
        };
        let now = now_ms();
        for (id, task) in fenced {
            task.abort.abort();
            if let Some((scope, digest)) = task.receipt {
                lock(&self.runtime.receipts).cancel(&scope, &id, digest, task.effect.started(), now);
            }
        }
        self.idle.notify_waiters();
    }

    async fn read_loop(self: Arc<Self>, mut rx: crate::transport::FrameRx) {
        let mut shutting_down = self.closed.subscribe();
        loop {
            let frame = tokio::select! {
                biased;
                _ = shutting_down.wait_for(|closed| *closed) => return,
                frame = rx.recv() => frame,
            };
            let body = match frame {
                Some(Ok(body)) => body,
                Some(Err(reason)) => {
                    self.shutdown(&reason);
                    return;
                }
                None => {
                    self.shutdown("transport closed");
                    return;
                }
            };
            if let Err(reason) = self.on_frame(&body).await {
                warn!(capability = %self.runtime.manifest.id, %reason, "closing connection");
                self.shutdown(&reason);
                return;
            }
            if *self.closed.borrow() {
                return;
            }
        }
    }

    /// Apply a successful hello result (bound state for this connection).
    /// Leaves the connection unbound if it names another capability or ABI.
    fn bind(&self, v: &Value) {
        let Ok(hello) = serde_json::from_value::<HelloResult>(v.clone()) else {
            return;
        };
        let runtime = &self.runtime;
        if hello.capability != runtime.manifest.id || hello.contract != *lock(&self.offered) || !hello.check_at(hello.contract.minor) {
            return;
        }
        // A readmit must be answered readmitted, for its own generation; a
        // plain hello never is.
        match (self.readmit, hello.readmitted) {
            (Some(r), Some(true)) if r.generation == hello.generation => {}
            (None, None) => {}
            _ => return,
        }
        self.minor.store(hello.contract.minor, Ordering::Relaxed);
        self.writer.set_minor(hello.contract.minor);
        *lock(&self.core_receipts) = Some(hello.reconnect_core_receipts());
        {
            let mut receipts = lock(&runtime.receipts);
            if receipts.ttl_ms() != hello.receipt_ttl_ms {
                *receipts = Receipts::new(hello.receipt_ttl_ms);
            }
        }
        self.window.store(u64::from(hello.stream_window), Ordering::Relaxed);
        *lock(&self.streams) = StreamReceiver::new(hello.stream_window as usize);
        *lock(&self.lifecycle) = Some(if self.readmit.is_some() {
            // Readmitted: registered, whatever phase it was in.
            Lifecycle::at(hello.generation, LifecycleState::Registered)
        } else {
            Lifecycle::new(hello.generation)
        });
    }

    async fn on_frame(self: &Arc<Self>, body: &[u8]) -> Result<(), String> {
        let runtime = &self.runtime;
        let minor = self.minor.load(Ordering::Relaxed);
        match check_core_request(body, &runtime.manifest, &runtime.rules, minor) {
            Err(CapabilityFrameError::NotARequest) => {
                let Ok(Envelope::Response(response)) = parse_envelope(body) else {
                    return Err("unparseable response".into());
                };
                // Below 1.3 a result with a fault code is not an envelope.
                response.check_minor(minor).map_err(|e| e.to_string())?;
                if let Some(sent) = self.outstanding.sent(&response.request_id) {
                    let result = check_response(&response, &sent);
                    if matches!(sent, Sent::Hello) {
                        // Bind before reading the next frame: the core sends
                        // `register` right after the hello reply, and this
                        // loop may read it before `connect_endpoint` resumes.
                        if let Ok(v) = &result {
                            self.bind(v);
                        }
                    }
                    self.outstanding.resolve(&response.request_id, result);
                }
                Ok(())
            }
            Err(CapabilityFrameError::Close(reason)) => Err(reason),
            Err(CapabilityFrameError::Refuse(rid, fault)) => {
                debug!(%rid, %fault, "refusing core request");
                self.writer.respond(&rid, &Err(fault.fault.into())).await.map_err(|e| e.to_string())
            }
            Ok(None) => Ok(()),
            Ok(Some(env)) => {
                if lock(&self.lifecycle).is_none() {
                    return Err("request before hello completed".into());
                }
                // Revision 5: one stream ID space per connection. An http or
                // rpc request naming a stream open here (one this end sends
                // or receives) is conflict, an inbound check without receipt.
                let open = |id: &str| {
                    lock(&self.streams).is_open(id)
                        || lock(&self.feeds).contains_key(id)
                        || matches!(self.outstanding.sent(id), Some(Sent::Rpc | Sent::RpcStream))
                };
                if let Err(f) = crate::protocol::check_stream_id(env.operation().as_str(), &env.request_id, &open) {
                    return self.writer.respond(&env.request_id, &Err(f.fault.into())).await.map_err(|e| e.to_string());
                }
                self.on_request(env).await;
                Ok(())
            }
        }
    }

    async fn on_request(self: &Arc<Self>, env: RequestEnvelope) {
        match &env.request {
            Request::Stream(p) => {
                let checked = lock(&self.streams).receive(p);
                match checked {
                    Err(f) => {
                        let _ = self.writer.respond(&env.request_id, &Err(f.fault.into())).await;
                    }
                    Ok(Disposition::Drop) => {
                        lock(&self.streams).consumed(&p.stream);
                        let _ = self.writer.respond(&env.request_id, &ack_value()).await;
                    }
                    Ok(Disposition::Consume) => self.feed(&env.request_id, p).await,
                }
            }
            Request::Lifecycle(p) if p.phase == Phase::Ping => {
                // Liveness probe: answered by the dispatcher, no state
                // change, no receipt, no capability code.
                let checked = lock(&self.lifecycle)
                    .as_ref()
                    .map(|l| l.check(Phase::Ping, p.generation))
                    .unwrap_or_else(|| Err(FaultError::new(Fault::Unavailable, "not bound")));
                let result = checked.map(|_| Value::Object(Map::new())).map_err(|f| f.fault.into());
                let _ = self.writer.respond(&env.request_id, &result).await;
            }
            Request::Lifecycle(p) => {
                if p.phase == Phase::Register && self.minor.load(Ordering::Relaxed) >= 1 {
                    // ABI 1.1: the grants must match the manifest before the
                    // register handler runs (an inbound check, no receipt).
                    // Revision 5: without leases for a manifest with resources
                    // the register fails; at 1.2 network grants report
                    // enforcement.
                    let minor = self.minor.load(Ordering::Relaxed);
                    let checked = crate::wire::check_lease_grants_at(&self.runtime.manifest, p.leases.as_deref(), minor);
                    let leases = p.leases.clone().unwrap_or_default();
                    if let Err(f) = checked {
                        warn!(capability = %self.runtime.manifest.id, %f, "register leases refused");
                        let _ = self.writer.respond(&env.request_id, &Err(f.fault.into())).await;
                        return;
                    }
                    *lock(&self.runtime.leases) = leases;
                }
                let p = p.clone();
                let me = self.clone();
                crate::spawn_named("ozma-capability-lifecycle", async move {
                    me.on_lifecycle(env, p).await;
                });
            }
            Request::Http(_) | Request::Rpc(_) | Request::Event(_) => self.on_call(env).await,
            Request::Hello(_) => {}
        }
    }

    async fn feed(self: &Arc<Self>, request_id: &str, p: &crate::wire::StreamPayload) {
        use crate::wire::Assembled;
        let assembled = {
            let mut asm = lock(&self.assemblers);
            asm.get_mut(&p.stream).map(|a| {
                p.data_b64
                    .as_deref()
                    .map(crate::wire::b64_decode)
                    .transpose()
                    .and_then(|d| a.feed(p.chunk, &d.unwrap_or_default(), p.continues()))
            })
        };
        let chunk = match assembled {
            None => match Chunk::from_payload(p) {
                Ok(c) => c,
                Err(f) => {
                    let _ = self.writer.respond(request_id, &Err(f.fault.into())).await;
                    return;
                }
            },
            Some(Err(f)) => {
                let _ = self.writer.respond(request_id, &Err(f.fault.into())).await;
                return;
            }
            Some(Ok(Assembled::Fragment)) => {
                lock(&self.streams).consumed(&p.stream);
                let _ = self.writer.respond(request_id, &ack_value()).await;
                return;
            }
            Some(Ok(Assembled::Message(crate::wire::ChunkKind::Text, b))) => match String::from_utf8(b.to_vec()) {
                Ok(t) => Chunk::Text(t),
                Err(_) => {
                    let _ = self.writer.respond(request_id, &Err(Fault::InvalidRequest.into())).await;
                    return;
                }
            },
            Some(Ok(Assembled::Message(_, b))) => Chunk::Binary(b),
            Some(Ok(Assembled::TooBig)) => Chunk::Close(Some(CLOSE_TOO_BIG)),
            Some(Ok(Assembled::Discarded | Assembled::Closed)) => Chunk::Close(p.close_code),
        };
        if matches!(chunk, Chunk::Close(_)) {
            lock(&self.assemblers).remove(&p.stream);
        }
        let me = self.clone();
        let stream = p.stream.clone();
        let rid = request_id.to_string();
        let ack = Ack::new(move || {
            lock(&me.streams).consumed(&stream);
            me.writer.respond_soon(&rid, ack_value());
        });
        let mut feeds = lock(&self.feeds);
        let Some(feed) = feeds.get_mut(&p.stream) else {
            drop(feeds);
            drop(ack);
            return;
        };
        let end = match &chunk {
            Chunk::Data(b) => {
                feed.received += b.len() as u64;
                feed.limit.is_some_and(|l| feed.received > l).then_some(BodyEnd::TooLarge)
            }
            Chunk::Close(code) if feed.end.is_some() => {
                match crate::wire::request_body_end(*code, feed.received, feed.declared) {
                    BodyEnd::Complete => None,
                    other => Some(other),
                }
            }
            _ => None,
        };
        if let Some(end) = end {
            // Past max_body_bytes (413) or aborted (uncertain): the runtime
            // answers; whatever still arrives is acknowledged and dropped.
            if let Some(tx) = feed.end.take() {
                let _ = tx.send(end);
            }
            if !matches!(chunk, Chunk::Close(_)) {
                lock(&self.streams).drop_stream(&p.stream);
            }
            feeds.remove(&p.stream);
            drop(feeds);
            drop(ack);
            return;
        }
        let closing = matches!(chunk, Chunk::Close(_));
        if feed.tx.try_send((chunk, ack)).is_err() {
            warn!(stream = %p.stream, "inbound stream overflow");
        }
        if closing {
            feeds.remove(&p.stream);
            lock(&self.open_websockets).remove(&p.stream);
        }
    }

    async fn on_lifecycle(self: Arc<Self>, env: RequestEnvelope, p: LifecyclePayload) {
        let runtime = self.runtime.clone();
        let scope = receipt_scope(Operation::Lifecycle, &runtime.manifest.id, self.connection);
        let digest = env.digest();
        let deadline = deadline_after(p.timeout_ms);
        let begin = lock(&runtime.receipts).begin(&scope, &env.request_id, digest, now_ms());
        let result = match begin {
            Begin::Replay(r) => r,
            Begin::Wait(w) => match crate::receipts::wait_result(w, deadline).await {
                Some(r) => r,
                None => return,
            },
            Begin::Run => {
                let result = self.run_lifecycle(&env.request_id, &p).await;
                lock(&runtime.receipts).commit(&scope, &env.request_id, digest, result.clone(), now_ms());
                result
            }
        };
        if Instant::now() < deadline {
            let _ = self.writer.respond(&env.request_id, &result).await;
        }
        if p.phase == Phase::Unregister && result.is_ok() {
            lock(&runtime.receipts).drop_scope(&scope);
            self.shutdown_graceful("unregistered").await;
        }
    }

    async fn run_lifecycle(self: &Arc<Self>, request_id: &str, p: &LifecyclePayload) -> WireResult {
        let applied = {
            let mut guard = lock(&self.lifecycle);
            match guard.as_mut() {
                Some(l) => l.apply(p.phase, p.generation),
                None => Err(FaultError::new(Fault::Unavailable, "not bound")),
            }
        };
        if let Err(f) = applied {
            return Err(f.fault.into());
        }
        let deadline = deadline_after(p.timeout_ms);
        match p.phase {
            Phase::Drain => {
                let budget = drain_budget_ms(self.runtime.manifest.drain_timeout_ms(), p.timeout_ms, REPLY_MARGIN_MS);
                let until = Instant::now() + Duration::from_millis(budget);
                loop {
                    let idle = self.idle.notified();
                    if !lock(&self.inflight).values().any(|t| t.drains) {
                        break;
                    }
                    if tokio::time::timeout_at(until, idle).await.is_err() {
                        break;
                    }
                }
                self.fence(Some(request_id));
            }
            Phase::Unregister => self.fence(Some(request_id)),
            _ => {}
        }
        let cx = Cx::new(request_id.to_string(), deadline, CoreClient { inner: self.clone() });
        let handled = tokio::time::timeout_at(deadline, self.runtime.capability.lifecycle(p.phase, &cx)).await;
        match handled {
            Err(_) => Err(Fault::Unavailable.into()),
            Ok(Err(e)) => Err(match e {
                HandlerError::Fault(f) => f.into(),
                HandlerError::Failed(_) => Fault::Unavailable.into(),
            }),
            Ok(Ok(detail)) if p.phase == Phase::Health => {
                let mut v = json!({"healthy": true});
                if let Some(d) = detail {
                    v["detail"] = Value::String(d.chars().take(512).collect());
                }
                Ok(v)
            }
            Ok(Ok(_)) => ack_value(),
        }
    }

    async fn on_call(self: &Arc<Self>, env: RequestEnvelope) {
        // Answer order (revision 3): inbound checks were done when the frame
        // was read; then the receipt lookup; then the lifecycle state.
        let runtime = self.runtime.clone();
        let operation = env.operation();
        let route = match &env.request {
            Request::Http(p) => runtime.manifest.route(&p.route).cloned(),
            _ => None,
        };
        let streamed_body = matches!(&env.request, Request::Http(p) if p.is_streamed());
        let timeout_ms = env.request.timeout_ms().unwrap_or(DEFAULT_CALL_TIMEOUT_MS);
        let deadline = deadline_after(timeout_ms);
        let receipt = needs_receipt(operation, route.as_ref()).then(|| {
            (receipt_scope(operation, &runtime.manifest.id, self.connection), env.digest())
        });
        if let Some((scope, digest)) = &receipt {
            let begin = lock(&runtime.receipts).begin(scope, &env.request_id, *digest, now_ms());
            match begin {
                Begin::Run => {}
                Begin::Replay(result) => {
                    if streamed_body {
                        self.drop_body(&env.request_id);
                    }
                    let _ = self.writer.respond(&env.request_id, &result).await;
                    return;
                }
                Begin::Wait(w) => {
                    if streamed_body {
                        self.drop_body(&env.request_id);
                    }
                    let me = self.clone();
                    crate::spawn_named("ozma-capability-retry-wait", async move {
                        if let Some(r) = crate::receipts::wait_result(w, deadline).await {
                            let _ = me.writer.respond(&env.request_id, &r).await;
                        }
                    });
                    return;
                }
            }
        }
        let admitted = lock(&self.lifecycle)
            .as_ref()
            .map(|l| l.admit(operation))
            .unwrap_or_else(|| Err(FaultError::new(Fault::Unavailable, "not bound")));
        if let Err(f) = admitted {
            if let Some((scope, digest)) = &receipt {
                lock(&runtime.receipts).cancel(scope, &env.request_id, *digest, false, now_ms());
            }
            if streamed_body {
                self.drop_body(&env.request_id);
            }
            let _ = self.writer.respond(&env.request_id, &Err(f.fault.into())).await;
            return;
        }
        // Open the request body stream before the core sends its frames.
        let (body, too_large) = match &env.request {
            Request::Http(p) if p.is_streamed() => {
                let (tx, stream) = ChunkStream::channel(self.window());
                let (big_tx, big_rx) = oneshot::channel();
                let declared = p
                    .headers
                    .iter()
                    .find(|(n, _)| n == "content-length")
                    .and_then(|(_, v)| v.parse::<u64>().ok());
                lock(&self.streams).open(&env.request_id);
                lock(&self.feeds).insert(
                    env.request_id.clone(),
                    Feed {
                        tx,
                        limit: route.as_ref().and_then(|r| r.max_body_bytes),
                        declared,
                        received: 0,
                        end: Some(big_tx),
                    },
                );
                (
                    Some(Body::Stream(BodyStream {
                        inner: stream,
                        limit: route.as_ref().and_then(|r| r.max_body_bytes),
                        received: 0,
                        declared,
                        done: false,
                    })),
                    Some(big_rx),
                )
            }
            Request::Rpc(p) if p.is_streamed() => {
                // A streamed rpc body, bounded by the provider's own limit.
                let limit = runtime.capability.rpc_body_limit(&p.contract, &p.method);
                let (tx, stream) = ChunkStream::channel(self.window());
                let (big_tx, big_rx) = oneshot::channel();
                lock(&self.streams).open(&env.request_id);
                lock(&self.feeds).insert(
                    env.request_id.clone(),
                    Feed { tx, limit, declared: None, received: 0, end: Some(big_tx) },
                );
                (
                    Some(Body::Stream(BodyStream { inner: stream, limit, received: 0, declared: None, done: false })),
                    Some(big_rx),
                )
            }
            _ => (None, None),
        };
        let cx = Cx::new(env.request_id.clone(), deadline, CoreClient { inner: self.clone() });
        let effect = cx.effect_signal();
        let me = self.clone();
        let request_id = env.request_id.clone();
        let key = env.request_id.clone();
        let receipt_for_task = receipt.clone();
        let (start_tx, start_rx) = oneshot::channel::<()>();
        // Late-work limit: receipted work runs on past its deadline (no
        // reply) until deadline + drain_timeout_ms; unreceipted work stops at
        // its deadline.
        let limit = if receipt.is_some() {
            deadline + Duration::from_millis(runtime.manifest.drain_timeout_ms())
        } else {
            deadline
        };
        let late_effect = effect.clone();
        let task = crate::spawn_named("ozma-capability-handler", async move {
            let _ = start_rx.await;
            let ran = tokio::time::timeout_at(limit, me.run_call(env.request, body, too_large, route, cx)).await;
            let now = now_ms();
            let Ok(result) = ran else {
                if lock(&me.inflight).remove(&request_id).is_some() {
                    if let Some((scope, digest)) = &receipt_for_task {
                        lock(&me.runtime.receipts).cancel(scope, &request_id, *digest, late_effect.started(), now);
                    }
                }
                me.idle.notify_waiters();
                return;
            };
            let still_ours = lock(&me.inflight).remove(&request_id).is_some();
            me.idle.notify_waiters();
            if !still_ours {
                return;
            }
            let (result, streamer) = result;
            if let Some((scope, digest)) = &receipt_for_task {
                if streamer.as_ref().is_some_and(Streamer::is_no_receipt) {
                    // Revision 5: past the provider's body limit nothing ran,
                    // so no receipt is kept and a retry runs.
                    lock(&me.runtime.receipts).cancel(scope, &request_id, *digest, false, now);
                } else {
                    lock(&me.runtime.receipts).commit(scope, &request_id, *digest, result.clone(), now);
                }
            }
            if Instant::now() < deadline {
                let _ = me.writer.respond(&request_id, &result).await;
                if let Some(streamer) = streamer {
                    streamer.run(me.clone()).await;
                }
            }
        });
        lock(&self.inflight).insert(
            key,
            InflightTask {
                abort: task.abort_handle(),
                effect,
                receipt,
                drains: true,
            },
        );
        let _ = start_tx.send(());
    }

    fn drop_body(&self, request_id: &str) {
        let mut streams = lock(&self.streams);
        streams.open(request_id);
        streams.drop_stream(request_id);
    }

    async fn run_call(
        self: &Arc<Self>,
        request: Request,
        body: Option<Body>,
        too_large: Option<oneshot::Receiver<BodyEnd>>,
        route: Option<crate::manifest::Route>,
        cx: Cx,
    ) -> (WireResult, Option<Streamer>) {
        let capability = self.runtime.capability.clone();
        cx.effect_signal().invoke();
        match request {
            Request::Rpc(p) => {
                let context = p.context.clone().unwrap_or_else(|| crate::context::RpcContext {
                    caller: crate::context::Caller {
                        capability: String::new(),
                        generation: 1,
                    },
                    principal: None,
                    scopes: None,
                    session: None,
                    auth_method: None,
                });
                let handled = capability.rpc(
                    RpcRequest { contract: p.contract, major: p.major, method: p.method, args: p.args, context, body },
                    cx,
                );
                let r = match too_large {
                    Some(mut over) => {
                        tokio::pin!(handled);
                        // The limit signal comes before the body stream ends,
                        // so it is checked first.
                        tokio::select! {
                            biased;
                            end = &mut over => match end {
                                // resource_exhausted at once, no receipt.
                                Ok(BodyEnd::TooLarge) => {
                                    return (crate::wire::rpc_body_limit(1, Some(0)).unwrap_or(Err(Fault::ResourceExhausted.into())), Some(Streamer::NoReceipt));
                                }
                                _ => handled.await,
                            },
                            r = &mut handled => r,
                        }
                    }
                    None => handled.await,
                };
                (r.or_else(|e| handler_result(Operation::Rpc, e)), None)
            }
            Request::Event(p) => {
                let Some(context) = p.context.clone() else {
                    return (Err(Fault::InvalidRequest.into()), None);
                };
                let r = capability
                    .event(
                        EventDelivery {
                            topic: p.topic,
                            major: p.major,
                            data: p.data,
                            context,
                        },
                        cx,
                    )
                    .await;
                (
                    r.map(|_| Value::Object(Map::new()))
                        .or_else(|e| handler_result(Operation::Event, e)),
                    None,
                )
            }
            Request::Http(p) => self.run_http(p, body, too_large, route, cx).await,
            _ => (Err(Fault::InvalidRequest.into()), None),
        }
    }

    async fn run_http(
        self: &Arc<Self>,
        p: HttpPayload,
        body: Option<Body>,
        too_large: Option<oneshot::Receiver<BodyEnd>>,
        route: Option<crate::manifest::Route>,
        cx: Cx,
    ) -> (WireResult, Option<Streamer>) {
        let body = match (body, &p.body_b64) {
            (Some(b), _) => b,
            (None, Some(b64)) => match crate::wire::b64_decode(b64) {
                Ok(bytes) => Body::Inline(Bytes::from(bytes)),
                Err(f) => return (Err(f.fault.into()), None),
            },
            (None, None) => Body::Empty,
        };
        let max_body = route.as_ref().and_then(|r| r.max_body_bytes);
        if let Body::Inline(b) = &body {
            if let Some(r) = body_limit_result(b.len() as u64, max_body) {
                return (Ok(serde_json::to_value(r).unwrap_or(Value::Null)), None);
            }
        }
        let kind = route.as_ref().map(|r| r.kind).unwrap_or(RouteKind::Http);
        let request = HttpRequest {
            route: p.route.clone(),
            method: p.method,
            path: p.path.clone(),
            query: p.query.clone().unwrap_or_default(),
            headers: p.headers.clone(),
            body,
            context: p.context.clone(),
        };
        let capability = self.runtime.capability.clone();
        let stream_id = cx.request_id.clone();
        let handler = capability.http(request, cx);
        let outcome = match too_large {
            Some(rx) => {
                tokio::select! {
                    r = handler => Ok(r),
                    Ok(end) = rx => Err(end),
                }
            }
            None => Ok(handler.await),
        };
        let outcome = match outcome {
            Ok(o) => o,
            Err(BodyEnd::TooLarge) => {
                let r = body_limit_result(u64::MAX, Some(0)).map(|r| serde_json::to_value(r).unwrap_or(Value::Null));
                return (r.ok_or(Fault::BackendUnavailable.into()), None);
            }
            // An aborted body is not run as if complete: uncertain, kept as
            // the receipt.
            Err(_) => return (Err(Fault::Uncertain.into()), None),
        };
        let response = match outcome {
            Ok(r) => r,
            Err(e) => return (handler_result(Operation::Http, e), None),
        };
        self.encode_response(&p, &stream_id, kind, response)
    }

    fn encode_response(
        self: &Arc<Self>,
        p: &HttpPayload,
        stream: &str,
        kind: RouteKind,
        response: HttpResponse,
    ) -> (WireResult, Option<Streamer>) {
        let headers: Vec<(String, String)> = response
            .headers
            .iter()
            .map(|(n, v)| (n.to_ascii_lowercase(), v.clone()))
            .collect();
        let status = response.status;
        let head = |extra: Value| {
            let mut v = json!({"status": status, "headers": headers});
            if let (Value::Object(m), Value::Object(e)) = (&mut v, extra) {
                m.extend(e);
            }
            v
        };
        match response.body {
            ResponseBody::WebSocket(run) => {
                if kind != RouteKind::Websocket || status != 101 {
                    return (crate::wire::handler_error_result(Operation::Http), None);
                }
                // Open the inbound side before the 101 goes out.
                let (tx, inbound) = ChunkStream::channel(self.window());
                {
                    let mut streams = lock(&self.streams);
                    streams.open(stream);
                    streams.set_kind(stream, crate::streams::StreamKind::Websocket);
                }
                let minor = self.minor.load(Ordering::Relaxed);
                let limit = match (&route_limit(&self.runtime.manifest, &p.route), minor) {
                    (Some(l), 1..) => *l,
                    _ => crate::wire::WEBSOCKET_MESSAGE_BYTES,
                };
                lock(&self.assemblers).insert(stream.to_string(), crate::wire::MessageAssembler::new(limit));
                lock(&self.feeds).insert(
                    stream.to_string(),
                    Feed {
                        tx,
                        limit: None,
                        declared: None,
                        received: 0,
                        end: None,
                    },
                );
                (Ok(head(json!({}))), Some(Streamer::WebSocket(stream.to_string(), inbound, run, p.timeout_ms, limit)))
            }
            _ if status == 101 => (crate::wire::handler_error_result(Operation::Http), None),
            // Revision 5: a result to a forwarded HEAD has no body; its one
            // content-length is the length a GET would return (the full
            // body's, unless the handler set one).
            body if p.method == crate::manifest::Method::Head => {
                let mut v = head(json!({}));
                let has_length = headers.iter().any(|(n, _)| n == "content-length");
                if let (ResponseBody::Full(bytes), false) = (&body, has_length) {
                    if let Some(h) = v["headers"].as_array_mut() {
                        h.push(json!(["content-length", bytes.len().to_string()]));
                    }
                }
                (Ok(v), None)
            }
            ResponseBody::Full(bytes) if bytes.len() <= INLINE_BODY_BYTES => {
                (Ok(head(json!({"body_b64": crate::wire::b64_encode(&bytes)}))), None)
            }
            ResponseBody::Full(bytes) => (
                Ok(head(json!({"streamed": true}))),
                Some(Streamer::Bytes(stream.to_string(), bytes, p.timeout_ms)),
            ),
            ResponseBody::Stream(rx) => (
                Ok(head(json!({"streamed": true}))),
                Some(Streamer::Channel(stream.to_string(), rx, p.timeout_ms)),
            ),
        }
    }
}

/// A WebSocket route's `max_message_bytes`.
fn route_limit(m: &Manifest, route: &str) -> Option<u64> {
    m.route(route).map(crate::manifest::Route::max_message_bytes)
}

/// Sends a response body or runs a WebSocket after the result went out.
enum Streamer {
    Bytes(String, Bytes, u64),
    Channel(String, mpsc::Receiver<Bytes>, u64),
    /// Stream, inbound messages, handler, acknowledgement deadline, and the
    /// route's `max_message_bytes`.
    WebSocket(String, ChunkStream, crate::capability::WsHandler, u64, u64),
    /// Nothing to stream; the answer keeps no receipt (an rpc body past
    /// the provider's limit).
    NoReceipt,
}

impl Streamer {
    fn is_no_receipt(&self) -> bool {
        matches!(self, Streamer::NoReceipt)
    }

    async fn run(self, inner: Arc<Inner>) {
        let window = inner.window();
        match self {
            Streamer::NoReceipt => {}
            Streamer::Bytes(stream, bytes, ack_ms) => {
                let out = StreamOut::new(&stream, window, ack_ms);
                for chunk in bytes.chunks(INLINE_BODY_BYTES) {
                    if out.send(&*inner, Chunk::Data(Bytes::copy_from_slice(chunk))).await.is_err() {
                        return;
                    }
                }
                let _ = out.finish(&*inner, None).await;
            }
            Streamer::Channel(stream, mut rx, ack_ms) => {
                let out = StreamOut::new(&stream, window, ack_ms);
                loop {
                    let bytes = tokio::select! {
                        biased;
                        _ = out.failed() => return,
                        bytes = rx.recv() => match bytes {
                            Some(bytes) => bytes,
                            None => break,
                        },
                    };
                    for chunk in bytes.chunks(INLINE_BODY_BYTES) {
                        if out.send(&*inner, Chunk::Data(Bytes::copy_from_slice(chunk))).await.is_err() {
                            return;
                        }
                    }
                }
                let _ = out.finish(&*inner, None).await;
            }
            Streamer::WebSocket(stream, inbound, run, ack_ms, limit) => {
                let out = StreamOut::new(&stream, window, ack_ms);
                lock(&inner.open_websockets).insert(stream.clone());
                let (tx, mut rx) = mpsc::channel::<WsMessage>(window.max(1));
                let socket = WebSocket { rx: inbound, tx };
                let app = crate::spawn_named("ozma-capability-websocket", run(socket));
                let mut code = None;
                let minor = inner.minor.load(Ordering::Relaxed);
                while let Some(message) = rx.recv().await {
                    let chunk = match message {
                        WsMessage::Text(t) => Chunk::Text(t),
                        WsMessage::Binary(b) => Chunk::Binary(b),
                        WsMessage::Close(c) => {
                            code = Some(c.unwrap_or(1000));
                            break;
                        }
                    };
                    match out.send_message(&*inner, chunk, limit, minor).await {
                        Ok(true) => {}
                        Ok(false) => {
                            // Over max_message_bytes: closed with 1009.
                            app.abort();
                            lock(&inner.open_websockets).remove(&stream);
                            return;
                        }
                        Err(_) => {
                            app.abort();
                            return;
                        }
                    }
                }
                lock(&inner.open_websockets).remove(&stream);
                let failed = app.await.is_err();
                let code = if failed { CLOSE_ABORTED } else { code.unwrap_or(1000) };
                let _ = out.finish(&*inner, Some(code)).await;
                lock(&inner.feeds).remove(&stream);
                lock(&inner.streams).close(&stream);
            }
        }
    }
}

/// What a capability does with work in flight when its connection is lost
/// (revision 5): receipted work continues (under the late-work cap, its
/// result going only to its receipt) when the worker will reconnect;
/// everything else is cancelled. No reply is sent for either.
pub fn on_connection_loss(receipted: bool, will_reconnect: bool) -> &'static str {
    if receipted && will_reconnect {
        "continue"
    } else {
        "cancel"
    }
}
