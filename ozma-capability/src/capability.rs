// SPDX-License-Identifier: AGPL-3.0-only
//! What a capability author implements: the [`Capability`] trait and the
//! request and response types its handlers see.
//!
//! The same trait serves an in-process Rust capability linked into the core
//! and a Rust process capability using [`crate::client`]. The runtime applies
//! the capability-side rules around it (inbound checks, lifecycle order,
//! receipts, deadlines, drain fencing, handler-error mapping, body limits).

use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::Arc;

use async_trait::async_trait;
use bytes::Bytes;
use futures_util::future::BoxFuture;
use serde_json::{Map, Value};
use tokio::time::Instant;

use crate::client::CoreClient;
use crate::context::{EventContext, HttpContext, RpcContext};
use crate::fault::{Fault, FaultError};
use crate::manifest::Method;
use crate::session::{Chunk, ChunkStream};
use crate::wire::Phase;

/// A handler failure. A [`Fault`] travels as that fault; any other error is
/// mapped by the handler-error rules (`http` → 500, `rpc`/`event` →
/// `backend_unavailable`, `lifecycle` → `unavailable`).
#[derive(Debug, Clone, thiserror::Error)]
pub enum HandlerError {
    #[error(transparent)]
    Fault(#[from] FaultError),
    #[error("handler failed: {0}")]
    Failed(String),
}

impl HandlerError {
    pub fn fault(fault: Fault, detail: impl Into<String>) -> Self {
        Self::Fault(FaultError::new(fault, detail))
    }

    pub fn failed(detail: impl std::fmt::Display) -> Self {
        Self::Failed(detail.to_string())
    }
}

impl From<Fault> for HandlerError {
    fn from(f: Fault) -> Self {
        Self::Fault(f.into())
    }
}

/// Whether a request's effect may have started (revision 3): before its
/// handler is invoked, no; once invoked, yes, unless the handler declared
/// [`Cx::no_effect_yet`], which lasts until [`Cx::effect_starting`].
#[derive(Debug, Default)]
pub struct EffectSignal(AtomicU8);

const PENDING: u8 = 0;
const INVOKED: u8 = 1;
const HELD: u8 = 2;
const EFFECT: u8 = 3;

impl EffectSignal {
    pub fn invoke(&self) {
        let _ = self.0.compare_exchange(PENDING, INVOKED, Ordering::SeqCst, Ordering::SeqCst);
    }

    /// Refused before the handler is invoked or after an effect started.
    pub fn no_effect_yet(&self) -> Result<(), FaultError> {
        match self.0.load(Ordering::SeqCst) {
            INVOKED | HELD => {
                self.0.store(HELD, Ordering::SeqCst);
                Ok(())
            }
            EFFECT => Err(FaultError::new(Fault::Conflict, "an effect has already started")),
            _ => Err(FaultError::new(Fault::Conflict, "the handler has not been invoked")),
        }
    }

    /// Refused before the handler is invoked.
    pub fn effect_starting(&self) -> Result<(), FaultError> {
        if self.0.load(Ordering::SeqCst) == PENDING {
            return Err(FaultError::new(Fault::Conflict, "the handler has not been invoked"));
        }
        self.0.store(EFFECT, Ordering::SeqCst);
        Ok(())
    }

    pub fn started(&self) -> bool {
        matches!(self.0.load(Ordering::SeqCst), INVOKED | EFFECT)
    }
}

/// Per-request context handed to handlers.
#[derive(Clone)]
pub struct Cx {
    pub request_id: String,
    pub deadline: Instant,
    pub core: CoreClient,
    effect: Arc<EffectSignal>,
}

impl Cx {
    pub(crate) fn new(request_id: String, deadline: Instant, core: CoreClient) -> Self {
        Self {
            request_id,
            deadline,
            core,
            effect: Arc::new(EffectSignal::default()),
        }
    }

    /// Declare that no effect has started yet. Without it, a request fenced
    /// at `drain`, `unregister`, connection loss or the late-work limit
    /// after its handler was invoked records `uncertain` and is not run
    /// again. With it, until [`Cx::effect_starting`], such a request keeps
    /// no receipt and a retry runs it. A handler that declares it wrongly
    /// breaks at-most-once for that request.
    pub fn no_effect_yet(&self) -> Result<(), FaultError> {
        self.effect.no_effect_yet()
    }

    /// Declare that the handler is about to start its first effect.
    pub fn effect_starting(&self) -> Result<(), FaultError> {
        self.effect.effect_starting()
    }

