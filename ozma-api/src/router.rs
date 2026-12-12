// SPDX-License-Identifier: AGPL-3.0-only
//! Axum routes for the native node API. Adapters (Hestia, Moonlight,
//! controller compatibility) can reuse the same backend.

use std::collections::BTreeSet;
use std::sync::Arc;

use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{ConnectInfo, FromRequest, Path as AxumPath, Request, State};
use axum::http::{header, HeaderMap};
use axum::middleware::{self, Next};
use axum::response::Html;
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post};
use axum::{Json, Router};
use ozma_protocol::scene::SceneCommit;
use ozma_protocol::{
    ApiError, DiagnosticReport, DisplayId, DisplayMode, DisplayTopology, DpmsState, EndReason,
    NodeCapabilities, NodeId, RuntimeMetrics, Session, SessionEvent, SessionId, SessionOffer,
    SessionSpec, VirtualDisplaySpec,
};
use serde::{Deserialize, Serialize};

use crate::error::ApiFailure;
use crate::state::{
    BrowserSceneSink, CaptureReport, ClientCaptureSink, NodeBackend, SceneSinkError,
};

type Backend = Arc<dyn NodeBackend>;
type ApiResult<T> = Result<Json<T>, ApiFailure>;

#[derive(Clone, Debug)]
pub struct AuthenticatedPrincipal {
    pub id: String,
    pub grants: BTreeSet<String>,
}
#[derive(Clone, Debug)]
pub struct PrincipalCredential {
    pub id: String,
    pub token: String,
    pub grants: BTreeSet<String>,
}

/// Largest browser scene message accepted before the socket is closed. Resource
/// payloads also have a protocol-level resource limit enforced by the sink.
const MAX_BROWSER_SCENE_MESSAGE_BYTES: usize = 4 * 1024 * 1024;

/// Give malformed messages a few chances to be corrected before treating a
/// stream as protocol abuse.
const MAX_BROWSER_SCENE_ERRORS: usize = 32;

#[derive(Clone)]
struct BrowserSceneState {
    sink: Option<Arc<dyn BrowserSceneSink>>,
}

#[derive(Clone)]
struct CaptureState {
    backend: Backend,
    sink: Option<Arc<dyn ClientCaptureSink>>,
}

/// HTTP header carrying the `major.minor` protocol version.
///
/// Node API responses always set it; clients may send it so the node can log
/// and validate which contract they speak.
pub const PROTOCOL_HEADER: &str = "x-ozma-protocol";

/// Build the native API router with an optional static bearer token.
///
/// Health, capabilities, and Hestia capability discovery stay readable so a
/// controller or client can identify the node before it has credentials.
pub fn router_with_token(backend: Backend, token: Option<String>) -> Router {
    router_with_token_and_scene(backend, None, token)
}

/// Build the native API router with an optional live browser scene sink.
pub fn router_with_scene(backend: Backend, sink: Option<Arc<dyn BrowserSceneSink>>) -> Router {
    router_with_sinks(backend, sink, None, None)
}

/// Build the native API router with optional browser scene and capture sinks
/// plus an optional static bearer token.
pub fn router_with_sinks(
    backend: Backend,
    scene_sink: Option<Arc<dyn BrowserSceneSink>>,
    capture_sink: Option<Arc<dyn ClientCaptureSink>>,
    token: Option<String>,
) -> Router {
    router_with_sinks_and_extra(backend, scene_sink, capture_sink, token, None)
}

/// Build the native API router with optional browser scene and capture sinks,
/// an optional static bearer token, and an optional extra router.
///
/// `extra` is merged **before** the bearer-token middleware, so compatibility
/// endpoints mounted there (for example `/api/v1/connection`) are covered by
/// the same guard as the native API. The extra router must have its state
/// erased (`Router<()>`), which `Router::with_state` produces for concrete
/// application state.
pub fn router_with_sinks_and_extra(
    backend: Backend,
    scene_sink: Option<Arc<dyn BrowserSceneSink>>,
    capture_sink: Option<Arc<dyn ClientCaptureSink>>,
    token: Option<String>,
    extra: Option<Router>,
) -> Router {
    let principals = token.filter(|t| !t.is_empty()).map(|token| {
        vec![PrincipalCredential {
            id: "legacy".into(),
            token,
            grants: BTreeSet::from(["*".into()]),
        }]
    });
    router_with_principals_and_extra(backend, scene_sink, capture_sink, principals, extra)
}

pub fn router_with_principals_and_extra(
    backend: Backend,
    scene_sink: Option<Arc<dyn BrowserSceneSink>>,
    capture_sink: Option<Arc<dyn ClientCaptureSink>>,
    principals: Option<Vec<PrincipalCredential>>,
    extra: Option<Router>,
) -> Router {
    let scene = Router::new()
        .route("/api/v1/browser/scene/ws", get(browser_scene_ws))
        .with_state(BrowserSceneState { sink: scene_sink });

    let capture = Router::new()
        .route("/api/v1/sessions/:id/capture", get(capture_report))
        .route(
            "/api/v1/sessions/:id/capture/frame.ppm",
            get(capture_frame_ppm),
        )
        .with_state(CaptureState {
            backend: backend.clone(),
            sink: capture_sink,
        });

    let api = Router::new()
        .route("/api/v1/health", get(health))
        .route("/health", get(health))
        .route("/api/v1/node", get(node))
        .route("/api/v1/capabilities", get(capabilities))
        .route("/api/hestia/v1", get(hestia_capabilities))
        .route("/api/hestia/v1/capabilities", get(hestia_capabilities))
        .route("/api/v1/diagnostics", get(diagnostics))
        .route("/api/v1/diagnostics/report", get(diagnostics_report))
        .route("/api/v1/metrics", get(metrics_json))
        .route("/api/v1/transport", get(transport_info))
        .route("/metrics", get(metrics_text))
        .route("/api/v1/sessions", get(list_sessions).post(create_session))
        .route(
            "/api/v1/sessions/setup",
            get(setup_binding).post(create_setup_session),
        )
        .route(
            "/api/v1/sessions/:id",
            get(get_session).delete(delete_session),
        )
        .route("/api/v1/sessions/:id/start", post(start_session))
        .route("/api/v1/sessions/:id/stop", post(stop_session))
        .route("/api/v1/sessions/:id/approve", post(approve_session))
        .route("/api/v1/sessions/:id/deny", post(deny_session))
        .route("/api/v1/local/consent", get(local_consent_page))
        .route("/api/v1/local/consent/pending", get(local_pending_consent))
        .route(
            "/api/v1/local/consent/:id/approve",
            post(local_approve_session),
        )
        .route("/api/v1/local/consent/:id/deny", post(local_deny_session))
        .route(
            "/api/v1/local/consent/:id/handoff",
            post(local_handoff_setup_input),
        )
        .route("/api/v1/sessions/:id/resume", post(resume_session))
        .route("/api/v1/sessions/:id/events", get(session_events))
        .route("/api/v1/displays", get(list_displays).post(create_display))
        .route("/api/v1/displays/:id", delete(delete_display))
        .route("/api/v1/displays/:id/mode", post(set_display_mode))
        .route("/api/v1/displays/:id/dpms", post(set_display_dpms))
        .route(
            "/api/v1/displays/topology",
            get(display_topology).put(set_display_topology),
        )
        .with_state(backend);

    let router = api.merge(scene).merge(capture);
    let router = match extra {
        Some(extra) => router.merge(extra),
        None => router,
    };
    let router = match principals.filter(|p| !p.is_empty()) {
        Some(principals) => router.layer(middleware::from_fn_with_state(
            std::sync::Arc::new(principals),
            require_bearer,
        )),
        _ => router.layer(middleware::from_fn(require_local_session_client)),
    };
    router.layer(middleware::from_fn(protocol_header))
}

