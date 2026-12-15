// SPDX-License-Identifier: AGPL-3.0-only
//! Axum edge adapter: turns an HTTP or WebSocket request into a capability
//! dispatch and maps the outcome back, faults through [`http_status`] only.
//!
//! Authentication is not done here (core C1): an [`Authenticator`] (or an
//! [`AsyncAuthenticator`], which may wait) supplies the principal and
//! granted scopes. The edge answers 401 for a route that
//! needs authentication when there is none, 404 for no route, 405 for a
//! method no matching route lists and 413 for a declared `content-length`
//! over `max_body_bytes`, all before dispatch. The raw, still
//! percent-encoded path is forwarded; `authorization`, `cookie` and
//! `proxy-authorization` are removed by the host. Bodies up to 32 KiB go
//! inline, larger or unsized ones are streamed. A client may set
//! `idempotency-key` (request-ID syntax) to retry a write and get the
//! receipt's result.

use std::sync::Arc;

use axum::body::Body;
use axum::extract::ws::{Message, WebSocket as AxumWebSocket, WebSocketUpgrade};
use axum::extract::{FromRequestParts, Request};
use axum::http::{HeaderName, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use bytes::Bytes;
use futures_util::{SinkExt, StreamExt};
use tokio::sync::mpsc;

use crate::capability::WsMessage;
use crate::fault::{error_body, http_status, Fault};
use crate::host::{Authenticated, CallBody, Host, HttpCall, HttpOutcome, ReplyBody, WsPipe};
use crate::manifest::Method;
use crate::session::Chunk;
use crate::wire::INLINE_BODY_BYTES;

/// Supplies the authenticated principal and granted scopes for a request,
/// or `None` when it carries no valid credentials.
pub trait Authenticator: Send + Sync + 'static {
    fn authenticate(&self, parts: &axum::http::request::Parts) -> Option<Authenticated>;
}

/// An authenticator that may wait (revocation lists, token introspection,
/// a session store). Every [`Authenticator`] is one, through [`Blocking`].
#[async_trait::async_trait]
pub trait AsyncAuthenticator: Send + Sync + 'static {
    async fn authenticate(&self, parts: &axum::http::request::Parts) -> Option<Authenticated>;
}

/// A synchronous [`Authenticator`] used where an [`AsyncAuthenticator`] is
/// expected.
pub struct Blocking(pub Arc<dyn Authenticator>);

#[async_trait::async_trait]
impl AsyncAuthenticator for Blocking {
    async fn authenticate(&self, parts: &axum::http::request::Parts) -> Option<Authenticated> {
        self.0.authenticate(parts)
    }
}

/// No credentials are ever valid (only `auth: none` routes work).
#[derive(Debug, Default)]
pub struct Anonymous;

impl Authenticator for Anonymous {
    fn authenticate(&self, _: &axum::http::request::Parts) -> Option<Authenticated> {
        None
    }
}

/// The edge: host plus authenticator, and an optional router for the core's
/// own reserved routes.
#[derive(Clone)]
pub struct Edge {
    pub host: Host,
    pub auth: Arc<dyn AsyncAuthenticator>,
    pub core: Option<axum::Router>,
}

impl Edge {
    pub fn new(host: Host, auth: Arc<dyn Authenticator>) -> Self {
        Self::with_async_auth(host, Arc::new(Blocking(auth)))
    }

    /// An edge whose authenticator may wait.
    pub fn with_async_auth(host: Host, auth: Arc<dyn AsyncAuthenticator>) -> Self {
        Self {
            host,
            auth,
            core: None,
        }
    }

    /// Serve the core's reserved routes with this router.
    pub fn with_core(mut self, core: axum::Router) -> Self {
        self.core = Some(core);
        self
    }

    /// An axum router that sends every request through [`Edge::dispatch`].
    pub fn router(self) -> axum::Router {
        axum::Router::new().fallback(move |req: Request| {
            let edge = self.clone();
            async move { edge.dispatch(req).await }
        })
    }

