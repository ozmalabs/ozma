// SPDX-License-Identifier: AGPL-3.0-only
//! The core node routes: `reserved_routes` of `capabilities/core/core.json`
//! in the `nodes` and `tokens` groups (C0 `route_category`), with the scope
//! of each method from the core route table. `POST /nodes/{id}/activate` is
//! the `focus` group (C3) and is not served here.
//!
//! Status codes and bodies follow `controller/api.py`; the differences are
//! the D-fixes listed in [`super`]. Auth is a shim: an [`Authenticator`]
//! names the caller (C1 replaces it) and the route's scope is checked here.

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use axum::body::Bytes;
use axum::extract::{ConnectInfo, Path, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post, put};
use axum::{Json, Router};
use serde_json::{json, Map, Value};

use super::auth::{Authenticator, Principal, Scope};
use super::node_api::{node_api_url, NodeHttp, NodeHttpRequest};
use super::registration::{RegisterRequest, RequestError, ValidationIssue};
use super::registry::{HeartbeatToken, NodeError, NodeRegistry};
use super::info::NodeInfo;
use super::protocol::{PROTOCOL_MAJOR, PROTOCOL_MINOR};

/// Route table served by [`router`]: method, axum path, scope (`None` = `auth: none`).
pub const ROUTES: &[(&str, &str, Option<Scope>)] = &[
    ("GET", "/api/v1/nodes", Some(Scope::Read)),
    ("POST", "/api/v1/nodes/heartbeat", None),
    ("POST", "/api/v1/nodes/register", None),
    ("GET", "/api/v1/nodes/{node_id}", Some(Scope::Read)),
    ("PUT", "/api/v1/nodes/{node_id}/machine_class", Some(Scope::Write)),
    ("GET", "/api/v1/nodes/{node_id}/owner", Some(Scope::Read)),
    ("PUT", "/api/v1/nodes/{node_id}/owner", Some(Scope::Write)),
    ("GET", "/api/v1/nodes/{node_id}/seats", Some(Scope::Read)),
    ("PUT", "/api/v1/nodes/{node_id}/seats", Some(Scope::Write)),
    ("GET", "/api/v1/nodes/{node_id}/session-availability", Some(Scope::Read)),
    ("POST", "/api/v1/nodes/{node_id}/sessions", Some(Scope::Write)),
    ("GET", "/api/v1/nodes/{node_id}/sessions/{session_id}", Some(Scope::Read)),
    ("POST", "/api/v1/nodes/{node_id}/sessions/{session_id}/start", Some(Scope::Write)),
    ("POST", "/api/v1/nodes/{node_id}/sessions/{session_id}/stop", Some(Scope::Write)),
    ("POST", "/api/v1/nodes/{node_id}/setup-plans", Some(Scope::Write)),
    ("POST", "/api/v1/nodes/{node_id}/setup-plans/{plan_id}/accept", Some(Scope::Write)),
    ("GET", "/api/v1/nodes/{node_id}/sharing", Some(Scope::Read)),
    ("POST", "/api/v1/nodes/{node_id}/sharing", Some(Scope::Write)),
    ("PUT", "/api/v1/nodes/{node_id}/sharing/{user_id}", Some(Scope::Write)),
    ("DELETE", "/api/v1/nodes/{node_id}/sharing/{user_id}", Some(Scope::Write)),
    ("GET", "/api/v1/nodes/{node_id}/token", Some(Scope::Read)),
    ("PUT", "/api/v1/nodes/{node_id}/token", Some(Scope::Write)),
    ("DELETE", "/api/v1/nodes/{node_id}/token", Some(Scope::Write)),
];

/// Keys a `node.registration.response` contributor may add (contract.md).
pub const REGISTRATION_RESPONSE_KEYS: &[&str] = &[
    "turn_credentials",
    "mesh_ca_certificate",
    "mesh_ca_chain",
    "mesh_ca_trust_mode",
    "mesh_ca_fingerprint",
    "mesh_ca_serial",
    "mesh_ca_not_after",
    // Minor 4 (K-core.5, MC-REG-METHOD).
    "mesh_ca_expires_at",
    "previous_ca_not_after",
];

/// Input to a `node.registration.response` contributor.
#[derive(Debug, Clone)]
pub struct RegistrationContext {
    pub node_id: String,
    pub mesh_node_id: String,
    pub mesh_ca_csr: Option<String>,
    pub mesh_enrollment_token: Option<String>,
}

/// A capability's contribution to the registration response (extension
/// point `node.registration.response`). A failure, a timeout or a key
/// outside [`REGISTRATION_RESPONSE_KEYS`] drops only that contribution.
#[async_trait]
pub trait RegistrationContributor: Send + Sync {
    fn name(&self) -> &str;
    async fn contribute(&self, ctx: &RegistrationContext) -> Result<Map<String, Value>, String>;
}

/// Shared state of the node routes.
#[derive(Clone)]
pub struct NodesHttp {
    pub registry: Arc<NodeRegistry>,
    pub auth: Arc<dyn Authenticator>,
    pub node_http: Arc<dyn NodeHttp>,
    pub contributors: Arc<Vec<Arc<dyn RegistrationContributor>>>,
    pub contributor_timeout: Duration,
}

