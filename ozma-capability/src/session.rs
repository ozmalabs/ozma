// SPDX-License-Identifier: AGPL-3.0-only
//! Machinery shared by the core-side connection and the capability-side
//! runtime: request IDs, outstanding requests, outbound streams with window
//! and acknowledgement deadline, and inbound streams acknowledged on
//! consumption.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use bytes::Bytes;
use serde_json::Value;
use tokio::sync::{mpsc, oneshot, Notify};
use tokio::time::Instant;

use crate::fault::{Fault, FaultError};
use crate::streams::{Send as StreamSend, StreamSender, CLOSE_ABORTED};
use crate::transport::FrameTx;
use crate::wire::{
    b64_decode, b64_encode, encode_response, ChunkKind, Request, RequestEnvelope, Sent,
    StreamPayload, WireResult,
};

/// Milliseconds since a process-wide epoch.
pub fn now_ms() -> u64 {
    static EPOCH: OnceLock<std::time::Instant> = OnceLock::new();
    EPOCH.get_or_init(std::time::Instant::now).elapsed().as_millis() as u64
}

/// Lock a std mutex, recovering from poisoning (state stays consistent
/// because no critical section panics midway by design).
pub(crate) fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Request ID generator: `<prefix><counter>`, unique per generator.
#[derive(Debug)]
pub struct IdGen {
    prefix: String,
    next: AtomicU64,
}

impl IdGen {
    pub fn new(prefix: impl Into<String>) -> Self {
        Self {
            prefix: prefix.into(),
            next: AtomicU64::new(1),
        }
    }

    /// A random prefix so IDs stay unique across connections and restarts
    /// within `receipt_ttl_ms`.
    pub fn random(tag: &str) -> Self {
        Self::new(format!("{tag}{}-", random_token(6)))
    }

    pub fn next(&self) -> String {
        format!("{}{}", self.prefix, self.next.fetch_add(1, Ordering::Relaxed))
    }
}

/// Lowercase hex of `bytes` random bytes from the OS.
pub fn random_token(bytes: usize) -> String {
    let mut buf = vec![0u8; bytes];
    if getrandom::getrandom(&mut buf).is_err() {
        // The OS RNG failing is not recoverable for handle issuance; callers
        // that need secrecy use `secret_token`, which propagates the error.
        buf.iter_mut().enumerate().for_each(|(i, b)| *b = i as u8);
    }
    buf.iter().map(|b| format!("{b:02x}")).collect()
}

/// A secret token (launch handles). Fails if the OS RNG fails.
pub fn secret_token(bytes: usize) -> Result<String, FaultError> {
    let mut buf = vec![0u8; bytes];
    getrandom::getrandom(&mut buf)
        .map_err(|e| FaultError::new(Fault::Unavailable, format!("rng: {e}")))?;
    Ok(buf.iter().map(|b| format!("{b:02x}")).collect())
}

/// Writes envelopes to one connection. [`Writer::close`] drops the sender,
/// which ends the transport's writer task and closes the socket.
#[derive(Clone, Debug)]
pub struct Writer {
    tx: Arc<Mutex<Option<FrameTx>>>,
    /// The connection's negotiated minor (0 until hello): fault codes go
    /// out only at 1.3 ([`crate::wire::result_at`]).
    minor: Arc<std::sync::atomic::AtomicU32>,
}

impl Writer {
    pub fn new(tx: FrameTx) -> Self {
        Self {
            tx: Arc::new(Mutex::new(Some(tx))),
            minor: Arc::new(std::sync::atomic::AtomicU32::new(0)),
        }
    }

    /// Record the negotiated minor once hello is answered.
    pub fn set_minor(&self, minor: u32) {
        self.minor.store(minor, Ordering::Relaxed);
    }

    pub fn minor(&self) -> u32 {
        self.minor.load(Ordering::Relaxed)
    }

    fn sender(&self) -> Option<FrameTx> {
        lock(&self.tx).clone()
    }

    pub fn is_closed(&self) -> bool {
        self.sender().is_none_or(|t| t.is_closed())
    }

    /// Close the connection's write side.
    pub fn close(&self) {
        lock(&self.tx).take();
    }