    /// Dispatch one request.
    pub async fn dispatch(&self, req: Request) -> Response {
        let Some(method) = Method::parse(req.method().as_str()) else {
            return status(StatusCode::METHOD_NOT_ALLOWED, "method_not_allowed");
        };
        let path = req.uri().path().to_string();
        let query = req.uri().query().unwrap_or("").to_string();
        if self.host.is_core_route(method, &path) {
            return match &self.core {
                Some(core) => {
                    use tower::ServiceExt;
                    match core.clone().oneshot(req).await {
                        Ok(r) => r,
                        Err(e) => match e {},
                    }
                }
                None => status(StatusCode::NOT_FOUND, "not_found"),
            };
        }
        let (mut parts, body) = req.into_parts();
        let auth = self.auth.authenticate(&parts).await;
        let headers: Vec<(String, String)> = parts
            .headers
            .iter()
            .filter_map(|(n, v)| Some((n.as_str().to_ascii_lowercase(), v.to_str().ok()?.to_string())))
            .collect();
        let content_length = parts
            .headers
            .get(axum::http::header::CONTENT_LENGTH)
            .and_then(|v| v.to_str().ok()?.parse::<u64>().ok());
        let request_id = parts
            .headers
            .get("idempotency-key")
            .and_then(|v| v.to_str().ok())
            .filter(|k| crate::naming::valid_request_id(k))
            .map(str::to_string);
        let upgrade = if parts
            .headers
            .get(axum::http::header::UPGRADE)
            .is_some_and(|v| v.as_bytes().eq_ignore_ascii_case(b"websocket"))
        {
            WebSocketUpgrade::from_request_parts(&mut parts, &()).await.ok()
        } else {
            None
        };
        let call_body = match content_length {
            Some(0) => CallBody::Empty,
            None if matches!(method, Method::Get | Method::Head | Method::Options) => CallBody::Empty,
            Some(n) if n as usize <= INLINE_BODY_BYTES => {
                match axum::body::to_bytes(body, INLINE_BODY_BYTES).await {
                    Ok(b) => CallBody::Bytes(b),
                    Err(_) => return status(StatusCode::BAD_REQUEST, "invalid_request"),
                }
            }
            _ => CallBody::Stream(stream_body(body)),
        };
        let outcome = self
            .host
            .http(HttpCall {
                method,
                path,
                query,
                headers,
                body: call_body,
                content_length,
                auth,
                request_id,
                upgrade: upgrade.is_some(),
                client_cert: None,
            })
            .await;
        match outcome {
            HttpOutcome::Response {
                status: code,
                headers,
                body,
            } => response(code, headers, body),
            HttpOutcome::WebSocket(pipe) => match upgrade {
                Some(ws) => accept_websocket(ws, pipe),
                None => fault(Fault::BackendUnavailable),
            },
            HttpOutcome::Core { .. } | HttpOutcome::NotFound => status(StatusCode::NOT_FOUND, "not_found"),
            HttpOutcome::MethodNotAllowed => status(StatusCode::METHOD_NOT_ALLOWED, "method_not_allowed"),
            HttpOutcome::Unauthenticated => status(StatusCode::UNAUTHORIZED, "unauthenticated"),
            HttpOutcome::PayloadTooLarge => status(StatusCode::PAYLOAD_TOO_LARGE, "request body too large"),
            HttpOutcome::BadRequest => status(StatusCode::BAD_REQUEST, "invalid_request"),
            HttpOutcome::Fault(f) => fault(f),
            HttpOutcome::Coded(f, code) => coded_fault(f, &code),
        }
    }
}

/// The edge's error profile (core-local `error_profile`, revision 4).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ErrorProfile {
    /// The bodies of the contract's Faults section and the scope hierarchy.
    A4,
    /// What legacy clients see: the legacy controller's 401, 403, 404 and
    /// 405 bodies and its scope rule (admin implies every scope, otherwise
    /// exact membership).
    Legacy,
}

/// The edge's scope rule under a profile. The legacy rule never allows
/// more than the hierarchy, so the capability's recheck never refuses what
/// the edge let through.
pub fn edge_scope_allows(profile: ErrorProfile, granted: &[crate::scopes::Scope], required: crate::scopes::Scope) -> bool {
    use crate::scopes::Scope;
    match profile {
        ErrorProfile::A4 => crate::scopes::ScopeRule::Hierarchy.satisfies(granted, required),
        ErrorProfile::Legacy => granted.contains(&Scope::Admin) || granted.contains(&required),
    }
}