impl NodesHttp {
    pub fn new(registry: Arc<NodeRegistry>, auth: Arc<dyn Authenticator>, node_http: Arc<dyn NodeHttp>) -> Self {
        NodesHttp {
            registry,
            auth,
            node_http,
            contributors: Arc::new(Vec::new()),
            contributor_timeout: Duration::from_secs(2),
        }
    }

    /// Resolve the caller and check `required` (Python auth middleware plus
    /// `_require_scope`). 401 and 403 bodies match Python.
    #[allow(clippy::result_large_err)]
    pub fn authorize(&self, headers: &HeaderMap, source_ip: &str, required: Scope) -> Result<Principal, Response> {
        if !self.auth.enabled() {
            return Ok(Principal::unauthenticated_all(source_ip));
        }
        match self.auth.authenticate_request(headers, source_ip) {
            None => Err((
                StatusCode::UNAUTHORIZED,
                Json(json!({"error": "Authentication required", "auth_enabled": true})),
            )
                .into_response()),
            Some(p) if !p.has(required) => Err(error_response(&NodeError::coded(
                403,
                "insufficient_scope",
                &format!("Scope '{}' required", required.as_str()),
            ))),
            Some(p) => Ok(p),
        }
    }
}

/// Serialize a [`NodeError`].
pub fn error_response(e: &NodeError) -> Response {
    let status = StatusCode::from_u16(e.status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    (status, Json(e.body.clone())).into_response()
}

fn ok(body: Value) -> Response {
    (StatusCode::OK, Json(body)).into_response()
}

fn source_ip(ci: &Option<ConnectInfo<SocketAddr>>) -> String {
    ci.as_ref().map(|c| c.0.ip().to_string()).unwrap_or_else(|| "127.0.0.1".into())
}

fn json_invalid() -> Response {
    error_response(&NodeError::validation(&[ValidationIssue {
        loc: vec!["body".into(), "0".into()],
        msg: "JSON decode error".into(),
        kind: "json_invalid",
    }]))
}

fn body_missing() -> Response {
    error_response(&NodeError::validation(&[ValidationIssue {
        loc: vec!["body".into()],
        msg: "Field required".into(),
        kind: "missing",
    }]))
}

fn not_a_dict() -> Response {
    error_response(&NodeError::validation(&[ValidationIssue {
        loc: vec!["body".into()],
        msg: "Input should be a valid dictionary".into(),
        kind: "dict_type",
    }]))
}

/// A JSON body (`None` when empty). 422 on invalid JSON.
#[allow(clippy::result_large_err)]
fn parse_json(bytes: &Bytes) -> Result<Option<Value>, Response> {
    if bytes.iter().all(u8::is_ascii_whitespace) {
        return Ok(None);
    }
    serde_json::from_slice(bytes).map(Some).map_err(|_| json_invalid())
}

/// A required JSON object (FastAPI `body: dict`).
#[allow(clippy::result_large_err)]
fn object_body(bytes: &Bytes) -> Result<Map<String, Value>, Response> {
    match parse_json(bytes)? {
        None => Err(body_missing()),
        Some(Value::Object(m)) => Ok(m),
        Some(_) => Err(not_a_dict()),
    }
}

/// An optional JSON object (FastAPI `body: dict | None = None`).
#[allow(clippy::result_large_err)]
fn optional_object_body(bytes: &Bytes) -> Result<Option<Map<String, Value>>, Response> {
    match parse_json(bytes)? {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Object(m)) => Ok(Some(m)),
        Some(_) => Err(not_a_dict()),
    }
}

async fn blocking<R, F>(registry: &Arc<NodeRegistry>, f: F) -> R
where
    R: Send + 'static,
    F: FnOnce(&NodeRegistry) -> R + Send + 'static,
{
    let reg = registry.clone();
    match tokio::task::spawn_blocking(move || f(&reg)).await {
        Ok(r) => r,
        Err(e) => std::panic::resume_unwind(e.into_panic()),
    }
}

macro_rules! authorize {
    ($st:expr, $headers:expr, $ci:expr, $scope:expr) => {
        match $st.authorize(&$headers, &source_ip(&$ci), $scope) {
            Ok(p) => p,
            Err(r) => return r,
        }
    };
}

macro_rules! try_resp {
    ($e:expr) => {
        match $e {
            Ok(v) => v,
            Err(r) => return r,
        }
    };
}

macro_rules! try_node {
    ($e:expr) => {
        match $e {
            Ok(v) => v,
            Err(e) => return error_response(&e),
        }
    };
}

/// The node routes. Serve with `into_make_service_with_connect_info::<SocketAddr>()`
/// so session identities carry the caller address.
pub fn router(state: NodesHttp) -> Router {
    Router::new()
        .route("/api/v1/nodes", get(list_nodes))
        .route("/api/v1/nodes/heartbeat", post(heartbeat))
        .route("/api/v1/nodes/register", post(register))
        .route("/api/v1/nodes/:node_id", get(get_node))
        .route("/api/v1/nodes/:node_id/machine_class", put(set_machine_class))
        .route("/api/v1/nodes/:node_id/owner", get(get_owner).put(set_owner))
        .route("/api/v1/nodes/:node_id/seats", get(get_seats).put(set_seats))
        .route("/api/v1/nodes/:node_id/session-availability", get(session_availability))
        .route("/api/v1/nodes/:node_id/sessions", post(create_session))
        .route("/api/v1/nodes/:node_id/sessions/:session_id", get(get_session))
        .route("/api/v1/nodes/:node_id/sessions/:session_id/start", post(start_session))
        .route("/api/v1/nodes/:node_id/sessions/:session_id/stop", post(stop_session))
        .route("/api/v1/nodes/:node_id/setup-plans", post(setup_plan))
        .route("/api/v1/nodes/:node_id/setup-plans/:plan_id/accept", post(accept_setup_plan))
        .route("/api/v1/nodes/:node_id/sharing", get(get_sharing).post(add_sharing))
        .route(
            "/api/v1/nodes/:node_id/sharing/:user_id",
            put(update_sharing).delete(revoke_sharing),
        )
        .route(
            "/api/v1/nodes/:node_id/token",
            get(get_token).put(put_token).delete(delete_token),
        )
        .with_state(state)
}