    async fn send_frame(&self, frame: Vec<u8>) -> Result<(), FaultError> {
        let Some(tx) = self.sender() else {
            return Err(FaultError::new(Fault::Unavailable, "connection closed"));
        };
        crate::transport::send_frame(&tx, frame).await
    }

    pub async fn request(&self, env: &RequestEnvelope) -> Result<(), FaultError> {
        self.send_frame(env.encode()?).await
    }

    /// Send a response. A result too large for one frame is answered with
    /// `resource_exhausted` instead; a sender never writes a frame over 64 KiB.
    pub async fn respond(&self, request_id: &str, result: &WireResult) -> Result<(), FaultError> {
        // A relayed result or a replayed receipt loses its fault code on a
        // connection below 1.3; the receipt itself keeps it.
        let result = crate::wire::result_at(result, self.minor());
        let frame = match encode_response(request_id, &result) {
            Ok(f) => f,
            // A result that cannot be one frame is resource_exhausted; one
            // holding a number token over 1024 characters is a handler error.
            Err(e) if e.fault == Fault::ResourceExhausted => encode_response(request_id, &Err(Fault::ResourceExhausted.into()))?,
            Err(_) => encode_response(request_id, &Err(Fault::BackendUnavailable.into()))?,
        };
        self.send_frame(frame).await
    }

    /// Respond without awaiting (used from drop paths).
    pub fn respond_soon(&self, request_id: &str, result: WireResult) {
        let result = crate::wire::result_at(&result, self.minor());
        let frame = match encode_response(request_id, &result) {
            Ok(f) => f,
            Err(_) => return,
        };
        let body = frame[4..].to_vec();
        let Some(tx) = self.sender() else {
            return;
        };
        if let Err(mpsc::error::TrySendError::Full(body)) = tx.try_send(body) {
            crate::spawn_named("ozma-capability-ack", async move {
                let _ = tx.send(body).await;
            });
        }
    }
}

/// Who is waiting for a response.
pub enum Waiter {
    Result(oneshot::Sender<WireResult>),
    StreamAck(Arc<StreamOut>, u64),
}

/// Requests sent and awaiting a response.
#[derive(Default)]
pub struct Outstanding {
    map: Mutex<HashMap<String, (Sent, Waiter)>>,
}

impl Outstanding {
    pub fn insert(&self, request_id: &str, sent: Sent, waiter: Waiter) {
        lock(&self.map).insert(request_id.to_string(), (sent, waiter));
    }

    pub fn sent(&self, request_id: &str) -> Option<Sent> {
        lock(&self.map).get(request_id).map(|(s, _)| s.clone())
    }

    /// Resolve a request. Unknown IDs are ignored (late reply).
    pub fn resolve(&self, request_id: &str, result: WireResult) -> bool {
        let entry = lock(&self.map).remove(request_id);
        match entry {
            Some((_, Waiter::Result(tx))) => {
                let _ = tx.send(result);
                true
            }
            Some((_, Waiter::StreamAck(stream, seq))) => {
                stream.acked(seq, result);
                true
            }
            None => false,
        }
    }

    pub fn forget(&self, request_id: &str) {
        lock(&self.map).remove(request_id);
    }

    /// Resolve every outstanding request (connection lost, generation
    /// drained) with `fault`.
    pub fn fail_all(&self, fault: Fault) -> Vec<String> {
        let drained: Vec<(String, (Sent, Waiter))> = lock(&self.map).drain().collect();
        let mut ids = Vec::new();
        for (id, (_, waiter)) in drained {
            match waiter {
                Waiter::Result(tx) => {
                    let _ = tx.send(Err(fault.into()));
                }
                Waiter::StreamAck(stream, seq) => stream.acked(seq, Err(fault.into())),
            }
            ids.push(id);
        }
        ids
    }
}

/// One chunk of a stream as the application sees it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Chunk {
    Data(Bytes),
    Text(String),
    Binary(Bytes),
    Close(Option<u16>),
}

impl Chunk {
    pub fn kind(&self) -> ChunkKind {
        match self {
            Chunk::Data(_) => ChunkKind::Data,
            Chunk::Text(_) => ChunkKind::Text,
            Chunk::Binary(_) => ChunkKind::Binary,
            Chunk::Close(_) => ChunkKind::Close,
        }
    }