/// The body of an error the edge answers itself, before dispatch or from a
/// fault.
pub fn edge_error_body(profile: ErrorProfile, status: u16, scope: Option<crate::scopes::Scope>) -> serde_json::Value {
    use serde_json::json;
    if profile == ErrorProfile::Legacy {
        match (status, scope) {
            (401, _) => return json!({"error": "Authentication required", "auth_enabled": true}),
            (403, Some(s)) => {
                return json!({"detail": {"code": "insufficient_scope", "message": format!("Scope '{}' required", s.as_str())}})
            }
            (404, _) => return json!({"detail": "Not Found"}),
            (405, _) => return json!({"detail": "Method Not Allowed"}),
            _ => {}
        }
    }
    let detail = match status {
        400 => "invalid_request",
        401 => "unauthenticated",
        403 => "denied",
        404 => "not_found",
        405 => "method_not_allowed",
        409 => "conflict",
        413 => "body_too_large",
        429 => "resource_exhausted",
        501 => "unsupported",
        502 => "backend_unavailable",
        503 => "unavailable",
        _ => "uncertain",
    };
    json!({ "detail": detail })
}

fn status(code: StatusCode, detail: &str) -> Response {
    (code, axum::Json(serde_json::json!({ "detail": detail }))).into_response()
}

/// The one fault → HTTP mapping, applied at the edge.
pub fn fault(f: Fault) -> Response {
    let code = StatusCode::from_u16(http_status(f)).unwrap_or(StatusCode::BAD_GATEWAY);
    (code, axum::Json(error_body(f))).into_response()
}

/// A fault with its ABI 1.3 code: `{"detail": "<fault>", "code": "<code>"}`.
pub fn coded_fault(f: Fault, code: &str) -> Response {
    let status = StatusCode::from_u16(http_status(f)).unwrap_or(StatusCode::BAD_GATEWAY);
    let mut body = error_body(f);
    body["code"] = serde_json::Value::String(code.to_string());
    (status, axum::Json(body)).into_response()
}

/// `(status, body)` the edge answers for a fault result under a profile:
/// the profile's body for the status, with a fault code (ABI 1.3) added as
/// a top-level `"code"` member under either profile.
pub fn edge_fault(profile: ErrorProfile, fault: &crate::wire::WireFault, scope: Option<crate::scopes::Scope>) -> (u16, serde_json::Value) {
    let status = http_status(fault.fault);
    let mut body = edge_error_body(profile, status, scope);
    if let (Some(code), Some(map)) = (&fault.code, body.as_object_mut()) {
        map.insert("code".into(), serde_json::Value::String(code.clone()));
    }
    (status, body)
}

fn stream_body(body: Body) -> mpsc::Receiver<Result<Bytes, ()>> {
    let (tx, rx) = mpsc::channel(4);
    crate::spawn_named("ozma-capability-edge-body", async move {
        let mut stream = body.into_data_stream();
        while let Some(chunk) = stream.next().await {
            let item = chunk.map_err(|_| ());
            let failed = item.is_err();
            if tx.send(item).await.is_err() || failed {
                return;
            }
        }
    });
    rx
}

fn response(code: u16, headers: Vec<(String, String)>, body: ReplyBody) -> Response {
    let body = match body {
        ReplyBody::Bytes(b) => Body::from(b),
        ReplyBody::Stream(mut chunks) => {
            let stream = async_stream(move |tx: mpsc::Sender<Result<Bytes, std::io::Error>>| async move {
                loop {
                    match chunks.recv().await {
                        Some(Chunk::Data(b)) => {
                            if tx.send(Ok(b)).await.is_err() {
                                return;
                            }
                        }
                        Some(Chunk::Close(None)) => return,
                        _ => {
                            // Aborted or abandoned: abort the client response.
                            let _ = tx.send(Err(std::io::Error::other("response aborted"))).await;
                            return;
                        }
                    }
                }
            });
            Body::from_stream(stream)
        }
    };
    let mut response = Response::new(body);
    *response.status_mut() = StatusCode::from_u16(code).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    for (n, v) in headers {
        if let (Ok(n), Ok(v)) = (HeaderName::try_from(n), HeaderValue::try_from(v)) {
            response.headers_mut().append(n, v);
        }
    }
    response
}