// ── Registration and heartbeat ──────────────────────────────────────────────

async fn register(State(st): State<NodesHttp>, headers: HeaderMap, body: Bytes) -> Response {
    let value = match try_resp!(parse_json(&body)) {
        Some(v) => v,
        None => return body_missing(),
    };
    let req = match RegisterRequest::from_json(&value) {
        Ok(r) => r,
        Err(RequestError::Validation(issues)) => return error_response(&NodeError::validation(&issues)),
        Err(e) => return error_response(&request_error(e)),
    };
    let reg = match req.to_registration() {
        Ok(r) => r,
        Err(e) => return error_response(&request_error(e)),
    };
    let bearer = headers
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .and_then(|h| h.strip_prefix("Bearer "))
        .map(|t| t.trim().to_string());
    let auth_enabled = st.registry.config().auth_enabled;
    let outcome = try_node!(blocking(&st.registry, move |r| r.register(reg, bearer.as_deref())).await);
    tracing::info!(node_id = %outcome.node.id, host = %outcome.node.host, "direct registration");
    let mut resp = Map::new();
    resp.insert("ok".into(), json!(true));
    resp.insert("node".into(), Value::Object(outcome.node.legacy_dict()));
    if auth_enabled {
        if let Some(token) = outcome.enrollment_token {
            resp.insert("node_enrollment_token".into(), json!(token));
            resp.insert("node_enrollment_token_returned_once".into(), json!(true));
        }
        resp.insert("node_enrollment_token_required".into(), json!(true));
    }
    let ctx = RegistrationContext {
        node_id: req.id.clone(),
        mesh_node_id: if req.mesh_node_id.is_empty() { req.id.trim().to_string() } else { req.mesh_node_id.clone() },
        mesh_ca_csr: Some(req.mesh_ca_csr.trim().to_string()).filter(|s| !s.is_empty()),
        mesh_enrollment_token: Some(req.mesh_enrollment_token.trim().to_string()).filter(|s| !s.is_empty()),
    };
    for c in st.contributors.iter() {
        match tokio::time::timeout(st.contributor_timeout, c.contribute(&ctx)).await {
            Ok(Ok(extra)) => {
                for (k, v) in extra {
                    if REGISTRATION_RESPONSE_KEYS.contains(&k.as_str()) {
                        resp.insert(k, v);
                    } else {
                        tracing::warn!(contributor = c.name(), key = %k, "registration contribution key not allowed");
                    }
                }
            }
            Ok(Err(code)) => tracing::warn!(contributor = c.name(), %code, "registration contribution dropped"),
            Err(_) => tracing::warn!(contributor = c.name(), "registration contribution timed out"),
        }
    }
    ok(Value::Object(resp))
}

fn request_error(e: RequestError) -> NodeError {
    match e {
        RequestError::Validation(issues) => NodeError::validation(&issues),
        RequestError::Field { code, message } => NodeError::coded(400, code, &message),
        RequestError::UnsupportedProtocol { major, minor } => NodeError::coded(
            400,
            "unsupported_protocol",
            &format!("Node protocol {major}.{minor} is not compatible with {PROTOCOL_MAJOR}.{PROTOCOL_MINOR}"),
        ),
    }
}

/// Header naming what the node should do about a rejected heartbeat.
pub const NODE_ACTION_HEADER: &str = "ozma-node-action";