    pub fn effect_started(&self) -> bool {
        self.effect.started()
    }

    pub(crate) fn effect_signal(&self) -> Arc<EffectSignal> {
        self.effect.clone()
    }

    /// The `timeout_ms` of a call made while handling this request
    /// (revision 5): the caller's bound (default 30000 ms), at most this
    /// request's remaining time less the reply margin; `uncertain` with no
    /// time left.
    pub fn call_timeout_ms(&self, requested_ms: Option<u64>) -> Result<u64, FaultError> {
        let remaining = self.deadline.saturating_duration_since(Instant::now()).as_millis() as u64;
        crate::wire::call_timeout_ms(requested_ms, Some((0, remaining)), 0)
    }

    /// Call a required contract while handling this request, bounded by the
    /// request's remaining time.
    pub async fn call(&self, contract: &str, major: u32, method: &str, args: serde_json::Value) -> Result<serde_json::Value, FaultError> {
        let options = crate::client::CallOptions { timeout_ms: Some(self.call_timeout_ms(None)?), ..Default::default() };
        self.core.call_with(contract, major, method, args, options).await.map(|(v, _)| v)
    }
}

impl std::fmt::Debug for Cx {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Cx").field("request_id", &self.request_id).finish()
    }
}

/// Body of a forwarded request.
#[derive(Debug)]
pub enum Body {
    Empty,
    Inline(Bytes),
    /// Streamed: chunks arrive as `data` frames until `close`.
    Stream(BodyStream),
}

/// Why a streamed body did not complete.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum BodyError {
    #[error("body aborted")]
    Aborted,
    #[error("body larger than max_body_bytes")]
    TooLarge,
}

/// A streamed request body.
#[derive(Debug)]
pub struct BodyStream {
    pub(crate) inner: ChunkStream,
    pub(crate) limit: Option<u64>,
    pub(crate) received: u64,
    pub(crate) declared: Option<u64>,
    pub(crate) done: bool,
}

impl BodyStream {
    /// Next body bytes; `Ok(None)` at the end of a complete body.
    pub async fn next(&mut self) -> Result<Option<Bytes>, BodyError> {
        if self.done {
            return Ok(None);
        }
        match self.inner.recv().await {
            Some(Chunk::Data(b)) => {
                self.received += b.len() as u64;
                if self.limit.is_some_and(|l| self.received > l) {
                    self.done = true;
                    return Err(BodyError::TooLarge);
                }
                Ok(Some(b))
            }
            Some(Chunk::Close(None)) if self.declared.is_none_or(|d| d == self.received) => {
                self.done = true;
                Ok(None)
            }
            Some(Chunk::Close(Some(1009))) => {
                self.done = true;
                Err(BodyError::TooLarge)
            }
            _ => {
                self.done = true;
                Err(BodyError::Aborted)
            }
        }
    }
}

impl Body {
    /// Collect the whole body.
    pub async fn bytes(self) -> Result<Bytes, BodyError> {
        match self {
            Body::Empty => Ok(Bytes::new()),
            Body::Inline(b) => Ok(b),
            Body::Stream(mut s) => {
                let mut out = Vec::new();
                while let Some(b) = s.next().await? {
                    out.extend_from_slice(&b);
                }
                Ok(Bytes::from(out))
            }
        }
    }
}

/// A forwarded `http` request.
#[derive(Debug)]
pub struct HttpRequest {
    pub route: String,
    pub method: Method,
    /// Raw path as the edge received it, still percent-encoded.
    pub path: String,
    pub query: String,
    pub headers: Vec<(String, String)>,
    pub body: Body,
    pub context: HttpContext,
}

impl HttpRequest {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(n, _)| n == name)
            .map(|(_, v)| v.as_str())
    }
}

/// A WebSocket message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WsMessage {
    Text(String),
    Binary(Bytes),
    Close(Option<u16>),
}

/// The capability end of an accepted WebSocket.
pub struct WebSocket {
    pub(crate) rx: ChunkStream,
    pub(crate) tx: tokio::sync::mpsc::Sender<WsMessage>,
}

impl WebSocket {
    /// Next message from the client; `None` once the socket is gone.
    pub async fn recv(&mut self) -> Option<WsMessage> {
        match self.rx.recv().await? {
            Chunk::Text(t) => Some(WsMessage::Text(t)),
            Chunk::Binary(b) | Chunk::Data(b) => Some(WsMessage::Binary(b)),
            Chunk::Close(c) => Some(WsMessage::Close(c)),
        }
    }