    pub fn len(&self) -> usize {
        match self {
            Chunk::Data(b) | Chunk::Binary(b) => b.len(),
            Chunk::Text(t) => t.len(),
            Chunk::Close(_) => 0,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn to_payload(&self, stream: &str, seq: u64) -> StreamPayload {
        let (data_b64, close_code) = match self {
            Chunk::Data(b) | Chunk::Binary(b) => (Some(b64_encode(b)), None),
            Chunk::Text(t) => (Some(b64_encode(t.as_bytes())), None),
            Chunk::Close(c) => (None, *c),
        };
        StreamPayload {
            stream: stream.to_string(),
            seq,
            chunk: self.kind(),
            data_b64,
            close_code,
            continues: None,
        }
    }

    pub fn from_payload(p: &StreamPayload) -> Result<Chunk, FaultError> {
        let data = || b64_decode(p.data_b64.as_deref().unwrap_or(""));
        Ok(match p.chunk {
            ChunkKind::Data => Chunk::Data(Bytes::from(data()?)),
            ChunkKind::Binary => Chunk::Binary(Bytes::from(data()?)),
            ChunkKind::Text => Chunk::Text(String::from_utf8(data()?).map_err(|_| {
                FaultError::new(Fault::InvalidRequest, "text chunk is not UTF-8")
            })?),
            ChunkKind::Close => Chunk::Close(p.close_code),
        })
    }
}

/// Sends stream frames and registers their acknowledgement waiters.
pub trait StreamPort: Send + Sync {
    fn next_id(&self) -> String;
    fn writer(&self) -> &Writer;
    fn register(&self, request_id: &str, waiter: Waiter);
    fn unregister(&self, request_id: &str);
}

/// Why an outbound stream stopped.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum StreamError {
    #[error("stream abandoned: acknowledgement deadline passed")]
    Abandoned,
    #[error("stream refused by peer: {0:?}")]
    Refused(Fault),
    #[error("stream closed")]
    Closed,
}

struct OutState {
    sender: StreamSender,
    failed: Option<StreamError>,
    closed: bool,
}

/// Sender side of one stream direction.
pub struct StreamOut {
    stream: String,
    state: Mutex<OutState>,
    notify: Notify,
}

impl StreamOut {
    pub fn new(stream: &str, window: usize, ack_timeout_ms: u64) -> Arc<Self> {
        Arc::new(Self {
            stream: stream.to_string(),
            state: Mutex::new(OutState {
                sender: StreamSender::new(window, ack_timeout_ms),
                failed: None,
                closed: false,
            }),
            notify: Notify::new(),
        })
    }

    pub fn stream_id(&self) -> &str {
        &self.stream
    }

    /// A refusal can arrive while the HTTP producer is idle, with no
    /// pending send to observe the failed window.
    pub(crate) async fn failed(&self) {
        loop {
            let notified = self.notify.notified();
            if lock(&self.state).failed.is_some() {
                return;
            }
            notified.await;
        }
    }

    fn acked(&self, seq: u64, result: WireResult) {
        let mut s = lock(&self.state);
        match result {
            Ok(_) => s.sender.ack(seq),
            Err(f) => {
                s.sender.ack(seq);
                if s.failed.is_none() {
                    s.failed = Some(StreamError::Refused(f.fault));
                }
            }
        }
        drop(s);
        self.notify.notify_waiters();
    }

    /// Send one chunk, waiting for window space. Past the acknowledgement
    /// deadline the stream is abandoned: `close` 1011 is sent and the caller
    /// treats the exchange as `uncertain`.
    pub async fn send(self: &Arc<Self>, port: &dyn StreamPort, chunk: Chunk) -> Result<(), StreamError> {
        let seq = self.reserve(port, chunk.kind()).await?;
        self.write(port, &chunk.to_payload(&self.stream, seq)).await
    }