/// `POST /api/v1/nodes/heartbeat` (`auth: none`).
///
/// N3: the node sends its resolved controller token as `Authorization:
/// Bearer`. With auth on, the verdict of [`NodeRegistry::heartbeat_with_bearer`]
/// decides the answer; the heartbeat counts for liveness in every case:
///
/// | bearer | answer |
/// |---|---|
/// | none, or auth off, or the node has no token | 200 `{"ok": true}` (the token is not confirmed) |
/// | the node's active token | 200 `{"ok": true}` |
/// | any, and the node's token is revoked | 401 `node_token_revoked`, `ozma-node-action: drop-token` |
/// | not the node's active token | 401 `node_credential_required`, `ozma-node-action: drop-token` |
///
/// An unknown node gets 404 and `ozma-node-action: register`, whatever the bearer.
async fn heartbeat(State(st): State<NodesHttp>, headers: HeaderMap, body: Bytes) -> Response {
    let obj = try_resp!(object_body(&body));
    let node_id = match obj.get("node_id") {
        None => String::new(),
        Some(Value::String(s)) => s.clone(),
        // D7: Python 500s on an unhashable node_id.
        Some(_) => {
            return error_response(&NodeError::validation(&[ValidationIssue {
                loc: vec!["body".into(), "node_id".into()],
                msg: "Input should be a valid string".into(),
                kind: "string_type",
            }]))
        }
    };
    let bearer = headers
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .and_then(|h| h.strip_prefix("Bearer "))
        .map(|t| t.trim().to_string());
    let rejected = |code: &str, message: &str| {
        let mut r = error_response(&NodeError::coded(401, code, message));
        r.headers_mut().insert(NODE_ACTION_HEADER, HeaderValue::from_static("drop-token"));
        r
    };
    match blocking(&st.registry, move |r| r.heartbeat_with_bearer(&node_id, bearer.as_deref())).await {
        Ok(HeartbeatToken::NotChecked | HeartbeatToken::Valid) => ok(json!({"ok": true})),
        Ok(HeartbeatToken::Revoked) => rejected(
            "node_token_revoked",
            "the node's token is revoked; drop it. An administrator must rotate it to issue a new one",
        ),
        Ok(HeartbeatToken::Mismatch) => rejected(
            "node_credential_required",
            "the heartbeat's bearer is not the node's current token; drop it",
        ),
        Err(e) => {
            // The node is not registered (removed, or never known): ask it to
            // register again. The registry persists, so a controller restart
            // alone does not cause this.
            let mut r = error_response(&e);
            r.headers_mut().insert(NODE_ACTION_HEADER, HeaderValue::from_static("register"));
            r
        }
    }
}

// ── Node list and detail ────────────────────────────────────────────────────

async fn list_nodes(State(st): State<NodesHttp>, headers: HeaderMap, ci: Option<ConnectInfo<SocketAddr>>) -> Response {
    authorize!(st, headers, ci, Scope::Read);
    let (nodes, active) = st.registry.list();
    let nodes: Vec<Value> = nodes.iter().map(|n| Value::Object(n.api_dict(active.as_deref()))).collect();
    ok(json!({"nodes": nodes, "active_node_id": active}))
}

async fn get_node(
    State(st): State<NodesHttp>,
    headers: HeaderMap,
    ci: Option<ConnectInfo<SocketAddr>>,
    Path(node_id): Path<String>,
) -> Response {
    authorize!(st, headers, ci, Scope::Read);
    let active = st.registry.focus().active_node_id;
    match st.registry.get(&node_id) {
        Some(n) => ok(Value::Object(n.api_dict(active.as_deref()))),
        None => error_response(&NodeError::not_found()),
    }
}

// ── Tokens ──────────────────────────────────────────────────────────────────

fn metadata_body(st: &NodesHttp, meta: &super::TokenMetadata, extra: Value) -> Value {
    let mut m = meta.to_json();
    m.insert("fallback_configured".into(), json!(st.registry.fallback_configured()));
    if let Value::Object(e) = extra {
        m.extend(e);
    }
    Value::Object(m)
}

async fn get_token(
    State(st): State<NodesHttp>,
    headers: HeaderMap,
    ci: Option<ConnectInfo<SocketAddr>>,
    Path(node_id): Path<String>,
) -> Response {
    authorize!(st, headers, ci, Scope::Read);
    let meta = try_node!(st.registry.token_metadata(&node_id));
    ok(metadata_body(&st, &meta, json!({})))
}

async fn put_token(
    State(st): State<NodesHttp>,
    headers: HeaderMap,
    ci: Option<ConnectInfo<SocketAddr>>,
    Path(node_id): Path<String>,
    body: Bytes,
) -> Response {
    let principal = authorize!(st, headers, ci, Scope::Write);
    let body = try_resp!(optional_object_body(&body));
    let supplied = match body.as_ref().and_then(|b| b.get("token")) {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) => Some(s.clone()),
        Some(_) => {
            try_node!(st.registry.token_metadata(&node_id));
            return error_response(&NodeError::detail(400, "token must be a string"));
        }
    };
    let id = node_id.clone();
    let outcome = try_node!(
        blocking(&st.registry, move |r| r.rotate_token(&id, supplied.as_deref(), &principal)).await
    );
    let mut extra = json!({"ok": true, "node_id": node_id, "rotated": true, "changed": outcome.changed});
    if let Some(token) = outcome.generated {
        extra["token"] = json!(token);
        extra["token_returned_once"] = json!(true);
        extra["notice"] =
            json!("Store this token on the node now; it is not returned again. Treat controller responses as sensitive.");
    }
    tracing::info!(%node_id, "rotated node token");
    ok(metadata_body(&st, &outcome.metadata, extra))
}

async fn delete_token(
    State(st): State<NodesHttp>,
    headers: HeaderMap,
    ci: Option<ConnectInfo<SocketAddr>>,
    Path(node_id): Path<String>,
) -> Response {
    authorize!(st, headers, ci, Scope::Write);
    let id = node_id.clone();
    let (cleared, meta) = try_node!(blocking(&st.registry, move |r| r.revoke_token(&id)).await);
    tracing::info!(%node_id, "revoked node token");
    ok(metadata_body(&st, &meta, json!({"ok": true, "node_id": node_id, "cleared": cleared})))
}

// ── Controller-owned fields ─────────────────────────────────────────────────

fn require_node(st: &NodesHttp, node_id: &str) -> Result<NodeInfo, NodeError> {
    st.registry.get(node_id).ok_or_else(NodeError::not_found)
}