/// Advertise the node's protocol version on every response and validate the
/// optional client header.
///
/// A client that sends a different major is rejected with a typed
/// `unsupported_protocol` error before the handler runs. A client that omits
/// the header is a legacy peer and is never rejected.
async fn protocol_header(request: Request, next: Next) -> Result<Response, ApiFailure> {
    if let Some(value) = request.headers().get(PROTOCOL_HEADER) {
        let text = value
            .to_str()
            .map_err(|_| ApiFailure(ApiError::invalid("X-Ozma-Protocol is not ASCII")))?;
        let remote: ozma_protocol::ProtocolVersion = text.parse()?;
        ozma_protocol::ProtocolVersion::negotiate(ozma_protocol::CURRENT_PROTOCOL_VERSION, remote)?;
        tracing::debug!(
            protocol = %remote,
            path = %request.uri().path(),
            "Node API request protocol"
        );
    }
    let mut response = next.run(request).await;
    let value = header::HeaderValue::from_str(&ozma_protocol::CURRENT_PROTOCOL_VERSION.to_string())
        .expect("a protocol version is always a valid header value");
    response
        .headers_mut()
        .insert(header::HeaderName::from_static(PROTOCOL_HEADER), value);
    Ok(response)
}

/// Build the native API router with a live browser scene sink and optional
/// static bearer token. The token guard also covers the browser scene socket
/// and the capture endpoints.
pub fn router_with_token_and_scene(
    backend: Backend,
    sink: Option<Arc<dyn BrowserSceneSink>>,
    token: Option<String>,
) -> Router {
    router_with_sinks(backend, sink, None, token)
}

async fn require_bearer(
    State(principals): State<std::sync::Arc<Vec<PrincipalCredential>>>,
    mut request: Request,
    next: Next,
) -> Result<Response, ApiFailure> {
    let path = request.uri().path();
    let local_consent_route = path == "/api/v1/local/consent"
        || path == "/api/v1/local/consent/pending"
        || path
            .strip_prefix("/api/v1/local/consent/")
            .is_some_and(|tail| {
                let mut parts = tail.split('/');
                let id = parts.next().unwrap_or_default();
                let action = parts.next().unwrap_or_default();
                !id.is_empty()
                    && parts.next().is_none()
                    && matches!(action, "approve" | "deny" | "handoff")
            });
    if local_consent_route {
        return Ok(next.run(request).await);
    }
    if path == "/health"
        || path == "/api/v1/health"
        || path == "/api/v1/capabilities"
        || path == "/api/hestia/v1"
        || path == "/api/hestia/v1/capabilities"
    {
        return Ok(next.run(request).await);
    }
    if let Some(principal) = principals
        .iter()
        .find(|p| bearer_matches(request.headers(), &p.token))
    {
        request.extensions_mut().insert(AuthenticatedPrincipal {
            id: principal.id.clone(),
            grants: principal.grants.clone(),
        });
        return Ok(next.run(request).await);
    }
    Err(ApiFailure(
        ApiError::new(
            ozma_protocol::error::codes::UNAUTHORIZED,
            "A bearer token is required",
        )
        .with_remediation(
            "Pass Authorization: Bearer <token> from the controller or local configuration.",
        ),
    ))
}

/// The API listener is commonly bound on all interfaces. If no bearer token
/// is configured, keep native session operations local instead of exposing
/// spoofable SessionSpec principals and unauthenticated session controls.
async fn require_local_session_client(
    mut request: Request,
    next: Next,
) -> Result<Response, ApiFailure> {
    let path = request.uri().path().to_owned();
    if path.starts_with("/device-ir/") || path.starts_with("/api/v1/device-ir/") {
        ensure_local_request(&request)?;
        request.extensions_mut().insert(AuthenticatedPrincipal {
            id: "local-loopback".into(),
            grants: BTreeSet::from(["*".into()]),
        });
    }
    if path == "/api/v1/sessions" || path.starts_with("/api/v1/sessions/") {
        ensure_local_request(&request)?;
    }
    Ok(next.run(request).await)
}

fn bearer_matches(headers: &HeaderMap, expected: &str) -> bool {
    headers
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "))
        .is_some_and(|token| constant_time_eq(token.as_bytes(), expected.as_bytes()))
}

fn constant_time_eq(left: &[u8], right: &[u8]) -> bool {
    if left.len() != right.len() {
        return false;
    }
    let mut difference = 0u8;
    for (a, b) in left.iter().zip(right) {
        difference |= a ^ b;
    }
    difference == 0
}

/// Build the native API router.
pub fn router(backend: Backend) -> Router {
    router_with_scene(backend, None)
}

#[derive(Serialize)]
struct HealthResponse {
    ok: bool,
    node_id: NodeId,
    version: &'static str,
    protocol: ozma_protocol::ProtocolVersion,
    sessions: usize,
}

async fn health(State(backend): State<Backend>) -> Json<HealthResponse> {
    let capabilities = backend.capabilities();
    Json(HealthResponse {
        ok: true,
        node_id: capabilities.node_id,
        version: backend.version(),
        protocol: capabilities.protocol,
        sessions: backend.list_sessions().len(),
    })
}

#[derive(Serialize)]
struct NodeResponse {
    node_id: NodeId,
    name: String,
    platform: String,
    version: &'static str,
    capabilities: NodeCapabilities,
}

async fn node(State(backend): State<Backend>) -> Json<NodeResponse> {
    let capabilities = backend.capabilities();
    Json(NodeResponse {
        node_id: capabilities.node_id.clone(),
        name: capabilities.name.clone(),
        platform: capabilities.platform.clone(),
        version: backend.version(),
        capabilities,
    })
}

async fn capabilities(State(backend): State<Backend>) -> Json<NodeCapabilities> {
    Json(backend.capabilities())
}

/// A small Hestia-compatible capability document. It is derived from the same
/// node capabilities as the native API, so an existing Hestia client can
/// discover the host without a second configuration surface.
async fn hestia_capabilities(State(backend): State<Backend>) -> Json<serde_json::Value> {
    let caps = backend.capabilities();
    let codecs: Vec<&str> = caps
        .encode
        .iter()
        .map(|encoder| encoder.codec.as_str())
        .collect();
    Json(serde_json::json!({
        "ok": true,
        "server_name": caps.name,
        "base": "ozma",
        "hestia_protocol": 1,
        "min_client_protocol": ozma_protocol::MIN_CLIENT_PROTOCOL_VERSION.major,
        "max_client_protocol": ozma_protocol::CURRENT_PROTOCOL_VERSION.major,
        "server_version": backend.version(),
        "compatibility": {
            "gamestream": false,
            "moonlight": false,
            "sunshine": false,
        },
        "features": {
            "virtual_display": caps.display.supported,
            "remote_display": caps.display.supported,
            "clipboard_sync": caps.input.clipboard,
            "permission_system": true,
            "native_quic": caps.transport.contains(&ozma_protocol::TransportMode::Quic),
            "multi_session": caps.budget.max_sessions > 1,
            "multi_track": caps.budget.max_tracks > 1,
        },
        "limits": {
            "max_width": caps.capture.iter().map(|capture| capture.max_width).max().unwrap_or(0),
            "max_height": caps.capture.iter().map(|capture| capture.max_height).max().unwrap_or(0),
            "max_fps": caps.capture.iter().map(|capture| capture.max_fps).max().unwrap_or(0),
            "supported_codecs": codecs,
        },
    }))
}

async fn diagnostics(State(backend): State<Backend>) -> Json<DiagnosticReport> {
    Json(backend.diagnostics())
}

#[derive(Serialize)]
struct DiagnosticsReportResponse {
    report: DiagnosticReport,
    capabilities: NodeCapabilities,
    transport: Option<ozma_protocol::transport::TransportInfo>,
    version: &'static str,
}

async fn diagnostics_report(State(backend): State<Backend>) -> Json<DiagnosticsReportResponse> {
    Json(DiagnosticsReportResponse {
        report: backend.diagnostics(),
        capabilities: backend.capabilities(),
        transport: backend.transport_info(),
        version: backend.version(),
    })
}

async fn metrics_json(State(backend): State<Backend>) -> Json<RuntimeMetrics> {
    Json(backend.metrics())
}

async fn transport_info(
    State(backend): State<Backend>,
) -> Result<Json<ozma_protocol::transport::TransportInfo>, ApiFailure> {
    backend.transport_info().map(Json).ok_or_else(|| {
        ApiFailure(ApiError::new(
            ozma_protocol::error::codes::TRANSPORT_UNAVAILABLE,
            "This node has no native transport configured",
        ))
    })
}