    /// Send a message. A message over 32 KiB closes the socket with 1009.
    pub async fn send(&self, message: WsMessage) -> Result<(), FaultError> {
        self.tx
            .send(message)
            .await
            .map_err(|_| FaultError::new(Fault::Unavailable, "websocket closed"))
    }
}

/// Runs a WebSocket after the 101 has been sent.
pub type WsHandler = Box<dyn FnOnce(WebSocket) -> BoxFuture<'static, ()> + Send>;

/// Response body.
pub enum ResponseBody {
    /// Sent inline when ≤ 32 KiB, otherwise streamed by the runtime.
    Full(Bytes),
    /// Streamed chunks; the runtime sends `close` when the sender drops.
    Stream(tokio::sync::mpsc::Receiver<Bytes>),
    /// Accept a WebSocket upgrade (status 101).
    WebSocket(WsHandler),
}

impl std::fmt::Debug for ResponseBody {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ResponseBody::Full(b) => write!(f, "Full({} bytes)", b.len()),
            ResponseBody::Stream(_) => f.write_str("Stream"),
            ResponseBody::WebSocket(_) => f.write_str("WebSocket"),
        }
    }
}

#[derive(Debug)]
pub struct HttpResponse {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: ResponseBody,
}

impl HttpResponse {
    pub fn new(status: u16, body: impl Into<Bytes>) -> Self {
        Self {
            status,
            headers: Vec::new(),
            body: ResponseBody::Full(body.into()),
        }
    }

    pub fn json(status: u16, value: &Value) -> Self {
        Self {
            status,
            headers: vec![("content-type".into(), "application/json".into())],
            body: ResponseBody::Full(Bytes::from(value.to_string())),
        }
    }

    pub fn header(mut self, name: &str, value: &str) -> Self {
        self.headers.push((name.to_ascii_lowercase(), value.to_string()));
        self
    }

    /// Accept a WebSocket upgrade.
    pub fn websocket<F>(headers: Vec<(String, String)>, run: F) -> Self
    where
        F: FnOnce(WebSocket) -> BoxFuture<'static, ()> + Send + 'static,
    {
        Self {
            status: 101,
            headers,
            body: ResponseBody::WebSocket(Box::new(run)),
        }
    }
}

/// A routed `rpc` call.
#[derive(Debug)]
pub struct RpcRequest {
    pub contract: String,
    pub major: u32,
    pub method: String,
    pub args: Map<String, Value>,
    pub context: RpcContext,
    /// A streamed request body (ABI 1.1 `streamed`), bounded by
    /// [`Capability::rpc_body_limit`].
    pub body: Option<Body>,
}

/// An event delivery.
#[derive(Debug, Clone)]
pub struct EventDelivery {
    pub topic: String,
    pub major: u32,
    pub data: Map<String, Value>,
    pub context: EventContext,
}

/// A controller capability. Every method has a default so a capability
/// implements only what its manifest declares.
#[async_trait]
pub trait Capability: Send + Sync + 'static {
    /// A lifecycle phase. For `health`, `Ok(detail)` is healthy; an error
    /// is unhealthy. Errors on other phases fail the phase (`unavailable`).
    async fn lifecycle(&self, phase: Phase, cx: &Cx) -> Result<Option<String>, HandlerError> {
        let _ = (phase, cx);
        Ok(None)
    }

    async fn http(&self, request: HttpRequest, cx: Cx) -> Result<HttpResponse, HandlerError> {
        let _ = (request, cx);
        Ok(HttpResponse::new(404, Bytes::new()))
    }

    async fn rpc(&self, request: RpcRequest, cx: Cx) -> Result<Value, HandlerError> {
        let _ = (request, cx);
        Err(Fault::Unsupported.into())
    }

    /// This provider's own limit on a streamed `rpc` request body (not a
    /// manifest field; revision 5). Past it the runtime answers
    /// `resource_exhausted` at once, keeps no receipt, and acknowledges and
    /// drops the frames that still arrive. `None`: unbounded.
    fn rpc_body_limit(&self, contract: &str, method: &str) -> Option<u64> {
        let _ = (contract, method);
        None
    }

    async fn event(&self, event: EventDelivery, cx: Cx) -> Result<(), HandlerError> {
        let _ = (event, cx);
        Ok(())
    }
}