async fn set_machine_class(
    State(st): State<NodesHttp>,
    headers: HeaderMap,
    ci: Option<ConnectInfo<SocketAddr>>,
    Path(node_id): Path<String>,
    body: Bytes,
) -> Response {
    authorize!(st, headers, ci, Scope::Write);
    let body = try_resp!(object_body(&body));
    try_node!(require_node(&st, &node_id));
    let mc = body.get("machine_class").and_then(Value::as_str).unwrap_or("").to_string();
    let (id, m) = (node_id.clone(), mc.clone());
    try_node!(blocking(&st.registry, move |r| r.set_machine_class(&id, &m)).await);
    ok(json!({"ok": true, "node_id": node_id, "machine_class": mc}))
}

async fn get_seats(
    State(st): State<NodesHttp>,
    headers: HeaderMap,
    ci: Option<ConnectInfo<SocketAddr>>,
    Path(node_id): Path<String>,
) -> Response {
    authorize!(st, headers, ci, Scope::Read);
    let n = try_node!(require_node(&st, &node_id));
    ok(json!({"node_id": node_id, "seat_count": n.seat_count, "seat_config": n.seat_config}))
}

async fn set_seats(
    State(st): State<NodesHttp>,
    headers: HeaderMap,
    ci: Option<ConnectInfo<SocketAddr>>,
    Path(node_id): Path<String>,
    body: Bytes,
) -> Response {
    let principal = authorize!(st, headers, ci, Scope::Write);
    let body = try_resp!(object_body(&body));
    let id = node_id.clone();
    let (seats, config) = try_node!(blocking(&st.registry, move |r| r.set_seats(&id, &body, &principal)).await);
    ok(json!({"ok": true, "node_id": node_id, "seat_count": seats, "seat_config": config}))
}

async fn get_owner(
    State(st): State<NodesHttp>,
    headers: HeaderMap,
    ci: Option<ConnectInfo<SocketAddr>>,
    Path(node_id): Path<String>,
) -> Response {
    authorize!(st, headers, ci, Scope::Read);
    let n = try_node!(require_node(&st, &node_id));
    ok(json!({"node_id": node_id, "owner_id": n.owner_id, "parent_node_id": n.parent_node_id}))
}

async fn set_owner(
    State(st): State<NodesHttp>,
    headers: HeaderMap,
    ci: Option<ConnectInfo<SocketAddr>>,
    Path(node_id): Path<String>,
    body: Bytes,
) -> Response {
    let principal = authorize!(st, headers, ci, Scope::Write);
    let body = try_resp!(object_body(&body));
    try_node!(require_node(&st, &node_id));
    let user_id = match body.get("user_id") {
        None => String::new(),
        Some(Value::String(s)) => s.clone(),
        Some(_) => return error_response(&NodeError::detail(400, "user_id must be a string")),
    };
    let (id, u, by) = (node_id.clone(), user_id.clone(), principal.user_id_or_admin());
    try_node!(blocking(&st.registry, move |r| r.set_owner(&id, &u, &by)).await);
    ok(json!({"ok": true, "node_id": node_id, "owner_id": user_id}))
}

async fn get_sharing(
    State(st): State<NodesHttp>,
    headers: HeaderMap,
    ci: Option<ConnectInfo<SocketAddr>>,
    Path(node_id): Path<String>,
) -> Response {
    authorize!(st, headers, ci, Scope::Read);
    let n = try_node!(require_node(&st, &node_id));
    let shares: Vec<Value> = n
        .shared_with
        .iter()
        .map(|u| json!({"user_id": u, "permission": n.share_permissions.get(u).cloned().unwrap_or(json!("use"))}))
        .collect();
    ok(json!({"node_id": node_id, "owner_id": n.owner_id, "shares": shares}))
}

async fn add_sharing(
    State(st): State<NodesHttp>,
    headers: HeaderMap,
    ci: Option<ConnectInfo<SocketAddr>>,
    Path(node_id): Path<String>,
    body: Bytes,
) -> Response {
    let principal = authorize!(st, headers, ci, Scope::Write);
    let body = try_resp!(object_body(&body));
    try_node!(require_node(&st, &node_id));
    let user_id = match body.get("user_id") {
        Some(Value::String(s)) if !s.is_empty() => s.clone(),
        _ => return error_response(&NodeError::detail(400, "user_id is required")),
    };
    let permission = match body.get("permission") {
        None => "use".to_string(),
        Some(Value::String(s)) => s.clone(),
        Some(_) => return error_response(&NodeError::detail(400, "permission must be use, manage, or admin")),
    };
    let (id, u, p) = (node_id.clone(), user_id.clone(), permission.clone());
    try_node!(blocking(&st.registry, move |r| r.share(&id, &u, &p, &principal)).await);
    ok(json!({"ok": true, "node_id": node_id, "user_id": user_id, "permission": permission}))
}

async fn update_sharing(
    State(st): State<NodesHttp>,
    headers: HeaderMap,
    ci: Option<ConnectInfo<SocketAddr>>,
    Path((node_id, user_id)): Path<(String, String)>,
    body: Bytes,
) -> Response {
    let principal = authorize!(st, headers, ci, Scope::Write);
    let body = try_resp!(object_body(&body));
    let permission = body.get("permission").cloned().unwrap_or(json!(""));
    let (id, u) = (node_id.clone(), user_id.clone());
    let p = try_node!(blocking(&st.registry, move |r| r.update_share(&id, &u, &permission, &principal)).await);
    ok(json!({"ok": true, "node_id": node_id, "user_id": user_id, "permission": p}))
}