async fn metrics_text(State(backend): State<Backend>) -> impl IntoResponse {
    let metrics = backend.metrics();
    let body = format!(
        "# HELP ozma_sessions Active sessions\n\
         # TYPE ozma_sessions gauge\n\
         ozma_sessions {}\n\
         # HELP ozma_streams Active media streams\n\
         # TYPE ozma_streams gauge\n\
         ozma_streams {}\n\
         # HELP ozma_fps Current encode frame rate\n\
         # TYPE ozma_fps gauge\n\
         ozma_fps {}\n\
         # HELP ozma_bitrate_kbps Current video bitrate\n\
         # TYPE ozma_bitrate_kbps gauge\n\
         ozma_bitrate_kbps {}\n\
         # HELP ozma_frames_dropped Dropped frame count\n\
         # TYPE ozma_frames_dropped counter\n\
         ozma_frames_dropped {}\n\
         # HELP ozma_rtt_ms Round-trip time in milliseconds\n\
         # TYPE ozma_rtt_ms gauge\n\
         ozma_rtt_ms {}\n\
         # HELP ozma_jitter_ms Jitter in milliseconds\n\
         # TYPE ozma_jitter_ms gauge\n\
         ozma_jitter_ms {}\n\
         # HELP ozma_loss_percent Packet loss percentage\n\
         # TYPE ozma_loss_percent gauge\n\
         ozma_loss_percent {}\n",
        metrics.sessions,
        metrics.active_streams,
        metrics.fps,
        metrics.bitrate_kbps,
        metrics.frames_dropped,
        metrics.rtt_ms,
        metrics.jitter_ms,
        metrics.loss_percent
    );
    ([(header::CONTENT_TYPE, "text/plain; version=0.0.4")], body)
}

#[derive(Serialize)]
struct SessionsResponse {
    sessions: Vec<Session>,
}

async fn list_sessions(State(backend): State<Backend>) -> Json<SessionsResponse> {
    Json(SessionsResponse {
        sessions: backend.list_sessions(),
    })
}

#[derive(Serialize)]
struct SessionResponse {
    session: Session,
    /// Additive policy receipt for clients that need to explain requested vs.
    /// effective session permissions. Absent only for non-policy backends.
    #[serde(skip_serializing_if = "Option::is_none")]
    aperture: Option<serde_json::Value>,
    /// Additive receipt describing the requested and applied quality ceiling.
    #[serde(skip_serializing_if = "Option::is_none")]
    quality: Option<serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    offer: Option<SessionOffer>,
    #[serde(skip_serializing_if = "Option::is_none")]
    setup: Option<serde_json::Value>,
}

fn session_response(backend: &Backend, session: Session) -> Result<SessionResponse, ApiFailure> {
    let offer = backend.session_offer(&session).ok();
    let aperture = backend.permission_aperture(&session)?;
    let quality = backend.quality_receipt(&session)?;
    Ok(SessionResponse {
        setup: backend.setup_feedback(&session),
        session,
        aperture,
        quality,
        offer,
    })
}

async fn setup_binding(State(backend): State<Backend>) -> ApiResult<serde_json::Value> {
    let binding = tokio::task::spawn_blocking(move || backend.setup_binding())
        .await
        .map_err(|error| ApiError::internal(error.to_string()))??;
    Ok(Json(binding))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SetupSessionRequest {
    spec: SessionSpec,
    admission: ozma_session::SetupAdmission,
}

async fn create_setup_session(
    State(backend): State<Backend>,
    Json(request): Json<SetupSessionRequest>,
) -> Result<(axum::http::StatusCode, Json<SessionResponse>), ApiFailure> {
    let response = tokio::task::spawn_blocking(move || {
        let session = backend.create_setup_session(request.spec, request.admission)?;
        session_response(&backend, session)
    })
    .await
    .map_err(|error| ApiError::internal(error.to_string()))??;
    Ok((axum::http::StatusCode::CREATED, Json(response)))
}

async fn create_session(
    State(backend): State<Backend>,
    Json(spec): Json<SessionSpec>,
) -> Result<(axum::http::StatusCode, Json<SessionResponse>), ApiFailure> {
    let session = backend.create_session(spec)?;
    let response = session_response(&backend, session)?;
    Ok((axum::http::StatusCode::CREATED, Json(response)))
}

fn session_id(value: String) -> SessionId {
    SessionId::new(value)
}

async fn get_session(
    State(backend): State<Backend>,
    AxumPath(id): AxumPath<String>,
) -> ApiResult<SessionResponse> {
    let session = backend.get_session(&session_id(id)).ok_or_else(|| {
        ApiError::new(ozma_protocol::error::codes::NOT_FOUND, "Session not found")
    })?;
    Ok(Json(session_response(&backend, session)?))
}

async fn start_session(
    State(backend): State<Backend>,
    AxumPath(id): AxumPath<String>,
) -> ApiResult<SessionResponse> {
    let response = tokio::task::spawn_blocking(move || {
        let session = backend.start_session(&session_id(id))?;
        session_response(&backend, session)
    })
    .await
    .map_err(|error| ApiError::internal(error.to_string()))??;
    Ok(Json(response))
}

#[derive(Debug, Default, Deserialize)]
struct StopRequest {
    #[serde(default)]
    reason: Option<EndReason>,
}

async fn stop_session(
    State(backend): State<Backend>,
    AxumPath(id): AxumPath<String>,
    Json(request): Json<StopRequest>,
) -> ApiResult<SessionResponse> {
    let session = backend.stop_session(
        &session_id(id),
        request.reason.unwrap_or(EndReason::AdminTerminated),
    )?;
    Ok(Json(session_response(&backend, session)?))
}

async fn delete_session(
    State(backend): State<Backend>,
    AxumPath(id): AxumPath<String>,
) -> ApiResult<SessionResponse> {
    let session = backend.stop_session(&session_id(id), EndReason::AdminTerminated)?;
    Ok(Json(session_response(&backend, session)?))
}

async fn approve_session(
    State(backend): State<Backend>,
    AxumPath(id): AxumPath<String>,
    request: Request,
) -> ApiResult<SessionResponse> {
    ensure_local_request(&request)?;
    let session = backend.approve_consent(&session_id(id), &local_actor())?;
    Ok(Json(session_response(&backend, session)?))
}

async fn deny_session(
    State(backend): State<Backend>,
    AxumPath(id): AxumPath<String>,
    request: Request,
) -> ApiResult<SessionResponse> {
    ensure_local_request(&request)?;
    let session = backend.deny_consent(&session_id(id), &local_actor())?;
    Ok(Json(session_response(&backend, session)?))
}

pub fn ensure_local_request(request: &Request) -> Result<(), ApiFailure> {
    let peer_is_loopback = request
        .extensions()
        .get::<ConnectInfo<std::net::SocketAddr>>()
        .is_some_and(|ConnectInfo(peer)| peer.ip().is_loopback());
    let host_authority = request
        .headers()
        .get(header::HOST)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.parse::<axum::http::uri::Authority>().ok());
    let host_is_loopback = host_authority.as_ref().is_some_and(|authority| {
        let host = authority.host().trim_end_matches('.').to_ascii_lowercase();
        if host == "localhost" {
            return true;
        }
        let unbracketed = host
            .strip_prefix('[')
            .and_then(|h| h.strip_suffix(']'))
            .unwrap_or(&host);
        unbracketed
            .parse::<std::net::IpAddr>()
            .is_ok_and(|address| address.is_loopback())
    });
    // A remote web page can make the browser connect to loopback and send a
    // loopback Host itself. Reject cross-origin reads as well as writes; writes
    // additionally require Origin to be present as a CSRF boundary.
    let origin_required = matches!(
        *request.method(),
        axum::http::Method::POST
            | axum::http::Method::PUT
            | axum::http::Method::PATCH
            | axum::http::Method::DELETE
    );
    let origin_header = request.headers().get(header::ORIGIN);
    let origin_is_same = match origin_header {
        Some(value) => value
            .to_str()
            .ok()
            .and_then(|value| value.parse::<axum::http::Uri>().ok())
            .filter(|origin| origin.scheme_str() == Some("http"))
            .and_then(|origin| origin.authority().cloned())
            .zip(host_authority.clone())
            .is_some_and(|(origin, host)| origin == host),
        None => !origin_required,
    };
    if peer_is_loopback && host_is_loopback && origin_is_same {
        Ok(())
    } else {
        Err(ApiFailure(
            ApiError::new(
                ozma_protocol::error::codes::FORBIDDEN,
                "Session and consent routes require a loopback connection and same-origin browser access",
            )
            .with_remediation(
                "Open consent review on the target computer. For remote controller session requests, configure the same OZMA_API_TOKEN on the node and a per-node or OZMA_NODE_API_TOKEN on the controller.",
            ),
        ))
    }
}