/// A stream fed by a producer task.
fn async_stream<F, Fut>(produce: F) -> tokio_stream_shim::ReceiverStream<Result<Bytes, std::io::Error>>
where
    F: FnOnce(mpsc::Sender<Result<Bytes, std::io::Error>>) -> Fut,
    Fut: std::future::Future<Output = ()> + Send + 'static,
{
    let (tx, rx) = mpsc::channel(4);
    crate::spawn_named("ozma-capability-edge-response", produce(tx));
    tokio_stream_shim::ReceiverStream(rx)
}

mod tokio_stream_shim {
    use std::pin::Pin;
    use std::task::{Context, Poll};

    /// `futures::Stream` over an mpsc receiver.
    pub struct ReceiverStream<T>(pub tokio::sync::mpsc::Receiver<T>);

    impl<T> futures_util::Stream for ReceiverStream<T> {
        type Item = T;
        fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<T>> {
            self.0.poll_recv(cx)
        }
    }
}

fn accept_websocket(ws: WebSocketUpgrade, pipe: WsPipe) -> Response {
    let protocol = pipe
        .headers
        .iter()
        .find(|(n, _)| n == "sec-websocket-protocol")
        .map(|(_, v)| v.clone());
    let extra: Vec<(String, String)> = pipe
        .headers
        .iter()
        .filter(|(n, _)| n != "sec-websocket-protocol")
        .cloned()
        .collect();
    let ws = match protocol {
        Some(p) => ws.protocols([p]),
        None => ws,
    };
    let mut response = ws.on_upgrade(move |socket| bridge(socket, pipe));
    for (n, v) in extra {
        if let (Ok(n), Ok(v)) = (HeaderName::try_from(n), HeaderValue::try_from(v)) {
            response.headers_mut().append(n, v);
        }
    }
    response
}

async fn bridge(socket: AxumWebSocket, pipe: WsPipe) {
    let (mut sink, mut source) = socket.split();
    let WsPipe {
        to_capability,
        mut from_capability,
        max_message_bytes,
        ..
    } = pipe;
    let fits = move |n: usize| n as u64 <= max_message_bytes;
    let inbound = crate::spawn_named("ozma-capability-edge-ws-in", async move {
        while let Some(Ok(message)) = source.next().await {
            let m = match message {
                Message::Text(t) if fits(t.len()) => WsMessage::Text(t),
                Message::Binary(b) if fits(b.len()) => WsMessage::Binary(Bytes::from(b)),
                Message::Text(_) | Message::Binary(_) => {
                    let _ = to_capability.send(WsMessage::Close(Some(crate::streams::CLOSE_TOO_BIG))).await;
                    return;
                }
                Message::Close(frame) => {
                    let _ = to_capability.send(WsMessage::Close(frame.map(|f| f.code))).await;
                    return;
                }
                // The edge answers ping and pong itself.
                Message::Ping(_) | Message::Pong(_) => continue,
            };
            if to_capability.send(m).await.is_err() {
                return;
            }
        }
        let _ = to_capability.send(WsMessage::Close(Some(1001))).await;
    });
    loop {
        let m = match from_capability.recv().await {
            Some(Chunk::Text(t)) => Message::Text(t),
            Some(Chunk::Binary(b)) | Some(Chunk::Data(b)) => Message::Binary(b.to_vec()),
            Some(Chunk::Close(code)) => {
                let _ = sink
                    .send(Message::Close(Some(axum::extract::ws::CloseFrame {
                        code: code.unwrap_or(1000),
                        reason: "".into(),
                    })))
                    .await;
                break;
            }
            None => {
                let _ = sink
                    .send(Message::Close(Some(axum::extract::ws::CloseFrame {
                        code: crate::streams::CLOSE_ABORTED,
                        reason: "".into(),
                    })))
                    .await;
                break;
            }
        };
        if sink.send(m).await.is_err() {
            break;
        }
    }
    inbound.abort();
}