async fn revoke_sharing(
    State(st): State<NodesHttp>,
    headers: HeaderMap,
    ci: Option<ConnectInfo<SocketAddr>>,
    Path((node_id, user_id)): Path<(String, String)>,
) -> Response {
    let principal = authorize!(st, headers, ci, Scope::Write);
    let (id, u) = (node_id.clone(), user_id.clone());
    try_node!(blocking(&st.registry, move |r| r.unshare(&id, &u, &principal)).await);
    ok(json!({"ok": true, "node_id": node_id, "user_id": user_id}))
}

// ── Native sessions and Setup plans (proxied to the node HTTP API) ──────────

const SESSION_SPEC_FIELDS: &[&str] = &["tracks", "audio", "input", "privacy", "transport", "ttl_seconds", "quality"];
const SESSION_TRACK_FIELDS: &[&str] = &["track_id", "kind", "source_id", "display", "format", "mode", "hdr"];
const SESSION_AUDIO_FIELDS: &[&str] = &["enabled", "mic", "format"];
const SESSION_QUALITY_FIELDS: &[&str] = &["max_fps", "max_bitrate_kbps"];
const SESSION_INPUT_FIELDS: &[&str] = &["keyboard", "pointer", "gamepad", "touch", "pen", "clipboard", "owner_only"];
const SESSION_PRIVACY_FIELDS: &[&str] = &["local_display", "consent", "indicate", "disconnect_on_local_unlock"];
const NOT_READY: &str =
    "This computer is not ready to accept a remote session. Its native session connection needs to be enabled first.";

fn node_auth_error(status: u16) -> String {
    format!(
        "Node rejected the controller's bearer token (HTTP {status}); configure OZMA_NODE_API_TOKEN to match the node"
    )
}

/// `_session_node`: the node, its API port, and use permission on owned nodes.
fn session_node(st: &NodesHttp, node_id: &str, p: &Principal) -> Result<NodeInfo, NodeError> {
    let node = require_node(st, node_id)?;
    if super::info::int_set(node.api_port).is_none() {
        return Err(NodeError::detail(503, "Node has no HTTP API"));
    }
    if !node.owner_id.is_empty() {
        let allowed = if p.user_id.is_empty() {
            p.has(Scope::Admin)
        } else {
            let (nodes, _) = st.registry.list();
            super::registry::check_node_permission(&node, &p.user_id, "use", &nodes)
        };
        if !allowed {
            return Err(NodeError::detail(403, "Use permission required for this node"));
        }
    }
    Ok(node)
}

fn session_identity(p: &Principal) -> (String, String) {
    let subject = if p.user_id.is_empty() {
        format!("{}:{}", p.auth_method, p.source_ip)
    } else {
        p.user_id.clone()
    };
    let client = format!("controller:{subject}");
    (subject, client)
}

/// `_proxy_node_response`: status and decoded body, 502 when unreachable.
async fn proxy(st: &NodesHttp, node: &NodeInfo, path: &str, method: &str, body: Option<Value>) -> Result<(u16, Value), NodeError> {
    let url = node_api_url(&node.host, node.api_port, path)?;
    let bearer = st.registry.node_api_token(&node.id);
    let json_body = if method == "POST" { Some(body.unwrap_or(json!({}))) } else { None };
    let r = st
        .node_http
        .send(NodeHttpRequest {
            url,
            method: method.into(),
            bearer,
            json: json_body,
            timeout: Duration::from_secs(5),
        })
        .await
        .map_err(|e| NodeError::detail(502, e.to_string()))?;
    Ok((r.status, r.body))
}

async fn transport_available(st: &NodesHttp, node: &NodeInfo) -> Result<bool, NodeError> {
    let (status, t) = proxy(st, node, "/api/v1/transport", "GET", None).await?;
    if status == 401 || status == 403 {
        return Err(NodeError::detail(502, node_auth_error(status)));
    }
    Ok(status < 400 && t.get("endpoint").and_then(Value::as_str).is_some_and(|e| !e.trim().is_empty()))
}

fn session_response(status: u16, payload: Value) -> Response {
    if status == 401 || status == 403 {
        return error_response(&NodeError::detail(502, node_auth_error(status)));
    }
    let code = StatusCode::from_u16(status).unwrap_or(StatusCode::BAD_GATEWAY);
    if status >= 400 {
        return (code, Json(payload)).into_response();
    }
    if !payload.is_object() {
        return error_response(&NodeError::detail(502, "Node returned an invalid session response"));
    }
    (code, Json(payload)).into_response()
}

fn assert_session_owner(payload: &Value, p: &Principal, allow_admin: bool) -> Result<(), NodeError> {
    let session = payload.get("session").filter(|s| s.is_object());
    let principal = session.and_then(|s| match s.get("spec") {
        Some(spec) if spec.is_object() => spec.get("principal"),
        _ => s.get("principal"),
    });
    let (expected, _) = session_identity(p);
    if principal.and_then(Value::as_str) != Some(expected.as_str()) && !(allow_admin && p.has(Scope::Admin)) {
        return Err(NodeError::detail(403, "This session belongs to another controller identity"));
    }
    Ok(())
}