    /// Send one WebSocket message (a `Text` or `Binary` chunk) on a route
    /// whose `max_message_bytes` is `max_message_bytes`, on a connection
    /// that negotiated `minor`: one chunk up to 32 KiB; with ABI 1.1,
    /// fragments with `continues` up to the limit; over the limit the
    /// socket closes with 1009 and the result is `Ok(false)`.
    pub async fn send_message(
        self: &Arc<Self>,
        port: &dyn StreamPort,
        chunk: Chunk,
        max_message_bytes: u64,
        minor: u32,
    ) -> Result<bool, StreamError> {
        let (kind, bytes) = match chunk {
            Chunk::Text(t) => (ChunkKind::Text, Bytes::from(t.into_bytes())),
            Chunk::Binary(b) => (ChunkKind::Binary, b),
            other => {
                self.send(port, other).await?;
                return Ok(true);
            }
        };
        match crate::wire::websocket_message(bytes.len(), max_message_bytes, minor) {
            crate::wire::MessagePlan::TooBig => {
                let _ = self.send(port, Chunk::Close(Some(crate::streams::CLOSE_TOO_BIG))).await;
                Ok(false)
            }
            crate::wire::MessagePlan::Send => {
                let seq = self.reserve(port, kind).await?;
                self.write(port, &raw_payload(&self.stream, seq, kind, &bytes, false)).await?;
                Ok(true)
            }
            crate::wire::MessagePlan::Fragments(n) => {
                for (i, piece) in bytes.chunks(crate::wire::INLINE_BODY_BYTES).enumerate() {
                    let seq = self.reserve(port, kind).await?;
                    self.write(port, &raw_payload(&self.stream, seq, kind, piece, i + 1 < n)).await?;
                }
                Ok(true)
            }
        }
    }

    /// Wait for window space and reserve the next sequence number. Past the
    /// acknowledgement deadline the stream is abandoned.
    async fn reserve(self: &Arc<Self>, port: &dyn StreamPort, kind: ChunkKind) -> Result<u64, StreamError> {
        enum Step {
            Go(u64),
            Wait(u64),
            Fail(StreamError),
            Abandon,
        }
        let seq = loop {
            let notified = self.notify.notified();
            let step = {
                let mut s = lock(&self.state);
                let now = now_ms();
                if let Some(e) = s.failed {
                    Step::Fail(e)
                } else if s.closed {
                    Step::Fail(StreamError::Closed)
                } else if s.sender.abandoned(now) {
                    s.failed = Some(StreamError::Abandoned);
                    Step::Abandon
                } else {
                    match s.sender.send(kind, now) {
                        StreamSend::Sent(seq) => {
                            if kind == ChunkKind::Close {
                                s.closed = true;
                            }
                            Step::Go(seq)
                        }
                        StreamSend::Blocked => Step::Wait(s.sender.next_deadline().unwrap_or(now)),
                    }
                }
            };
            match step {
                Step::Go(seq) => break seq,
                Step::Fail(e) => return Err(e),
                Step::Abandon => {
                    self.abandon(port).await;
                    return Err(StreamError::Abandoned);
                }
                Step::Wait(deadline) => {
                    let wait = Duration::from_millis(deadline.saturating_sub(now_ms()).max(1));
                    let _ = tokio::time::timeout(wait, notified).await;
                }
            }
        };
        Ok(seq)
    }

    async fn write(self: &Arc<Self>, port: &dyn StreamPort, payload: &StreamPayload) -> Result<(), StreamError> {
        let request_id = port.next_id();
        let seq = payload.seq;
        let env = RequestEnvelope::new(request_id.clone(), Request::Stream(payload.clone()));
        port.register(&request_id, Waiter::StreamAck(self.clone(), seq));
        if port.writer().request(&env).await.is_err() {
            port.unregister(&request_id);
            lock(&self.state).failed = Some(StreamError::Closed);
            return Err(StreamError::Closed);
        }
        Ok(())
    }

    async fn abandon(self: &Arc<Self>, port: &dyn StreamPort) {
        let seq = {
            let mut s = lock(&self.state);
            if s.closed {
                return;
            }
            s.closed = true;
            match s.sender.send(ChunkKind::Close, now_ms()) {
                StreamSend::Sent(seq) => seq,
                StreamSend::Blocked => return,
            }
        };
        let _ = self.write(port, &Chunk::Close(Some(CLOSE_ABORTED)).to_payload(&self.stream, seq)).await;
    }