#[cfg(unix)]
fn local_actor() -> String {
    // The effective uid is supplied by the operating system, unlike a caller
    // controlled `by` field or environment variable.
    format!("local-uid:{}", nix::unistd::geteuid().as_raw())
}

#[cfg(not(unix))]
#[allow(unsafe_code)]
fn local_actor() -> String {
    #[cfg(windows)]
    {
        use winapi::um::winbase::GetUserNameW;
        let mut buffer = [0u16; 256];
        let mut size = buffer.len() as u32;
        // SAFETY: buffer is writable, sized to `size`, and remains alive for
        // the duration of the OS call.
        if unsafe { GetUserNameW(buffer.as_mut_ptr(), &mut size) } != 0 {
            let length = size.saturating_sub(1) as usize;
            let name = String::from_utf16_lossy(&buffer[..length]);
            if !name.is_empty() {
                return format!("local-user:{name}");
            }
        }
    }
    "local-user:os-identity-unavailable".to_owned()
}

const LOCAL_CONSENT_HTML: &str = r##"<!doctype html>
<html lang="en">
<head>
  <meta charset="utf-8">
  <meta name="viewport" content="width=device-width, initial-scale=1">
  <title>Ozma access requests</title>
  <style>
    :root { color-scheme: light dark; font: 16px/1.5 system-ui, sans-serif; }
    body { margin: 0; background: #111827; color: #f3f4f6; }
    main { max-width: 46rem; margin: 3rem auto; padding: 0 1rem; }
    h1 { font-size: 1.8rem; margin-bottom: .3rem; }
    p, .muted { color: #cbd5e1; }
    #requests { display: grid; gap: 1rem; margin-top: 1.5rem; }
    section { border: 1px solid #475569; border-radius: .8rem; padding: 1rem; background: #1f2937; }
    section h2 { margin: 0 0 .5rem; font-size: 1.15rem; }
    ul { padding-left: 1.4rem; }
    .actions { display: flex; gap: .75rem; margin-top: 1rem; }
    button { border: 0; border-radius: .5rem; padding: .65rem 1rem; font: inherit; font-weight: 650; cursor: pointer; }
    button:disabled { opacity: .6; cursor: wait; }
    .allow { background: #6ee7b7; color: #052e2b; }
    .deny { background: #fecaca; color: #450a0a; }
    #notice { min-height: 1.5rem; color: #a7f3d0; }
  </style>
</head>
<body>
  <main>
    <h1>Remote access requests</h1>
    <p>Review what the other Ozma computer wants to do. Approval applies only to this request and its stated duration.</p>
    <p id="notice" role="status" aria-live="polite"></p>
    <div id="requests" aria-live="polite">Loading requests…</div>
  </main>
  <script>
    const labels = {
      view: 'See this computer’s screen',
      control: 'Use this computer’s keyboard and mouse',
      audio: 'Hear sound from this computer',
      mic: 'Send microphone audio to the other computer',
      clipboard_read: 'Read clipboard contents',
      clipboard_write: 'Change clipboard contents',
      display_attach: 'Create a remote display',
      file_transfer: 'Transfer files',
      usb: 'Use connected USB devices',
      power: 'Use power actions',
      commands: 'Run approved commands',
      admin: 'Manage this session',
    };
    const root = document.querySelector('#requests');
    const notice = document.querySelector('#notice');
    async function refresh() {
      try {
        const response = await fetch('/api/v1/local/consent/pending');
        if (!response.ok) throw new Error('Could not load requests from this computer.');
        const data = await response.json();
        root.replaceChildren();
        for (const request of data.sessions) {
          const card = document.createElement('section');
          const title = document.createElement('h2');
          title.textContent = 'Access to this computer';
          const requester = document.createElement('p');
          requester.textContent = `Ozma account: ${request.principal}`;
          const intro = document.createElement('p');
          intro.textContent = 'They are asking to:';
          const permissions = document.createElement('ul');
          for (const permission of request.permissions) {
            const item = document.createElement('li');
            item.textContent = labels[permission] || 'Use an additional Ozma capability';
            permissions.append(item);
          }
          const expiry = document.createElement('p');
          expiry.className = 'muted';
          expiry.textContent = `This request expires ${new Date(request.expires_at * 1000).toLocaleString()}.`;
          const actions = document.createElement('div');
          actions.className = 'actions';
          for (const action of ['approve', 'deny']) {
            const button = document.createElement('button');
            button.className = action === 'approve' ? 'allow' : 'deny';
            button.textContent = action === 'approve' ? 'Allow this request' : 'Deny';
            button.onclick = async () => {
              button.disabled = true;
              try {
                const result = await fetch(`/api/v1/local/consent/${encodeURIComponent(request.id)}/${action}`, { method: 'POST' });
                if (!result.ok) throw new Error('The decision could not be recorded. Refresh and try again.');
                notice.textContent = action === 'approve'
                  ? 'Request approved. Return to Ozma setup to start the session.'
                  : 'Request denied.';
                await refresh();
              } catch (error) {
                notice.textContent = error instanceof Error ? error.message : 'The decision could not be recorded.';
                button.disabled = false;
              }
            };
            actions.append(button);
          }
          card.append(title, requester, intro, permissions, expiry, actions);
          root.append(card);
        }
         for (const handoff of data.handoffs) {
           const card = document.createElement('section');
           const title = document.createElement('h2');
           title.textContent = 'Transfer keyboard and mouse';
           const detail = document.createElement('p');
           detail.textContent = `Ozma account: ${handoff.principal}. Current: ${handoff.expected_input_owner}. Replacement: ${handoff.id}. Confirm with the operator that the replacement shows the intended picture before transferring input.`;
           const transfer = document.createElement('button');
           transfer.textContent = 'Transfer input to replacement';
           transfer.onclick = async () => {
             transfer.disabled = true;
             try {
               const result = await fetch(`/api/v1/local/consent/${encodeURIComponent(handoff.id)}/handoff`, {
                 method: 'POST', headers: {'Content-Type': 'application/json'},
                 body: JSON.stringify({expected_input_owner: handoff.expected_input_owner}),
               });
               if (!result.ok) throw new Error('The target did not transfer input. Check the current owner and replacement.');
               notice.textContent = 'Input transferred. Refresh Setup to see the target’s focus state.';
               await refresh();
             } catch (error) {
               notice.textContent = error.message;
               transfer.disabled = false;
             }
           };
           card.append(title, detail, transfer);
           root.append(card);
         }
         if (!data.sessions.length && !data.handoffs.length) root.textContent = 'No access requests or prepared handoffs are waiting.';
      } catch (error) {
        root.textContent = error instanceof Error ? error.message : 'Could not load requests.';
      }
    }
    void refresh();
    setInterval(refresh, 5000);
  </script>
</body>
</html>"##;

async fn local_consent_page(request: Request) -> Result<Response, ApiFailure> {
    ensure_local_request(&request)?;
    let mut response = Html(LOCAL_CONSENT_HTML).into_response();
    response.headers_mut().insert(
        axum::http::HeaderName::from_static("x-frame-options"),
        axum::http::HeaderValue::from_static("DENY"),
    );
    response.headers_mut().insert(
        axum::http::HeaderName::from_static("content-security-policy"),
        axum::http::HeaderValue::from_static(
            "default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; connect-src 'self'; frame-ancestors 'none'; base-uri 'none'; form-action 'none'",
        ),
    );
    Ok(response)
}

#[derive(Serialize)]
struct PendingConsentList {
    sessions: Vec<PendingConsentMetadata>,
    handoffs: Vec<LocalHandoffMetadata>,
}

#[derive(Serialize)]
struct LocalHandoffMetadata {
    id: SessionId,
    principal: String,
    expected_input_owner: SessionId,
}

#[derive(Serialize)]
struct PendingConsentMetadata {
    id: SessionId,
    principal: String,
    permissions: Vec<String>,
    expires_at: u64,
}

async fn local_pending_consent(
    State(backend): State<Backend>,
    request: Request,
) -> Result<Json<PendingConsentList>, ApiFailure> {
    ensure_local_request(&request)?;
    let records = backend.list_sessions();
    let handoffs = records
        .iter()
        .filter(|session| session.state.is_active())
        .filter_map(|session| {
            let setup = backend.setup_feedback(session)?;
            if setup["handoff_available"] != true {
                return None;
            }
            Some(LocalHandoffMetadata {
                id: session.id.clone(),
                principal: session.spec.principal.clone(),
                expected_input_owner: SessionId::new(setup["expected_input_owner"].as_str()?),
            })
        })
        .collect();
    let sessions = records
        .into_iter()
        .filter(|session| session.state == ozma_protocol::SessionState::PendingConsent)
        .filter_map(|session| {
            session.consent.map(|consent| PendingConsentMetadata {
                id: session.id,
                principal: consent.principal,
                permissions: consent
                    .requested
                    .into_iter()
                    .map(|permission| permission.to_string())
                    .collect(),
                expires_at: consent.expires_at,
            })
        })
        .collect();
    Ok(Json(PendingConsentList { sessions, handoffs }))
}

async fn local_approve_session(
    State(backend): State<Backend>,
    AxumPath(id): AxumPath<String>,
    request: Request,
) -> ApiResult<SessionResponse> {
    ensure_local_request(&request)?;
    let session = backend.approve_consent(&session_id(id), &local_actor())?;
    Ok(Json(session_response(&backend, session)?))
}

async fn local_deny_session(
    State(backend): State<Backend>,
    AxumPath(id): AxumPath<String>,
    request: Request,
) -> ApiResult<SessionResponse> {
    ensure_local_request(&request)?;
    let session = backend.deny_consent(&session_id(id), &local_actor())?;
    Ok(Json(session_response(&backend, session)?))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SetupHandoffRequest {
    expected_input_owner: SessionId,
}

async fn local_handoff_setup_input(
    State(backend): State<Backend>,
    AxumPath(id): AxumPath<String>,
    request: Request,
) -> Result<axum::http::StatusCode, ApiFailure> {
    ensure_local_request(&request)?;
    let Json(body) = Json::<SetupHandoffRequest>::from_request(request, &())
        .await
        .map_err(|error| ApiError::invalid(error.body_text()))?;
    tokio::task::spawn_blocking(move || {
        backend.handoff_setup_input(&body.expected_input_owner, &session_id(id))
    })
    .await
    .map_err(|error| ApiError::internal(error.to_string()))??;
    Ok(axum::http::StatusCode::NO_CONTENT)
}

#[derive(Debug, Deserialize)]
struct ResumeRequest {
    client_id: ozma_protocol::ClientId,
}

async fn resume_session(
    State(backend): State<Backend>,
    AxumPath(id): AxumPath<String>,
    Json(request): Json<ResumeRequest>,
) -> ApiResult<SessionResponse> {
    let session = backend.resume_session(&session_id(id), &request.client_id)?;
    Ok(Json(session_response(&backend, session)?))
}

async fn session_events(
    State(backend): State<Backend>,
    AxumPath(id): AxumPath<String>,
    ws: WebSocketUpgrade,
) -> impl IntoResponse {
    let id = session_id(id);
    ws.on_upgrade(move |socket| events_socket(socket, backend, id))
}

async fn events_socket(mut socket: WebSocket, backend: Backend, session_id: SessionId) {
    let mut events = backend.subscribe();
    loop {
        tokio::select! {
            event = events.recv() => {
                match event {
                    Ok(event) => {
                        if !event_belongs(&event, &session_id) {
                            continue;
                        }
                        let Ok(text) = serde_json::to_string(&event) else { continue };
                        if socket.send(Message::Text(text)).await.is_err() {
                            break;
                        }
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                }
            }
            incoming = socket.recv() => {
                match incoming {
                    Some(Ok(Message::Close(_))) | None => break,
                    Some(Err(_)) => break,
                    _ => {}
                }
            }
        }
    }
}

fn event_belongs(event: &SessionEvent, id: &SessionId) -> bool {
    match event {
        SessionEvent::StateChanged { session_id, .. }
        | SessionEvent::ConsentDecided { session_id, .. }
        | SessionEvent::TrackStarted { session_id, .. }
        | SessionEvent::TrackStopped { session_id, .. }
        | SessionEvent::InputReleased { session_id, .. }
        | SessionEvent::DisplayChanged { session_id, .. }
        | SessionEvent::Error { session_id, .. }
        | SessionEvent::Ended { session_id, .. } => session_id == id,
        SessionEvent::ConsentRequested { request } => &request.session_id == id,
    }
}

fn capture_unavailable() -> ApiError {
    ApiError::new(
        ozma_protocol::error::codes::NOT_FOUND,
        "Browser capture is not available for this session",
    )
    .with_remediation("Start a browser camera or microphone uplink for the session first.")
}

async fn capture_report(
    State(state): State<CaptureState>,
    AxumPath(id): AxumPath<String>,
) -> ApiResult<CaptureReport> {
    let session_id = session_id(id);
    if state.backend.get_session(&session_id).is_none() {
        return Err(ApiFailure(ApiError::new(
            ozma_protocol::error::codes::NOT_FOUND,
            "Session not found",
        )));
    }
    let sink = state
        .sink
        .ok_or_else(|| ApiFailure(capture_unavailable()))?;
    let report = sink
        .capture_report(&session_id)
        .ok_or_else(|| ApiFailure(capture_unavailable()))?;
    Ok(Json(report))
}

async fn capture_frame_ppm(
    State(state): State<CaptureState>,
    AxumPath(id): AxumPath<String>,
) -> Result<Response, ApiFailure> {
    let session_id = session_id(id);
    if state.backend.get_session(&session_id).is_none() {
        return Err(ApiFailure(ApiError::new(
            ozma_protocol::error::codes::NOT_FOUND,
            "Session not found",
        )));
    }
    let sink = state
        .sink
        .ok_or_else(|| ApiFailure(capture_unavailable()))?;
    let frame = sink
        .capture_frame_ppm(&session_id)
        .ok_or_else(|| ApiFailure(capture_unavailable()))?;
    Ok(([(header::CONTENT_TYPE, "image/x-portable-pixmap")], frame).into_response())
}

#[derive(Serialize)]
struct DisplaysResponse {
    displays: Vec<VirtualDisplaySpec>,
}

async fn list_displays(State(backend): State<Backend>) -> Json<DisplaysResponse> {
    Json(DisplaysResponse {
        displays: backend.list_displays(),
    })
}

async fn create_display(
    State(backend): State<Backend>,
    Json(spec): Json<VirtualDisplaySpec>,
) -> Result<(axum::http::StatusCode, Json<VirtualDisplaySpec>), ApiFailure> {
    let spec = backend.create_display(spec)?;
    Ok((axum::http::StatusCode::CREATED, Json(spec)))
}

async fn delete_display(
    State(backend): State<Backend>,
    AxumPath(id): AxumPath<String>,
) -> Result<axum::http::StatusCode, ApiFailure> {
    backend.destroy_display(&DisplayId::new(id))?;
    Ok(axum::http::StatusCode::NO_CONTENT)
}

async fn display_topology(State(backend): State<Backend>) -> Json<DisplayTopology> {
    Json(backend.topology())
}

async fn set_display_mode(
    State(backend): State<Backend>,
    AxumPath(id): AxumPath<String>,
    Json(mode): Json<DisplayMode>,
) -> Result<axum::http::StatusCode, ApiFailure> {
    backend.set_display_mode(&DisplayId::new(id), mode)?;
    Ok(axum::http::StatusCode::NO_CONTENT)
}

async fn set_display_dpms(
    State(backend): State<Backend>,
    AxumPath(id): AxumPath<String>,
    Json(state): Json<DpmsState>,
) -> Result<axum::http::StatusCode, ApiFailure> {
    backend.set_display_dpms(&DisplayId::new(id), state)?;
    Ok(axum::http::StatusCode::NO_CONTENT)
}

async fn set_display_topology(
    State(backend): State<Backend>,
    Json(topology): Json<DisplayTopology>,
) -> Result<axum::http::StatusCode, ApiFailure> {
    backend.set_topology(topology)?;
    Ok(axum::http::StatusCode::NO_CONTENT)
}

#[derive(Debug, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum BrowserSceneMessage {
    Resource {
        id: u64,
        payload_base64: String,
    },
    SceneCommit {
        commit: SceneCommit,
    },
    VideoFrame {
        surface_id: u32,
        frame: serde_json::Value,
    },
}

/// Accept the browser's live resource, commit, and video-metadata stream.
/// Invalid individual messages produce an error reply and keep the socket
/// open; binary frames, oversized messages, and runaway malformed streams are
/// treated as protocol abuse and close the connection.
async fn browser_scene_ws(
    State(state): State<BrowserSceneState>,
    ws: WebSocketUpgrade,
) -> impl IntoResponse {
    ws.max_message_size(MAX_BROWSER_SCENE_MESSAGE_BYTES.saturating_mul(2))
        .on_upgrade(move |socket| browser_scene_socket(socket, state.sink))
}

async fn browser_scene_socket(mut socket: WebSocket, sink: Option<Arc<dyn BrowserSceneSink>>) {
    let Some(sink) = sink else {
        let _ = send_scene_json(
            &mut socket,
            serde_json::json!({
                "type": "error",
                "code": "unavailable",
                "message": "Browser scene ingest is not enabled on this node",
            }),
        )
        .await;
        let _ = socket.send(Message::Close(None)).await;
        return;
    };

    let mut malformed = 0usize;
    loop {
        let incoming = match socket.recv().await {
            Some(Ok(Message::Close(_))) | Some(Err(_)) | None => break,
            Some(Ok(message)) => message,
        };
        match incoming {
            Message::Text(text) => {
                if text.len() > MAX_BROWSER_SCENE_MESSAGE_BYTES {
                    let _ = send_scene_json(
                        &mut socket,
                        scene_error_json(SceneSinkError::new(
                            "message_too_large",
                            format!(
                                "Message exceeds the {MAX_BROWSER_SCENE_MESSAGE_BYTES} byte limit"
                            ),
                        )),
                    )
                    .await;
                    let _ = socket.send(Message::Close(None)).await;
                    break;
                }

                let message: BrowserSceneMessage = match serde_json::from_str(&text) {
                    Ok(message) => {
                        malformed = 0;
                        message
                    }
                    Err(error) => {
                        malformed += 1;
                        if !send_scene_json(
                            &mut socket,
                            scene_error_json(SceneSinkError::new(
                                "invalid_message",
                                error.to_string(),
                            )),
                        )
                        .await
                        {
                            break;
                        }
                        if malformed >= MAX_BROWSER_SCENE_ERRORS {
                            let _ = socket.send(Message::Close(None)).await;
                            break;
                        }
                        continue;
                    }
                };

                let response = match message {
                    BrowserSceneMessage::Resource { id, payload_base64 } => {
                        match sink.ingest_resource(id, &payload_base64) {
                            Ok(()) => serde_json::json!({
                                "type": "ack",
                                "kind": "resource",
                                "id": id,
                            }),
                            Err(error) => scene_error_json(error),
                        }
                    }
                    BrowserSceneMessage::SceneCommit { commit } => {
                        let revision = commit.revision;
                        let images = commit.images.len();
                        match sink.ingest_commit(commit) {
                            Ok(()) => serde_json::json!({
                                "type": "ack",
                                "kind": "scene_commit",
                                "revision": revision,
                                "images": images,
                            }),
                            Err(error) => scene_error_json(error),
                        }
                    }
                    BrowserSceneMessage::VideoFrame { surface_id, frame } => {
                        match sink.ingest_video_frame(surface_id, frame.clone()) {
                            Ok(()) => serde_json::json!({
                                "type": "ack",
                                "kind": "video_frame",
                                "surface_id": surface_id,
                                "frame": frame,
                            }),
                            Err(error) => scene_error_json(error),
                        }
                    }
                };
                if !send_scene_json(&mut socket, response).await {
                    break;
                }
            }
            Message::Binary(_) => {
                let _ = send_scene_json(
                    &mut socket,
                    scene_error_json(SceneSinkError::new(
                        "unsupported_binary",
                        "Browser scene messages must be JSON text frames",
                    )),
                )
                .await;
                let _ = socket.send(Message::Close(None)).await;
                break;
            }
            Message::Ping(payload) => {
                if socket.send(Message::Pong(payload)).await.is_err() {
                    break;
                }
            }
            Message::Pong(_) => {}
            Message::Close(_) => break,
        }
    }
}

fn scene_error_json(error: SceneSinkError) -> serde_json::Value {
    serde_json::json!({
        "type": "error",
        "code": error.code,
        "message": error.message,
    })
}

async fn send_scene_json(socket: &mut WebSocket, value: serde_json::Value) -> bool {
    socket.send(Message::Text(value.to_string())).await.is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::extract::ConnectInfo;
    use axum::http::{Request, StatusCode};
    use http_body_util::BodyExt;
    use ozma_protocol::{ClientId, InputSpec, PointerMode, SessionSpec, TrackKind, TrackSpec};
    use std::net::{IpAddr, Ipv4Addr, SocketAddr};
    use tower::ServiceExt;

    fn backend() -> Backend {
        Arc::new(crate::state::MemoryBackend::fake())
    }

    #[tokio::test]
    async fn device_ir_aliases_require_bearer_or_actual_loopback_peer() {
        use axum::routing::{get, post};
        let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let mut extra = Router::new();
        for root in ["/device-ir/test", "/api/v1/device-ir/test"] {
            let status_calls = calls.clone();
            let control_calls = calls.clone();
            extra = extra
                .route(
                    root,
                    get(move || {
                        let calls = status_calls.clone();
                        async move {
                            calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                            "ok"
                        }
                    }),
                )
                .route(
                    &format!("{root}/control/reset"),
                    post(move || {
                        let calls = control_calls.clone();
                        async move {
                            calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                            "ok"
                        }
                    }),
                );
        }
        let tokenless =
            router_with_sinks_and_extra(backend(), None, None, None, Some(extra.clone()));
        for (path, method) in [
            ("/device-ir/test", "GET"),
            ("/device-ir/test/control/reset", "POST"),
            ("/api/v1/device-ir/test", "GET"),
            ("/api/v1/device-ir/test/control/reset", "POST"),
        ] {
            let denied = tokenless
                .clone()
                .oneshot(
                    Request::builder()
                        .method(method)
                        .uri(path)
                        .header("host", "localhost")
                        .header("x-forwarded-for", "127.0.0.1")
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(denied.status(), StatusCode::FORBIDDEN, "{path}");
            let local = tokenless
                .clone()
                .oneshot(
                    Request::builder()
                        .method(method)
                        .uri(path)
                        .header("host", "localhost")
                        .header("origin", "http://localhost")
                        .extension(ConnectInfo("127.0.0.1:1234".parse::<SocketAddr>().unwrap()))
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(local.status(), StatusCode::OK, "{path}");
        }
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 4);

        let guarded =
            router_with_sinks_and_extra(backend(), None, None, Some("secret".into()), Some(extra));
        for (path, method) in [
            ("/device-ir/test", "GET"),
            ("/device-ir/test/control/reset", "POST"),
            ("/api/v1/device-ir/test", "GET"),
            ("/api/v1/device-ir/test/control/reset", "POST"),
        ] {
            for auth in [None, Some("Bearer wrong")] {
                let mut request = Request::builder().method(method).uri(path);
                if let Some(auth) = auth {
                    request = request.header(header::AUTHORIZATION, auth);
                }
                let denied = guarded
                    .clone()
                    .oneshot(request.body(Body::empty()).unwrap())
                    .await
                    .unwrap();
                assert_eq!(denied.status(), StatusCode::UNAUTHORIZED, "{path}");
            }
            let allowed = guarded
                .clone()
                .oneshot(
                    Request::builder()
                        .method(method)
                        .uri(path)
                        .header(header::AUTHORIZATION, "Bearer secret")
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(allowed.status(), StatusCode::OK, "{path}");
        }
    }

    #[tokio::test]
    async fn configured_principals_are_trusted_and_caller_headers_are_ignored() {
        let extra =
            Router::new().route(
                "/principal",
                get(
                    |axum::extract::Extension(p): axum::extract::Extension<
                        AuthenticatedPrincipal,
                    >| async move {
                        Json(serde_json::json!({"id": p.id, "grants": p.grants}))
                    },
                ),
            );
        let principals = vec![
            PrincipalCredential {
                id: "reader".into(),
                token: "read-token".into(),
                grants: BTreeSet::from(["device-ir.read:lamp".into()]),
            },
            PrincipalCredential {
                id: "operator".into(),
                token: "action-token".into(),
                grants: BTreeSet::from(["device-ir.action:lamp:power".into()]),
            },
        ];
        let app =
            router_with_principals_and_extra(backend(), None, None, Some(principals), Some(extra));
        for (token, id, grant) in [
            ("read-token", "reader", "device-ir.read:lamp"),
            ("action-token", "operator", "device-ir.action:lamp:power"),
        ] {
            let response = app
                .clone()
                .oneshot(
                    Request::builder()
                        .uri("/principal")
                        .header(header::AUTHORIZATION, format!("Bearer {token}"))
                        .header("x-caller-id", "admin")
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::OK);
            let body = body_json(response).await;
            assert_eq!(body["id"], id);
            assert_eq!(body["grants"][0], grant);
        }
        for headers in [
            vec![("x-caller-id", "admin")],
            vec![
                ("authorization", "Bearer invalid"),
                ("x-caller-id", "operator"),
            ],
        ] {
            let mut request = Request::builder().uri("/principal");
            for (name, value) in headers {
                request = request.header(name, value);
            }
            let response = app
                .clone()
                .oneshot(request.body(Body::empty()).unwrap())
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        }
    }

    fn request_with_peer(
        method: &str,
        uri: impl Into<String>,
        peer: IpAddr,
        origin: Option<&str>,
        body: Body,
    ) -> Request<Body> {
        let mut builder = Request::builder()
            .method(method)
            .uri(uri.into())
            .header("host", "127.0.0.1:3000")
            .header(header::CONTENT_TYPE, "application/json");
        if let Some(origin) = origin {
            builder = builder.header("origin", origin);
        }
        builder
            .extension(ConnectInfo(SocketAddr::new(peer, 12345)))
            .body(body)
            .unwrap()
    }

    fn view_spec() -> SessionSpec {
        SessionSpec {
            client_id: ClientId::new("client-view"),
            principal: "alice".into(),
            tracks: Vec::new(),
            audio: Default::default(),
            input: InputSpec::default(),
            privacy: Default::default(),
            transport: Default::default(),
            quality: None,
            ttl_seconds: 60,
        }
    }

    async fn body_json(response: axum::response::Response) -> serde_json::Value {
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        serde_json::from_slice(&bytes).unwrap()
    }

    #[tokio::test]
    async fn extra_router_is_merged_behind_the_bearer_guard() {
        let extra = Router::new().route(
            "/api/v1/connection",
            get(|| async { Json(serde_json::json!({ "ok": true })) }),
        );

        let app = router_with_sinks_and_extra(
            backend(),
            None,
            None,
            Some("secret-token".to_owned()),
            Some(extra),
        );

        let denied = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/v1/connection")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(denied.status(), StatusCode::UNAUTHORIZED);

        let allowed = app
            .oneshot(
                Request::builder()
                    .uri("/api/v1/connection")
                    .header("authorization", "Bearer secret-token")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(allowed.status(), StatusCode::OK);
        assert_eq!(body_json(allowed).await["ok"], true);
    }

    #[tokio::test]
    async fn responses_advertise_the_protocol_version() {
        let response = router(backend())
            .oneshot(
                Request::builder()
                    .uri("/api/v1/health")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            response
                .headers()
                .get(PROTOCOL_HEADER)
                .unwrap()
                .to_str()
                .unwrap(),
            ozma_protocol::CURRENT_PROTOCOL_VERSION.to_string()
        );
    }

    #[tokio::test]
    async fn a_matching_client_protocol_header_is_accepted() {
        let response = router(backend())
            .oneshot(
                Request::builder()
                    .uri("/api/v1/health")
                    .header(PROTOCOL_HEADER, "1.0")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn a_mismatched_client_protocol_major_is_rejected() {
        let response = router(backend())
            .oneshot(
                Request::builder()
                    .uri("/api/v1/health")
                    .header(PROTOCOL_HEADER, "2.0")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        let json = body_json(response).await;
        assert_eq!(
            json["error"]["code"],
            ozma_protocol::error::codes::UNSUPPORTED_PROTOCOL
        );
    }

    #[tokio::test]
    async fn hestia_protocol_bounds_come_from_the_constants() {
        let response = router(backend())
            .oneshot(
                Request::builder()
                    .uri("/api/hestia/v1")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let json = body_json(response).await;
        assert_eq!(
            json["min_client_protocol"],
            ozma_protocol::MIN_CLIENT_PROTOCOL_VERSION.major
        );
        assert_eq!(
            json["max_client_protocol"],
            ozma_protocol::CURRENT_PROTOCOL_VERSION.major
        );
    }

    #[tokio::test]
    async fn health_and_capabilities() {
        let app = router(backend());
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/v1/health")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let json = body_json(response).await;
        assert_eq!(json["ok"], true);
        assert_eq!(json["protocol"]["major"], 1);

        let response = app
            .oneshot(
                Request::builder()
                    .uri("/api/v1/capabilities")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let json = body_json(response).await;
        assert_eq!(json["display"]["supported"], true);
    }

    #[tokio::test]
    async fn creates_and_starts_a_session() {
        let app = router(backend());
        let spec = SessionSpec {
            client_id: ClientId::new("client-1"),
            principal: "alice".into(),
            tracks: vec![TrackSpec {
                track_id: ozma_protocol::TrackId::new("video0"),
                kind: TrackKind::Capture,
                source_id: Some("fake0".into()),
                display: None,
                format: None,
                mode: None,
                hdr: false,
            }],
            audio: Default::default(),
            input: InputSpec {
                keyboard: true,
                pointer: PointerMode::Absolute,
                ..Default::default()
            },
            privacy: Default::default(),
            transport: Default::default(),
            quality: None,
            ttl_seconds: 60,
        };
        let response = app
            .clone()
            .oneshot(request_with_peer(
                "POST",
                "/api/v1/sessions",
                IpAddr::V4(Ipv4Addr::LOCALHOST),
                Some("http://127.0.0.1:3000"),
                Body::from(serde_json::to_vec(&spec).unwrap()),
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::CREATED);
        let json = body_json(response).await;
        let id = json["session"]["id"].as_str().unwrap().to_owned();

        let response = app
            .clone()
            .oneshot(request_with_peer(
                "POST",
                format!("/api/v1/sessions/{id}/start"),
                IpAddr::V4(Ipv4Addr::LOCALHOST),
                Some("http://127.0.0.1:3000"),
                Body::empty(),
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let json = body_json(response).await;
        assert_eq!(json["session"]["state"], "streaming");
    }

    #[tokio::test]
    async fn no_token_session_routes_reject_non_loopback_peers_even_with_loopback_host() {
        let app = router(backend());
        let remote = "192.0.2.44".parse().unwrap();
        let listed = app
            .clone()
            .oneshot(request_with_peer(
                "GET",
                "/api/v1/sessions",
                remote,
                Some("http://127.0.0.1:3000"),
                Body::empty(),
            ))
            .await
            .unwrap();
        assert_eq!(listed.status(), StatusCode::FORBIDDEN);

        let created = app
            .oneshot(request_with_peer(
                "POST",
                "/api/v1/sessions",
                remote,
                Some("http://127.0.0.1:3000"),
                Body::from(serde_json::to_vec(&view_spec()).unwrap()),
            ))
            .await
            .unwrap();
        assert_eq!(created.status(), StatusCode::FORBIDDEN);
    }

    #[tokio::test]
    async fn no_token_session_routes_allow_same_origin_loopback_requests() {
        let app = router(backend());
        let peer = IpAddr::V4(Ipv4Addr::LOCALHOST);
        let listed = app
            .clone()
            .oneshot(request_with_peer(
                "GET",
                "/api/v1/sessions",
                peer,
                Some("http://127.0.0.1:3000"),
                Body::empty(),
            ))
            .await
            .unwrap();
        assert_eq!(listed.status(), StatusCode::OK);

        let created = app
            .oneshot(request_with_peer(
                "POST",
                "/api/v1/sessions",
                peer,
                Some("http://127.0.0.1:3000"),
                Body::from(serde_json::to_vec(&view_spec()).unwrap()),
            ))
            .await
            .unwrap();
        assert_eq!(created.status(), StatusCode::CREATED);
    }

    #[tokio::test]
    async fn no_token_session_mutations_require_a_matching_origin() {
        let app = router(backend());
        for origin in [None, Some("http://localhost:3000")] {
            let response = app
                .clone()
                .oneshot(request_with_peer(
                    "POST",
                    "/api/v1/sessions",
                    IpAddr::V4(Ipv4Addr::LOCALHOST),
                    origin,
                    Body::from(serde_json::to_vec(&view_spec()).unwrap()),
                ))
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::FORBIDDEN);
        }

        let cross_origin_read = app
            .clone()
            .oneshot(request_with_peer(
                "GET",
                "/api/v1/sessions",
                IpAddr::V4(Ipv4Addr::LOCALHOST),
                Some("http://localhost:3000"),
                Body::empty(),
            ))
            .await
            .unwrap();
        assert_eq!(cross_origin_read.status(), StatusCode::FORBIDDEN);

        let pending = app
            .oneshot(request_with_peer(
                "GET",
                "/api/v1/local/consent/pending",
                IpAddr::V4(Ipv4Addr::LOCALHOST),
                Some("http://localhost:3000"),
                Body::empty(),
            ))
            .await
            .unwrap();
        assert_eq!(pending.status(), StatusCode::FORBIDDEN);
    }

    #[tokio::test]
    async fn setup_handoff_bearer_does_not_replace_local_consent_boundary() {
        let app = router_with_token(backend(), Some("secret-token".into()));
        for (peer, origin) in [
            (Ipv4Addr::new(192, 0, 2, 1), Some("http://127.0.0.1:3000")),
            (Ipv4Addr::LOCALHOST, None),
            (Ipv4Addr::LOCALHOST, Some("http://controller.test")),
        ] {
            let mut request = request_with_peer(
                "POST",
                "/api/v1/local/consent/setup-target/handoff",
                IpAddr::V4(peer),
                origin,
                Body::from(r#"{"expected_input_owner":"setup-source"}"#),
            );
            request.headers_mut().insert(
                header::AUTHORIZATION,
                header::HeaderValue::from_static("Bearer secret-token"),
            );
            let response = app.clone().oneshot(request).await.unwrap();
            assert_eq!(response.status(), StatusCode::FORBIDDEN);
        }
    }

    #[tokio::test]
    async fn token_guard_requires_bearer_for_sessions() {
        let app = router_with_token(backend(), Some("secret-token".to_owned()));
        let health = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/v1/health")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(health.status(), StatusCode::OK);

        let denied = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/v1/sessions")
                    .header("content-type", "application/json")
                    .body(Body::from("{}"))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(denied.status(), StatusCode::UNAUTHORIZED);

        let allowed = app
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri("/api/v1/sessions")
                    .header("authorization", "Bearer secret-token")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(allowed.status(), StatusCode::OK);
    }

    struct FakeCaptureSink {
        report: CaptureReport,
        ppm: Option<Vec<u8>>,
    }

    impl ClientCaptureSink for FakeCaptureSink {
        fn capture_report(&self, _session_id: &ozma_protocol::SessionId) -> Option<CaptureReport> {
            Some(self.report.clone())
        }

        fn capture_frame_ppm(&self, _session_id: &ozma_protocol::SessionId) -> Option<Vec<u8>> {
            self.ppm.clone()
        }
    }

    fn capture_spec() -> SessionSpec {
        SessionSpec {
            client_id: ClientId::new("browser-1"),
            principal: "alice".into(),
            tracks: Vec::new(),
            audio: Default::default(),
            input: Default::default(),
            privacy: Default::default(),
            transport: Default::default(),
            quality: None,
            ttl_seconds: 60,
        }
    }

    fn capture_report_fixture() -> CaptureReport {
        CaptureReport {
            video: crate::state::CaptureVideoStats {
                started: true,
                packets: 12,
                frames: 10,
                bytes: 1_234,
                width: 1280,
                height: 720,
                codec: "h264".to_owned(),
                decode_errors: 0,
                last_sequence: 9,
            },
            audio: crate::state::CaptureAudioStats {
                started: true,
                packets: 50,
                bytes: 5_000,
                samples: 48_000,
                decode_errors: 0,
            },
        }
    }

    #[tokio::test]
    async fn capture_endpoints_report_json_and_ppm() {
        let backend: Backend = Arc::new(crate::state::MemoryBackend::fake());
        let session = backend.create_session(capture_spec()).unwrap();
        let ppm = b"P6\n2 2\n255\n\x00\x01\x02\x03\x04\x05\x06\x07\x08\x09\x0a\x0b".to_vec();
        let sink = Arc::new(FakeCaptureSink {
            report: capture_report_fixture(),
            ppm: Some(ppm.clone()),
        });
        let app = router_with_sinks(backend, None, Some(sink), None);

        let response = app
            .clone()
            .oneshot(request_with_peer(
                "GET",
                format!("/api/v1/sessions/{}/capture", session.id),
                IpAddr::V4(Ipv4Addr::LOCALHOST),
                Some("http://127.0.0.1:3000"),
                Body::empty(),
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let json = body_json(response).await;
        assert_eq!(json["video"]["started"], true);
        assert_eq!(json["video"]["packets"], 12);
        assert_eq!(json["video"]["frames"], 10);
        assert_eq!(json["video"]["bytes"], 1_234);
        assert_eq!(json["video"]["width"], 1280);
        assert_eq!(json["video"]["height"], 720);
        assert_eq!(json["video"]["codec"], "h264");
        assert_eq!(json["video"]["decode_errors"], 0);
        assert_eq!(json["video"]["last_sequence"], 9);
        assert_eq!(json["audio"]["samples"], 48_000);

        let response = app
            .oneshot(request_with_peer(
                "GET",
                format!("/api/v1/sessions/{}/capture/frame.ppm", session.id),
                IpAddr::V4(Ipv4Addr::LOCALHOST),
                Some("http://127.0.0.1:3000"),
                Body::empty(),
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let body = response.into_body().collect().await.unwrap().to_bytes();
        assert_eq!(body.as_ref(), ppm.as_slice());
    }

    #[tokio::test]
    async fn capture_endpoints_are_404_until_a_frame_and_are_bearer_guarded() {
        let backend: Backend = Arc::new(crate::state::MemoryBackend::fake());
        let session = backend.create_session(capture_spec()).unwrap();
        let sink = Arc::new(FakeCaptureSink {
            report: CaptureReport::default(),
            ppm: None,
        });
        let app = router_with_sinks(backend, None, Some(sink), Some("secret-token".to_owned()));

        let denied = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri(format!("/api/v1/sessions/{}/capture", session.id))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(denied.status(), StatusCode::UNAUTHORIZED);

        let missing_frame = app
            .oneshot(
                Request::builder()
                    .uri(format!("/api/v1/sessions/{}/capture/frame.ppm", session.id))
                    .header("authorization", "Bearer secret-token")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(missing_frame.status(), StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn unknown_session_is_a_structured_404() {
        let app = router(backend());
        let response = app
            .oneshot(request_with_peer(
                "GET",
                "/api/v1/sessions/nope",
                IpAddr::V4(Ipv4Addr::LOCALHOST),
                Some("http://127.0.0.1:3000"),
                Body::empty(),
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
        let json = body_json(response).await;
        assert_eq!(json["ok"], false);
        assert_eq!(json["error"]["code"], "not_found");
    }
}