fn safe_session_id(id: &str) -> Result<(), NodeError> {
    let ok = !id.is_empty()
        && id != "."
        && id != ".."
        && id.len() <= 128
        && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'_' || b == b'-');
    if ok {
        Ok(())
    } else {
        Err(NodeError::detail(400, "Invalid session id"))
    }
}

fn require_fields(body: &Map<String, Value>, name: &str, allowed: &[&str]) -> Result<(), NodeError> {
    match body.get(name) {
        None | Some(Value::Null) => Ok(()),
        Some(Value::Object(o)) => {
            let mut extra: Vec<&String> = o.keys().filter(|k| !allowed.contains(&k.as_str())).collect();
            extra.sort();
            if extra.is_empty() {
                Ok(())
            } else {
                Err(NodeError::detail(
                    400,
                    format!("Unsupported {name} fields: {}", extra.iter().map(|s| s.as_str()).collect::<Vec<_>>().join(", ")),
                ))
            }
        }
        Some(_) => Err(NodeError::detail(400, format!("{name} must be an object"))),
    }
}

/// `_validate_session_spec`: identities and grants are server-owned.
fn validate_session_spec(body: &Map<String, Value>) -> Result<Map<String, Value>, NodeError> {
    if ["client_id", "principal", "permissions", "grants"].iter().any(|k| body.contains_key(*k)) {
        return Err(NodeError::detail(
            400,
            "Session identity and permissions are derived by the controller and node",
        ));
    }
    let mut unknown: Vec<&String> = body.keys().filter(|k| !SESSION_SPEC_FIELDS.contains(&k.as_str())).collect();
    unknown.sort();
    if !unknown.is_empty() {
        return Err(NodeError::detail(
            400,
            format!("Unsupported session fields: {}", unknown.iter().map(|s| s.as_str()).collect::<Vec<_>>().join(", ")),
        ));
    }
    match body.get("tracks") {
        None | Some(Value::Null) => {}
        Some(Value::Array(tracks)) => {
            for (i, t) in tracks.iter().enumerate() {
                let Some(t) = t.as_object() else {
                    return Err(NodeError::detail(400, format!("tracks[{i}] must be an object")));
                };
                let mut extra: Vec<&String> = t.keys().filter(|k| !SESSION_TRACK_FIELDS.contains(&k.as_str())).collect();
                extra.sort();
                if !extra.is_empty() {
                    return Err(NodeError::detail(
                        400,
                        format!(
                            "Unsupported tracks[{i}] fields: {}",
                            extra.iter().map(|s| s.as_str()).collect::<Vec<_>>().join(", ")
                        ),
                    ));
                }
            }
        }
        Some(_) => return Err(NodeError::detail(400, "tracks must be an array")),
    }
    require_fields(body, "audio", SESSION_AUDIO_FIELDS)?;
    require_fields(body, "quality", SESSION_QUALITY_FIELDS)?;
    if let Some(q) = body.get("quality").and_then(Value::as_object) {
        if let Some(fps) = q.get("max_fps") {
            if !matches!(fps.as_i64(), Some(15 | 24 | 30 | 60)) {
                return Err(NodeError::detail(400, "quality.max_fps must be 15, 24, 30, or 60"));
            }
        }
        if let Some(kbps) = q.get("max_bitrate_kbps") {
            if !matches!(kbps.as_i64(), Some(1000 | 2000 | 4000)) || !kbps.is_i64() {
                return Err(NodeError::detail(400, "quality.max_bitrate_kbps must be 1000, 2000, or 4000"));
            }
        }
    }
    require_fields(body, "input", SESSION_INPUT_FIELDS)?;
    require_fields(body, "privacy", SESSION_PRIVACY_FIELDS)?;
    if let Some(t) = body.get("transport") {
        if !matches!(t.as_str(), Some("auto" | "quic" | "udp" | "tcp_interleaved" | "relay")) {
            return Err(NodeError::detail(400, "Unsupported session transport"));
        }
    }
    if let Some(ttl) = body.get("ttl_seconds") {
        if !ttl.is_i64() || !(1..=86400).contains(&ttl.as_i64().unwrap_or(0)) {
            return Err(NodeError::detail(400, "ttl_seconds must be an integer from 1 to 86400"));
        }
    }
    Ok(body.clone())
}

#[test]
fn session_quality_preserves_explicit_fps_and_leaves_omissions_alone() {
    for fps in [15, 24, 30, 60] {
        let body = serde_json::json!({"quality": {"max_fps": fps}});
        let spec = body.as_object().unwrap();
        assert_eq!(&validate_session_spec(spec).unwrap(), spec);
    }
    let body = serde_json::json!({"quality": {"max_bitrate_kbps": 2000}});
    let spec = body.as_object().unwrap();
    assert_eq!(&validate_session_spec(spec).unwrap(), spec);
    for fps in [serde_json::json!(45), serde_json::json!(60.0), serde_json::json!("60")] {
        let body = serde_json::json!({"quality": {"max_fps": fps}});
        assert!(validate_session_spec(body.as_object().unwrap()).is_err());
    }
}

