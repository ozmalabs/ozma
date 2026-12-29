// SPDX-License-Identifier: AGPL-3.0-only
//! Node access through the core (C7): `nodes.http`, `nodes.credential.open`
//! and `.revoke`, the node gateway and the edge forward.
//!
//! Node tokens never leave the core. Every node request is built from the
//! node's registered host and a named port (`api`, minor 4 `stream`, or the
//! fixed `agent` service on the API port / soft-node fallback 7390), and the
//! core adds the node's current bearer token (or the
//! controller-wide node token) itself, so a rotated token
//! (`node.token_changed`) needs nothing from the callers.
//!
//! * `nodes.http`: inline bodies up to 32 KiB (`body_b64`); with ABI 1.1
//!   streamed rpc (NODES-HTTP-STREAMED) a `streamed: true` request body and,
//!   with `response_stream: true`, the answer `{streamed: true, status,
//!   headers}` followed by the node's body as data frames. Bounded by the
//!   call's deadline (A4.5): a node that has not answered by then is
//!   `uncertain`, an unreachable one `backend_unavailable`. A node body over 32 KiB on a call without
//!   `response_stream` is `resource_exhausted` and nothing is returned.
//! * `nodes.credential.open`: a scoped handle for one node, methods under a
//!   path prefix, until `expires_at_ms`, optionally `max_uses` and bound to
//!   one in-flight request (`for_request`, checked with the host). At most
//!   [`MAX_HANDLES`] live handles per capability. A handle is revoked at
//!   expiry, by `nodes.credential.revoke`, when the node leaves and when the
//!   caller's generation stops serving ([`NodeAccess::sweep`]); open gateway
//!   transfers are cut on revocation.
//! * The gateway: a loopback listener (egress profile `core-node-gateway`,
//!   [`GATEWAY_PROFILE`]) at `gateway_url` = `http://127.0.0.1:<port>/n/<handle>`;
//!   `<gateway_url><node path>` is fetched from the node with the token
//!   added, both bodies streamed.
//! * The edge forward ([`ozma_capability::host::NodeForwarder`]): a
//!   capability answering a request with `ozma-node-forward: <handle>` and
//!   `ozma-node-path` gets the node's answer streamed to the client by the
//!   edge, for a handle opened `for_request` that request. The host renders
//!   it under the route's `forward` policy; a node 401 or 403 is never
//!   relayed (502, A4.5).

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use axum::body::Body;
use axum::extract::{Path, Request, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine;
use bytes::Bytes;
use futures_util::StreamExt;
use ozma_capability::host::{CoreReply, Host, NodeFetch, NodeForwardRequest, NodeForwarder};
use ozma_capability::manifest::Method;
use ozma_capability::session::{Ack, Chunk, ChunkStream};
use ozma_capability::{Fault, FaultError};
use ozma_controller_core::nodes::node_api::node_api_url;
use ozma_controller_core::nodes::{NodeInfo, NodeRegistry};
use serde_json::{json, Map, Value};
use tokio::sync::watch;
use tracing::{info, warn};

/// The egress profile of `network` leases that reach the gateway.
pub const GATEWAY_PROFILE: &str = "core-node-gateway";
/// Live handles per capability.
pub const MAX_HANDLES: usize = 256;
/// Inline body limit of `nodes.http` (and the data frame size).
pub const INLINE: usize = ozma_capability::wire::INLINE_BODY_BYTES;

static GATEWAY_ADDR: OnceLock<SocketAddr> = OnceLock::new();

/// The gateway's address once it listens (lease plans resolve
/// [`GATEWAY_PROFILE`] to it).
pub fn gateway_addr() -> Option<SocketAddr> {
    GATEWAY_ADDR.get().copied()
}

/// Resolves once the handle is revoked (never, if its sender is gone
/// without revoking).
async fn revoked(c: &mut watch::Receiver<bool>) {
    if c.wait_for(|v| *v).await.is_err() {
        std::future::pending::<()>().await;
    }
}

/// Headers a caller may not set on a node request.
const CREDENTIAL_HEADERS: [&str; 3] = ["authorization", "cookie", "proxy-authorization"];
/// Hop-by-hop and framing headers neither direction carries.
const HOP: [&str; 9] = [
    "connection",
    "keep-alive",
    "proxy-connection",
    "transfer-encoding",
    "te",
    "trailer",
    "upgrade",
    "host",
    "content-length",
];

#[derive(Debug, Clone)]
struct Handle {
    capability: String,
    generation: u64,
    node_id: String,
    methods: Vec<String>,
    prefix: String,
    uses_left: Option<u64>,
    for_request: Option<String>,
    expires: Instant,
    revoked: watch::Sender<bool>,
}

impl Handle {
    fn path_allowed(&self, path: &str) -> bool {
        let p = path.split('?').next().unwrap_or("");
        let prefix = self.prefix.trim_end_matches('/');
        prefix.is_empty() || p == prefix || p.starts_with(&format!("{prefix}/"))
    }
}

/// Node HTTP through the core.
pub struct NodeAccess {
    registry: Arc<NodeRegistry>,
    host: Arc<OnceLock<Host>>,
    client: reqwest::Client,
    handles: Mutex<HashMap<String, Handle>>,
    /// This gateway's listener (`gateway_url`).
    addr: OnceLock<SocketAddr>,
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn random_handle() -> String {
    let mut raw = [0u8; 24];
    getrandom::getrandom(&mut raw).expect("OS random source");
    format!("nch_{}", base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(raw))
}

fn bad(m: impl Into<String>) -> FaultError {
    FaultError::new(Fault::InvalidRequest, m)
}

/// Feed a byte stream into a [`ChunkStream`] in frames of at most
/// [`INLINE`] bytes, ending with `close`; stops early when `cut` turns true.
fn chunked(mut body: impl futures_util::Stream<Item = Result<Bytes, reqwest::Error>> + Send + Unpin + 'static, first: Bytes, mut cut: Option<watch::Receiver<bool>>) -> ChunkStream {
    let (tx, stream) = ChunkStream::channel(8);
    tokio::spawn(async move {
        let send = |b: Bytes| {
            let tx = tx.clone();
            async move {
                for part in b.chunks(INLINE) {
                    if tx.send((Chunk::Data(Bytes::copy_from_slice(part)), Ack::new(|| {}))).await.is_err() {
                        return false;
                    }
                }
                true
            }
        };
        if !first.is_empty() && !send(first).await {
            return;
        }
        loop {
            let next = match cut.as_mut() {
                Some(c) => tokio::select! {
                    n = body.next() => n,
                    _ = revoked(c) => {
                        let _ = tx.send((Chunk::Close(Some(ozma_capability::streams::CLOSE_ABORTED)), Ack::new(|| {}))).await;
                        return;
                    }
                },
                None => body.next().await,
            };
            match next {
                Some(Ok(b)) => {
                    if !send(b).await {
                        return;
                    }
                }
                Some(Err(_)) => {
                    let _ = tx.send((Chunk::Close(Some(ozma_capability::streams::CLOSE_ABORTED)), Ack::new(|| {}))).await;
                    return;
                }
                None => {
                    let _ = tx.send((Chunk::Close(None), Ack::new(|| {}))).await;
                    return;
                }
            }
        }
    });
    stream
}

/// A [`ChunkStream`] as a request body.
fn chunk_body(mut body: ChunkStream) -> reqwest::Body {
    let (tx, mut rx) = tokio::sync::mpsc::channel::<Result<Bytes, std::io::Error>>(8);
    tokio::spawn(async move {
        loop {
            let item = match body.recv().await {
                Some(Chunk::Data(b) | Chunk::Binary(b)) => Ok(b),
                Some(Chunk::Text(t)) => Ok(Bytes::from(t.into_bytes())),
                Some(Chunk::Close(None)) | None => return,
                Some(Chunk::Close(Some(_))) => Err(std::io::Error::other("request body aborted")),
            };
            let end = item.is_err();
            if tx.send(item).await.is_err() || end {
                return;
            }
        }
    });
    reqwest::Body::wrap_stream(futures_util::stream::poll_fn(move |cx| rx.poll_recv(cx)))
}


/// The node's body until the handle is revoked (then an error, which
/// aborts the client's transfer).
fn cut_stream(
    mut node: impl futures_util::Stream<Item = Result<Bytes, reqwest::Error>> + Send + Unpin + 'static,
    mut cut: watch::Receiver<bool>,
) -> impl futures_util::Stream<Item = Result<Bytes, std::io::Error>> + Send + 'static {
    let (tx, mut rx) = tokio::sync::mpsc::channel::<Result<Bytes, std::io::Error>>(8);
    tokio::spawn(async move {
        loop {
            tokio::select! {
                n = node.next() => match n {
                    Some(r) => {
                        if tx.send(r.map_err(std::io::Error::other)).await.is_err() {
                            return;
                        }
                    }
                    None => return,
                },
                _ = revoked(&mut cut) => {
                    let _ = tx.send(Err(std::io::Error::other("node credential revoked"))).await;
                    return;
                }
            }
        }
    });
    futures_util::stream::poll_fn(move |cx| rx.poll_recv(cx))
}

fn response_headers(resp: &reqwest::Response) -> Vec<(String, String)> {
    resp.headers()
        .iter()
        .filter(|(n, _)| !HOP.contains(&n.as_str()))
        .filter_map(|(n, v)| Some((n.as_str().to_string(), v.to_str().ok()?.to_string())))
        .collect()
}

impl NodeAccess {
    pub fn new(registry: Arc<NodeRegistry>, host: Arc<OnceLock<Host>>) -> anyhow::Result<Arc<Self>> {
        let client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .no_proxy()
            .build()?;
        Ok(Arc::new(Self {
            registry,
            host,
            client,
            handles: Mutex::new(HashMap::new()),
            addr: OnceLock::new(),
        }))
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<String, Handle>> {
        self.handles.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The node URL of `path` on the selected port.
    fn url(node: &NodeInfo, port: &str, path: &str) -> Result<String, FaultError> {
        let p = match port {
            "stream" => node.stream_port,
            "api" => node.api_port,
            "agent" => node.api_port.or(Some(7390)),
            _ => return Err(bad("port must be api, stream, or agent")),
        }
        .filter(|p| *p != 0);
        if p.is_none() {
            return Err(FaultError::new(Fault::Unavailable, format!("node {} declares no {port} port", node.id)));
        }
        node_api_url(&node.host, p, path).map_err(|e| FaultError::new(Fault::Unavailable, e.body.to_string()))
    }

    fn request(&self, node_id: &str, method: &str, url: &str, timeout: Duration) -> Result<reqwest::RequestBuilder, FaultError> {
        let m = reqwest::Method::from_bytes(method.as_bytes()).map_err(|_| bad("method"))?;
        let mut b = self.client.request(m, url).timeout(timeout);
        let token = if reqwest::Url::parse(url).map_err(|_| bad("node URL"))?.path() == "/activity/apps" {
            Some(self.registry.desktop_api_token(node_id).ok_or_else(|| {
                FaultError::new(Fault::Unavailable, "desktop checks require a per-node credential")
            })?)
        } else {
            self.registry.node_api_token(node_id)
        };
        if let Some(t) = token.filter(|t| !t.is_empty()) {
            b = b.bearer_auth(t);
        }
        Ok(b)
    }

    /// `nodes.http`.
    pub async fn http(&self, args: &Map<String, Value>, body: Option<ChunkStream>, response_stream: bool, timeout_ms: u64) -> Result<CoreReply, FaultError> {
        let s = |k: &str| args.get(k).and_then(Value::as_str).unwrap_or_default().to_string();
        let node_id = s("node_id");
        let method = s("method");
        let path = s("path");
        let port = args.get("port").and_then(Value::as_str).unwrap_or("api").to_string();
        if body.is_some() && args.contains_key("body_b64") {
            return Err(bad("both body_b64 and a streamed body"));
        }
        let mut headers = Vec::new();
        for h in args.get("headers").and_then(Value::as_array).into_iter().flatten() {
            let n = h[0].as_str().unwrap_or_default().to_ascii_lowercase();
            if CREDENTIAL_HEADERS.contains(&n.as_str()) {
                return Err(bad(format!("{n} may not be sent to a node")));
            }
            if !HOP.contains(&n.as_str()) {
                headers.push((n, h[1].as_str().unwrap_or_default().to_string()));
            }
        }
        let node = self.registry.get(&node_id).ok_or_else(|| FaultError::new(Fault::NotFound, format!("no node {node_id}")))?;
        let url = Self::url(&node, &port, &path)?;
        // The call's deadline ends the call (the host answers `uncertain`:
        // the node may have acted); the node request's own timeout is a
        // backstop just past it.
        let mut b = self.request(&node_id, &method, &url, Duration::from_millis(timeout_ms.max(1) + 1000))?;
        for (n, v) in &headers {
            b = b.header(n.as_str(), v.as_str());
        }
        if let Some(body) = body {
            if let Some(n) = args.get("content_length").and_then(Value::as_u64) {
                b = b.header("content-length", n.to_string());
            }
            b = b.body(chunk_body(body));
        } else if let Some(b64) = args.get("body_b64").and_then(Value::as_str) {
            let bytes = B64.decode(b64).map_err(|_| bad("body_b64 is not base64"))?;
            b = b.body(bytes);
        }
        let resp = b.send().await.map_err(|e| FaultError::new(Fault::BackendUnavailable, format!("node {node_id} unreachable: {e}")))?;
        let status = resp.status().as_u16();
        let hdrs = response_headers(&resp);
        let headers_json: Vec<Value> = hdrs.iter().map(|(n, v)| json!([n, v])).collect();
        if response_stream {
            let result = json!({"streamed": true, "status": status, "headers": headers_json});
            return Ok(CoreReply::Streamed {
                result,
                body: chunked(resp.bytes_stream(), Bytes::new(), None),
            });
        }
        let mut stream = resp.bytes_stream();
        let mut buf = Vec::new();
        while let Some(chunk) = stream.next().await {
            let chunk = chunk.map_err(|e| FaultError::new(Fault::BackendUnavailable, format!("node {node_id}: {e}")))?;
            buf.extend_from_slice(&chunk);
            if buf.len() > INLINE {
                return Err(FaultError::new(Fault::ResourceExhausted, "node body over 32 KiB; call with response_stream"));
            }
        }
        Ok(CoreReply::Value(json!({"status": status, "headers": headers_json, "body_b64": B64.encode(&buf)})))
    }

    /// `nodes.credential.open`.
    pub fn open(&self, capability: &str, generation: u64, args: &Map<String, Value>) -> Result<Value, FaultError> {
        let s = |k: &str| args.get(k).and_then(Value::as_str).unwrap_or_default().to_string();
        let node_id = s("node_id");
        if self.registry.get(&node_id).is_none() {
            return Err(FaultError::new(Fault::NotFound, format!("no node {node_id}")));
        }
        let ttl = args.get("ttl_ms").and_then(Value::as_u64).unwrap_or(0);
        let methods: Vec<String> = args
            .get("methods")
            .and_then(Value::as_array)
            .map(|a| a.iter().filter_map(|m| m.as_str().map(str::to_string)).collect())
            .unwrap_or_default();
        let prefix = s("path_prefix");
        if prefix.split('/').any(|seg| seg == ".." || seg == ".") {
            return Err(bad("path_prefix may not contain dot segments"));
        }
        let for_request = args.get("for_request").and_then(Value::as_str).map(str::to_string);
        if let Some(r) = &for_request {
            let in_flight = self.host.get().is_some_and(|h| h.request_in_flight(capability, generation, r));
            if !in_flight {
                return Err(FaultError::new(Fault::Denied, "for_request is not a request in flight to the caller"));
            }
        }
        let addr = *self.addr.get().ok_or_else(|| FaultError::new(Fault::Unavailable, "the node gateway is not listening"))?;
        self.sweep();
        let mut handles = self.lock();
        if handles.values().filter(|h| h.capability == capability).count() >= MAX_HANDLES {
            return Err(FaultError::new(Fault::ResourceExhausted, format!("{MAX_HANDLES} live node-credential handles")));
        }
        let id = random_handle();
        let expires_at_ms = now_ms() + ttl;
        let (revoked, _) = watch::channel(false);
        handles.insert(
            id.clone(),
            Handle {
                capability: capability.to_string(),
                generation,
                node_id: node_id.clone(),
                methods,
                prefix,
                uses_left: args.get("max_uses").and_then(Value::as_u64),
                for_request,
                expires: Instant::now() + Duration::from_millis(ttl),
                revoked,
            },
        );
        info!(target: "ozma_controller::audit", capability, generation, node_id = %node_id, purpose = %s("purpose"), "node credential opened");
        Ok(json!({"handle": id, "gateway_url": format!("http://{addr}/n/{id}"), "expires_at_ms": expires_at_ms}))
    }

    /// `nodes.credential.revoke`: idempotent; a foreign handle is `false`.
    pub fn revoke(&self, capability: &str, args: &Map<String, Value>) -> Value {
        let id = args.get("handle").and_then(Value::as_str).unwrap_or_default();
        let mut handles = self.lock();
        let mine = handles.get(id).is_some_and(|h| h.capability == capability);
        if mine {
            if let Some(h) = handles.remove(id) {
                let _ = h.revoked.send(true);
            }
        }
        json!({"revoked": mine})
    }

    /// Revoke expired handles, handles of nodes that left and handles of
    /// generations that no longer serve. Returns how many went.
    pub fn sweep(&self) -> usize {
        let host = self.host.get().cloned();
        let now = Instant::now();
        let mut handles = self.lock();
        let before = handles.len();
        handles.retain(|_, h| {
            let keep = now < h.expires
                && self.registry.get(&h.node_id).is_some()
                && host.as_ref().is_none_or(|host| host.serving_manifest(&h.capability, h.generation).is_some());
            if !keep {
                let _ = h.revoked.send(true);
            }
            keep
        });
        before - handles.len()
    }

    /// Use a handle once for `method path`, optionally for one request.
    fn use_handle(&self, id: &str, method: &str, path: &str, request: Option<(&str, u64, &str)>) -> Option<Handle> {
        self.sweep();
        let mut handles = self.lock();
        let h = handles.get_mut(id)?;
        if !h.methods.iter().any(|m| m == method) || !h.path_allowed(path) {
            return None;
        }
        if let Some((cap, generation, request_id)) = request {
            if h.capability != cap || h.generation != generation || h.for_request.as_deref() != Some(request_id) {
                return None;
            }
        }
        match &mut h.uses_left {
            Some(0) => return None,
            Some(n) => *n -= 1,
            None => {}
        }
        Some(h.clone())
    }

    /// Live handles (tests and status).
    pub fn live(&self) -> usize {
        self.lock().len()
    }

    /// Fetch a node path for a handle, streaming the answer.
    async fn fetch(&self, h: &Handle, method: &str, path: &str, headers: Vec<(String, String)>, body: Option<reqwest::Body>) -> Result<(u16, Vec<(String, String)>, reqwest::Response), StatusCode> {
        let node = self.registry.get(&h.node_id).ok_or(StatusCode::BAD_GATEWAY)?;
        let url = Self::url(&node, "api", path).map_err(|_| StatusCode::BAD_GATEWAY)?;
        let remaining = h.expires.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(StatusCode::FORBIDDEN);
        }
        let mut b = self.request(&h.node_id, method, &url, remaining).map_err(|_| StatusCode::BAD_REQUEST)?;
        for (n, v) in headers {
            b = b.header(n, v);
        }
        if let Some(body) = body {
            b = b.body(body);
        }
        let resp = b.send().await.map_err(|e| {
            warn!(node_id = %h.node_id, %e, "node gateway: node unreachable");
            StatusCode::BAD_GATEWAY
        })?;
        let status = resp.status().as_u16();
        Ok((status, response_headers(&resp), resp))
    }

    /// Start the gateway on loopback (port 0: any free port).
    pub async fn serve_gateway(self: &Arc<Self>, port: u16) -> anyhow::Result<SocketAddr> {
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", port)).await?;
        let addr = listener.local_addr()?;
        let _ = self.addr.set(addr);
        let _ = GATEWAY_ADDR.set(addr);
        let app = axum::Router::new()
            .route("/n/:handle", axum::routing::any(gateway))
            .route("/n/:handle/*rest", axum::routing::any(gateway))
            .with_state(self.clone());
        tokio::spawn(async move {
            if let Err(e) = axum::serve(listener, app).await {
                warn!(%e, "node gateway stopped");
            }
        });
        let me = self.clone();
        tokio::spawn(async move {
            let mut tick = tokio::time::interval(Duration::from_secs(1));
            loop {
                tick.tick().await;
                me.sweep();
            }
        });
        info!(%addr, profile = GATEWAY_PROFILE, "node gateway listening");
        Ok(addr)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn node(api_port: Option<i64>, stream_port: Option<i64>) -> NodeInfo {
        serde_json::from_value(json!({
            "id": "node-1",
            "host": "192.0.2.10",
            "port": 7331,
            "role": "compute",
            "hw": "soft",
            "fw_version": "1.0",
            "proto_version": 1,
            "api_port": api_port,
            "stream_port": stream_port
        })).unwrap()
    }

    #[test]
    fn agent_port_uses_declared_api_then_softnode_default() {
        let declared = node(Some(7381), None);
        assert_eq!(
            NodeAccess::url(&declared, "agent", "/ui/hints").unwrap(),
            "http://192.0.2.10:7381/ui/hints"
        );
        let fallback = node(None, None);
        assert_eq!(
            NodeAccess::url(&fallback, "agent", "/ui/hints").unwrap(),
            "http://192.0.2.10:7390/ui/hints"
        );
        assert!(NodeAccess::url(&fallback, "arbitrary", "/ui/hints").is_err());
    }
}

async fn gateway(State(access): State<Arc<NodeAccess>>, Path(params): Path<HashMap<String, String>>, req: Request) -> Response {
    let handle = params.get("handle").cloned().unwrap_or_default();
    let rest = params.get("rest").cloned().unwrap_or_default();
    let mut path = format!("/{rest}");
    if let Some(q) = req.uri().query() {
        path.push('?');
        path.push_str(q);
    }
    let method = req.method().as_str().to_string();
    let Some(h) = access.use_handle(&handle, &method, &path, None) else {
        return (StatusCode::FORBIDDEN, "invalid node credential").into_response();
    };
    let headers: Vec<(String, String)> = req
        .headers()
        .iter()
        .filter(|(n, _)| !HOP.contains(&n.as_str()) && !CREDENTIAL_HEADERS.contains(&n.as_str()))
        .filter_map(|(n, v)| Some((n.as_str().to_string(), v.to_str().ok()?.to_string())))
        .collect();
    let has_body = !matches!(method.as_str(), "GET" | "HEAD");
    let body = has_body.then(|| reqwest::Body::wrap_stream(req.into_body().into_data_stream()));
    match access.fetch(&h, &method, &path, headers, body).await {
        Ok((status, headers, resp)) => {
            let stream = cut_stream(resp.bytes_stream(), h.revoked.subscribe());
            let mut r = Response::new(Body::from_stream(stream));
            *r.status_mut() = StatusCode::from_u16(status).unwrap_or(StatusCode::BAD_GATEWAY);
            for (n, v) in headers {
                if let (Ok(n), Ok(v)) = (axum::http::HeaderName::try_from(n), axum::http::HeaderValue::try_from(v)) {
                    r.headers_mut().append(n, v);
                }
            }
            r
        }
        Err(status) => (status, "node unavailable").into_response(),
    }
}

/// The node's body as the host's edge-forward feed, cut (an error item)
/// when the handle is revoked.
fn forward_feed(
    mut node: impl futures_util::Stream<Item = Result<Bytes, reqwest::Error>> + Send + Unpin + 'static,
    mut cut: watch::Receiver<bool>,
) -> tokio::sync::mpsc::Receiver<Result<Bytes, ()>> {
    let (tx, rx) = tokio::sync::mpsc::channel::<Result<Bytes, ()>>(8);
    tokio::spawn(async move {
        loop {
            tokio::select! {
                n = node.next() => match n {
                    Some(r) => {
                        let end = r.is_err();
                        if tx.send(r.map_err(|_| ())).await.is_err() || end {
                            return;
                        }
                    }
                    None => return,
                },
                _ = revoked(&mut cut) => {
                    let _ = tx.send(Err(())).await;
                    return;
                }
            }
        }
    });
    rx
}

/// The edge forward (ABI 1.2, B1.2's `NodeForwarder`): the host renders
/// the node's answer under the route's `forward` policy (a node 401/403 is
/// always 502, A4.5); this fetches it with a handle opened `for_request`
/// the answered request, by the capability and generation that opened it.
#[async_trait]
impl NodeForwarder for NodeAccess {
    async fn fetch(&self, r: NodeForwardRequest) -> NodeFetch {
        let method = r.method.as_str();
        if !r.path.starts_with('/') {
            warn!(capability = %r.capability, request_id = %r.request_id, "edge forward with a relative node path");
            return NodeFetch::Unreachable;
        }
        let Some(h) = self.use_handle(&r.handle, method, &r.path, Some((&r.capability, r.generation, &r.request_id))) else {
            warn!(capability = %r.capability, request_id = %r.request_id, "edge forward with an invalid node credential");
            return NodeFetch::Unreachable;
        };
        let headers = r
            .headers
            .into_iter()
            .filter(|(n, _)| {
                let n = n.to_ascii_lowercase();
                !HOP.contains(&n.as_str()) && !CREDENTIAL_HEADERS.contains(&n.as_str())
            })
            .collect();
        match self.fetch(&h, method, &r.path, headers, None).await {
            Ok((status, headers, resp)) => {
                let body = if method == "HEAD" {
                    tokio::sync::mpsc::channel(1).1
                } else {
                    forward_feed(resp.bytes_stream(), h.revoked.subscribe())
                };
                NodeFetch::Response { status, headers, body }
            }
            Err(_) => NodeFetch::Unreachable,
        }
    }
}

/// Method name for the node request of an edge forward.
pub fn method_name(m: Method) -> &'static str {
    m.as_str()
}