    /// End the stream: `close` with an optional code, then wait until every
    /// frame is acknowledged or the acknowledgement deadline passes.
    pub async fn finish(self: &Arc<Self>, port: &dyn StreamPort, code: Option<u16>) -> Result<(), StreamError> {
        self.send(port, Chunk::Close(code)).await?;
        loop {
            let notified = self.notify.notified();
            let deadline = {
                let s = lock(&self.state);
                if let Some(e) = s.failed {
                    return Err(e);
                }
                if s.sender.unacked() == 0 {
                    return Ok(());
                }
                if s.sender.abandoned(now_ms()) {
                    return Err(StreamError::Abandoned);
                }
                s.sender.next_deadline().unwrap_or(0)
            };
            let wait = Duration::from_millis(deadline.saturating_sub(now_ms()).max(1));
            let _ = tokio::time::timeout(wait, notified).await;
        }
    }

    /// Mark failed (connection lost, exchange fenced).
    pub fn fail(&self, error: StreamError) {
        let mut s = lock(&self.state);
        if s.failed.is_none() {
            s.failed = Some(error);
        }
        drop(s);
        self.notify.notify_waiters();
    }
}

/// A `text` or `binary` stream payload from raw bytes (a fragment of a
/// text message need not be UTF-8 on its own).
fn raw_payload(stream: &str, seq: u64, kind: ChunkKind, bytes: &[u8], continues: bool) -> StreamPayload {
    StreamPayload {
        stream: stream.to_string(),
        seq,
        chunk: kind,
        data_b64: Some(b64_encode(bytes)),
        close_code: None,
        continues: continues.then_some(true),
    }
}

/// Releases one received frame. HTTP response feeds distinguish consumption
/// from abandonment; other feeds acknowledge either outcome.
pub struct Ack(Option<Box<dyn FnOnce(bool) + Send>>);

impl Ack {
    pub fn new(f: impl FnOnce() + Send + 'static) -> Self {
        Self::on_release(move |_| f())
    }

    pub(crate) fn on_release(f: impl FnOnce(bool) + Send + 'static) -> Self {
        Self(Some(Box::new(f)))
    }

    fn consumed(mut self) {
        if let Some(f) = self.0.take() {
            f(true);
        }
    }
}

impl Drop for Ack {
    fn drop(&mut self) {
        if let Some(f) = self.0.take() {
            f(false);
        }
    }
}

/// Receiver side of one stream as the application sees it.
pub struct ChunkStream {
    rx: mpsc::Receiver<(Chunk, Ack)>,
    on_drop: Option<Box<dyn FnOnce() + Send + Sync>>,
}

impl Drop for ChunkStream {
    fn drop(&mut self) {
        if let Some(close) = self.on_drop.take() {
            close();
        }
    }
}

impl ChunkStream {
    /// `(sender to feed, stream)`. Capacity covers the window plus a close.
    pub fn channel(window: usize) -> (mpsc::Sender<(Chunk, Ack)>, ChunkStream) {
        let (tx, rx) = mpsc::channel(window + 1);
        (tx, ChunkStream { rx, on_drop: None })
    }

    pub(crate) fn on_drop(&mut self, close: impl FnOnce() + Send + Sync + 'static) {
        self.on_drop = Some(Box::new(close));
    }

    /// Next chunk; acknowledging it to the peer. `None` when the stream ends
    /// without a `close` (connection lost or exchange fenced).
    pub async fn recv(&mut self) -> Option<Chunk> {
        let (chunk, ack) = self.rx.recv().await?;
        ack.consumed();
        Some(chunk)
    }

    /// Next chunk with a deadline.
    pub async fn recv_until(&mut self, deadline: Instant) -> Option<Chunk> {
        tokio::time::timeout_at(deadline, self.recv()).await.ok().flatten()
    }
}

impl std::fmt::Debug for ChunkStream {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ChunkStream")
    }
}

/// Ok `{}` acknowledgement value.
pub fn ack_value() -> WireResult {
    Ok(Value::Object(Default::default()))
}