async fn session_availability(
    State(st): State<NodesHttp>,
    headers: HeaderMap,
    ci: Option<ConnectInfo<SocketAddr>>,
    Path(node_id): Path<String>,
) -> Response {
    let p = authorize!(st, headers, ci, Scope::Read);
    let node = try_node!(session_node(&st, &node_id, &p));
    if try_node!(transport_available(&st, &node).await) {
        ok(json!({"available": true}))
    } else {
        ok(json!({"available": false, "message": NOT_READY}))
    }
}

async fn create_session(
    State(st): State<NodesHttp>,
    headers: HeaderMap,
    ci: Option<ConnectInfo<SocketAddr>>,
    Path(node_id): Path<String>,
    body: Bytes,
) -> Response {
    let p = authorize!(st, headers, ci, Scope::Write);
    let body = try_resp!(object_body(&body));
    let node = try_node!(session_node(&st, &node_id, &p));
    let mut spec = try_node!(validate_session_spec(&body));
    if !try_node!(transport_available(&st, &node).await) {
        return error_response(&NodeError::detail(503, NOT_READY));
    }
    let (principal, client_id) = session_identity(&p);
    spec.insert("principal".into(), json!(principal));
    spec.insert("client_id".into(), json!(client_id));
    let (status, payload) = try_node!(proxy(&st, &node, "/api/v1/sessions", "POST", Some(Value::Object(spec))).await);
    session_response(status, payload)
}

async fn get_session(
    State(st): State<NodesHttp>,
    headers: HeaderMap,
    ci: Option<ConnectInfo<SocketAddr>>,
    Path((node_id, session_id)): Path<(String, String)>,
) -> Response {
    let p = authorize!(st, headers, ci, Scope::Read);
    let node = try_node!(session_node(&st, &node_id, &p));
    try_node!(safe_session_id(&session_id));
    let (status, payload) =
        try_node!(proxy(&st, &node, &format!("/api/v1/sessions/{session_id}"), "GET", None).await);
    if status < 400 {
        try_node!(assert_session_owner(&payload, &p, true));
    }
    session_response(status, payload)
}

async fn change_session(st: NodesHttp, p: Principal, node_id: String, session_id: String, action: &str, body: Value) -> Response {
    let node = try_node!(session_node(&st, &node_id, &p));
    try_node!(safe_session_id(&session_id));
    let (status, current) =
        try_node!(proxy(&st, &node, &format!("/api/v1/sessions/{session_id}"), "GET", None).await);
    if status >= 400 {
        return session_response(status, current);
    }
    try_node!(assert_session_owner(&current, &p, true));
    let (status, mut payload) = try_node!(
        proxy(&st, &node, &format!("/api/v1/sessions/{session_id}/{action}"), "POST", Some(body)).await
    );
    if action == "start" && status < 400 && payload.get("setup").is_some_and(|s| !s.is_null() && s != &json!(false)) {
        let browser = payload
            .pointer("/offer/transports")
            .and_then(Value::as_array)
            .and_then(|ts| ts.iter().find(|t| t.get("alpn").and_then(Value::as_str) == Some("h3")).cloned());
        if let Some(browser) = browser {
            if let Ok((200, cert)) = proxy(&st, &node, "/api/v1/webtransport", "GET", None).await {
                if cert.get("fingerprint").is_some() && cert.get("fingerprint") == browser.get("certificate_fingerprint") {
                    if let Some(der) = cert.get("certificate_der_base64").filter(|v| v.is_string()) {
                        payload["browser_certificate"] = der.clone();
                    }
                }
            }
        }
    }
    session_response(status, payload)
}

async fn start_session(
    State(st): State<NodesHttp>,
    headers: HeaderMap,
    ci: Option<ConnectInfo<SocketAddr>>,
    Path((node_id, session_id)): Path<(String, String)>,
) -> Response {
    let p = authorize!(st, headers, ci, Scope::Write);
    change_session(st, p, node_id, session_id, "start", json!({})).await
}

async fn stop_session(
    State(st): State<NodesHttp>,
    headers: HeaderMap,
    ci: Option<ConnectInfo<SocketAddr>>,
    Path((node_id, session_id)): Path<(String, String)>,
) -> Response {
    let p = authorize!(st, headers, ci, Scope::Write);
    change_session(st, p, node_id, session_id, "stop", json!({"reason": "admin_terminated"})).await
}

/// Setup plans: the controller-side checks are served; plan construction
/// (`SetupPlan.from_binding`, plan store, admission) is not ported yet.
fn setup_plans_not_ported() -> Response {
    error_response(&NodeError::coded(
        501,
        "setup_plans_not_ported",
        "native Setup plans are not implemented by the Rust core yet",
    ))
}

async fn setup_plan(
    State(st): State<NodesHttp>,
    headers: HeaderMap,
    ci: Option<ConnectInfo<SocketAddr>>,
    Path(node_id): Path<String>,
    body: Bytes,
) -> Response {
    let p = authorize!(st, headers, ci, Scope::Write);
    try_resp!(object_body(&body));
    try_node!(session_node(&st, &node_id, &p));
    setup_plans_not_ported()
}

async fn accept_setup_plan(
    State(st): State<NodesHttp>,
    headers: HeaderMap,
    ci: Option<ConnectInfo<SocketAddr>>,
    Path((node_id, _plan_id)): Path<(String, String)>,
    body: Bytes,
) -> Response {
    let p = authorize!(st, headers, ci, Scope::Write);
    try_resp!(object_body(&body));
    try_node!(session_node(&st, &node_id, &p));
    setup_plans_not_ported()
}
