// SPDX-License-Identifier: AGPL-3.0-only
//! Stand-ins for routes C2 does not own, so the C0 node scenarios can run
//! end to end against the Rust node registry.
//!
//! Each stand-in mirrors only the Python behaviour the C0 scenarios record:
//!
//! | Route | Real owner | Stand-in |
//! |---|---|---|
//! | `GET /health` | core status (C1/B3 edge) | `{"status": "ok"}` |
//! | `POST /api/v1/auth/token`, `POST /api/v1/users`, `GET /api/v1/users/me` | C1 | opaque bearer tokens, Argon2id users, role scopes as `api.create_token` |
//! | `GET /api/v1/events` | core event bus (B5) | snapshot frame then every published event as `{"type": topic, ...}` |
//! | `GET /api/v1/status` | core status + automation section | node snapshot, `focus.active` scenario, the automation constants Python reports |
//! | `/api/v1/scenarios*` | automation | create, list; activate as the automation capability will: resolve the bound node, call core `focus.activate {node_id, scenario_id}` (or `set_unbound_scenario` for an unbound scenario), and publish `scenario.transitioning` / `scenario.activated` only on success |
//!
//! `POST /api/v1/nodes/{id}/activate` is the core focus route (C3,
//! `ozma_controller_core::focus::http`), not a stand-in.
//! | `GET /api/v1/turn/credentials`, `GET /api/v1/mesh/ca/revocations` | mesh-connect | node-bearer check through `NodeRegistry::node_bearer_identity`, then "not configured" |
//!
//! None of this is part of the library.

use std::collections::BTreeMap;
use std::fs;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use argon2::password_hash::{rand_core::OsRng, PasswordHash, PasswordHasher, PasswordVerifier, SaltString};
use argon2::Argon2;
use axum::body::Bytes;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{ConnectInfo, Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use ozma_controller_core::focus::{FocusError, FocusOwner};
use ozma_controller_core::nodes::clock::wall_seconds;
use ozma_controller_core::nodes::http::error_response;
use ozma_controller_core::nodes::store::atomic_write;
use ozma_controller_core::nodes::tokens::generate_token;
use ozma_controller_core::nodes::{
    Authenticator, BroadcastSink, CoreEvent, CoreEventSink, NodeError, NodeRegistry, NodesHttp, Principal, Scope,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};

const JWT_EXPIRY_SECONDS: i64 = 86400;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct User {
    pub id: String,
    pub username: String,
    pub display_name: String,
    pub email: String,
    pub role: String,
    pub created_at: f64,
    pub last_seen: f64,
    pub password_hash: String,
    pub connect_account_id: String,
}

impl User {
    fn public(&self) -> Value {
        json!({
            "id": self.id, "username": self.username, "display_name": self.display_name,
            "email": self.email, "role": self.role, "created_at": self.created_at,
            "last_seen": self.last_seen, "connect_account_id": self.connect_account_id,
        })
    }

    fn stored(&self) -> Value {
        let mut v = self.public();
        v["password_hash"] = json!(self.password_hash);
        v
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Session {
    /// User ID; empty for the legacy password-only admin.
    pub sub: String,
    pub scopes: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ScaffoldState {
    pub users: Vec<User>,
    pub users_written: bool,
    pub sessions: BTreeMap<String, Session>,
    pub scenarios: Vec<Value>,
    pub scenarios_written: bool,
}

pub struct Scaffold {
    pub path: PathBuf,
    pub state: Mutex<ScaffoldState>,
    pub auth_enabled: bool,
    pub admin_password_hash: Option<String>,
    pub events_token: Option<String>,
    pub bus: BroadcastSink,
}

fn hash_password(password: &str) -> String {
    let salt = SaltString::generate(&mut OsRng);
    Argon2::default()
        .hash_password(password.as_bytes(), &salt)
        .map(|h| h.to_string())
        .unwrap_or_default()
}

fn verify_password(password: &str, hash: &str) -> bool {
    PasswordHash::new(hash)
        .map(|h| Argon2::default().verify_password(password.as_bytes(), &h).is_ok())
        .unwrap_or(false)
}

fn uuid4() -> String {
    let mut b = [0u8; 16];
    getrandom::getrandom(&mut b).expect("OS random source");
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    let h: String = b.iter().map(|x| format!("{x:02x}")).collect();
    format!("{}-{}-{}-{}-{}", &h[0..8], &h[8..12], &h[12..16], &h[16..20], &h[20..32])
}

fn role_scopes(role: &str) -> Vec<String> {
    match role {
        "owner" => vec!["read".into(), "write".into(), "admin".into()],
        "guest" => vec!["read".into()],
        _ => vec!["read".into(), "write".into()],
    }
}

impl Scaffold {
    pub fn open(
        path: PathBuf,
        auth_enabled: bool,
        admin_password: Option<&str>,
        events_token: Option<String>,
        bus: BroadcastSink,
    ) -> std::io::Result<Self> {
        let mut state: ScaffoldState = match fs::read(&path) {
            Ok(raw) => serde_json::from_slice(&raw).map_err(std::io::Error::other)?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => ScaffoldState::default(),
            Err(e) => return Err(e),
        };
        let admin_password_hash = admin_password.filter(|p| !p.is_empty()).map(hash_password);
        // controller/main.py: first boot with an admin password migrates it
        // to an `admin` owner user.
        if auth_enabled && state.users.is_empty() {
            if let Some(hash) = &admin_password_hash {
                let now = wall_seconds();
                state.users.push(User {
                    id: uuid4(),
                    username: "admin".into(),
                    display_name: "Admin".into(),
                    email: String::new(),
                    role: "owner".into(),
                    created_at: now,
                    last_seen: now,
                    password_hash: hash.clone(),
                    connect_account_id: String::new(),
                });
                state.users_written = true;
            }
        }
        let s = Scaffold {
            path,
            state: Mutex::new(state),
            auth_enabled,
            admin_password_hash,
            events_token,
            bus,
        };
        s.save(&s.lock())?;
        Ok(s)
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, ScaffoldState> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn save(&self, st: &ScaffoldState) -> std::io::Result<()> {
        if let Some(dir) = self.path.parent() {
            fs::create_dir_all(dir)?;
        }
        atomic_write(&self.path, &serde_json::to_vec_pretty(st)?, 0o600)
    }

    fn publish(&self, topic: &str, data: Value) {
        let data = match data {
            Value::Object(m) => m,
            _ => Map::new(),
        };
        self.bus.publish(&CoreEvent {
            topic: topic.into(),
            data,
        });
    }

    /// Python-layout entries for files the scaffold stands in for.
    pub fn python_entries(&self, out: &mut Map<String, Value>) {
        let st = self.lock();
        if st.users_written {
            let users: Vec<Value> = st.users.iter().map(User::stored).collect();
            out.insert("users.json".into(), json!({"mode": "0600", "json": {"users": users}}));
            out.insert("users.json.lock".into(), json!({"lock": true, "mode": "0600"}));
        }
        if st.scenarios_written {
            out.insert(
                "scenarios.json".into(),
                json!({"mode": "0644", "json": {"scenarios": st.scenarios}}),
            );
        }
    }
}

impl Authenticator for Scaffold {
    fn enabled(&self) -> bool {
        self.auth_enabled
    }

    fn authenticate_bearer(&self, token: &str, source_ip: &str) -> Option<Principal> {
        if self.events_token.as_deref() == Some(token) && !token.is_empty() {
            return Some(Principal {
                user_id: String::new(),
                scopes: vec![Scope::Read],
                auth_method: "static".into(),
                source_ip: source_ip.into(),
            });
        }
        let st = self.lock();
        let s = st.sessions.get(token)?;
        Some(Principal {
            user_id: s.sub.clone(),
            scopes: s.scopes.iter().filter_map(|x| Scope::parse(x)).collect(),
            auth_method: "jwt".into(),
            source_ip: source_ip.into(),
        })
    }
}

#[derive(Clone)]
pub struct App {
    pub nodes: NodesHttp,
    pub registry: Arc<NodeRegistry>,
    pub focus: Arc<FocusOwner>,
    pub scaffold: Arc<Scaffold>,
    pub bus: BroadcastSink,
}

fn ip(ci: &Option<ConnectInfo<SocketAddr>>) -> String {
    ci.as_ref().map(|c| c.0.ip().to_string()).unwrap_or_else(|| "127.0.0.1".into())
}

fn ok(v: Value) -> Response {
    (StatusCode::OK, Json(v)).into_response()
}

macro_rules! auth {
    ($app:expr, $h:expr, $ci:expr, $scope:expr) => {
        match $app.nodes.authorize(&$h, &ip(&$ci), $scope) {
            Ok(p) => p,
            Err(r) => return r,
        }
    };
}

pub fn routes(app: App) -> Router {
    Router::new()
        .route("/health", get(|| async { Json(json!({"status": "ok"})) }))
        .route("/api/v1/auth/token", post(login))
        .route("/api/v1/users", post(create_user))
        .route("/api/v1/users/me", get(me))
        .route("/api/v1/status", get(status))
        .route("/api/v1/events", get(events_ws))
        .route("/api/v1/scenarios", get(list_scenarios).post(create_scenario))
        .route("/api/v1/scenarios/:scenario_id/activate", post(activate_scenario))
        .route("/api/v1/turn/credentials", get(turn_credentials))
        .route("/api/v1/mesh/ca/revocations", get(mesh_revocations))
        .with_state(app)
}

fn body_object(bytes: &Bytes) -> Option<Map<String, Value>> {
    serde_json::from_slice::<Value>(bytes).ok().and_then(|v| v.as_object().cloned())
}

async fn login(State(app): State<App>, body: Bytes) -> Response {
    let Some(body) = body_object(&body) else {
        return (StatusCode::UNPROCESSABLE_ENTITY, Json(json!({"detail": "body must be an object"}))).into_response();
    };
    let password = body.get("password").and_then(Value::as_str).unwrap_or("").to_string();
    let username = body.get("username").and_then(Value::as_str).unwrap_or("").to_string();
    let sc = &app.scaffold;
    let mut st = sc.lock();
    if !username.is_empty() {
        let Some(user) = st.users.iter_mut().find(|u| u.username == username) else {
            return error_response(&NodeError::detail(401, "Invalid credentials"));
        };
        if !verify_password(&password, &user.password_hash) {
            return error_response(&NodeError::detail(401, "Invalid credentials"));
        }
        user.last_seen = wall_seconds();
        let user = user.clone();
        let scopes = role_scopes(&user.role);
        let token = generate_token();
        st.sessions.insert(token.clone(), Session { sub: user.id.clone(), scopes: scopes.clone() });
        st.users_written = true;
        if let Err(e) = sc.save(&st) {
            return error_response(&NodeError::detail(500, e.to_string()));
        }
        return ok(json!({"token": token, "expires_in": JWT_EXPIRY_SECONDS, "scopes": scopes, "user": user.public()}));
    }
    let valid = sc.admin_password_hash.as_deref().is_some_and(|h| verify_password(&password, h));
    if !valid {
        return error_response(&NodeError::detail(401, "Invalid password"));
    }
    let scopes = role_scopes("owner");
    let token = generate_token();
    st.sessions.insert(token.clone(), Session { sub: String::new(), scopes: scopes.clone() });
    if let Err(e) = sc.save(&st) {
        return error_response(&NodeError::detail(500, e.to_string()));
    }
    ok(json!({"token": token, "expires_in": JWT_EXPIRY_SECONDS, "scopes": scopes}))
}

async fn create_user(State(app): State<App>, h: HeaderMap, ci: Option<ConnectInfo<SocketAddr>>, body: Bytes) -> Response {
    auth!(app, h, ci, Scope::Admin);
    let Some(body) = body_object(&body) else {
        return (StatusCode::UNPROCESSABLE_ENTITY, Json(json!({"detail": "body must be an object"}))).into_response();
    };
    let s = |k: &str, d: &str| body.get(k).and_then(Value::as_str).unwrap_or(d).to_string();
    let username = s("username", "").trim().to_string();
    let display_name = s("display_name", &username).trim().to_string();
    let role = s("role", "member");
    if username.is_empty() {
        return error_response(&NodeError::detail(400, "Username is required"));
    }
    if !["owner", "member", "guest"].contains(&role.as_str()) {
        return error_response(&NodeError::detail(400, "Invalid role"));
    }
    let sc = &app.scaffold;
    let mut st = sc.lock();
    if st.users.iter().any(|u| u.username == username) {
        return error_response(&NodeError::detail(409, format!("Username already exists: {username}")));
    }
    let now = wall_seconds();
    let user = User {
        id: uuid4(),
        username,
        display_name,
        email: s("email", ""),
        role,
        created_at: now,
        last_seen: now,
        password_hash: hash_password(&s("password", "")),
        connect_account_id: String::new(),
    };
    st.users.push(user.clone());
    st.users_written = true;
    if let Err(e) = sc.save(&st) {
        return error_response(&NodeError::detail(500, e.to_string()));
    }
    drop(st);
    sc.publish("org.ozma.controller.core.user.created", json!({"user": user.public()}));
    ok(user.public())
}

async fn me(State(app): State<App>, h: HeaderMap, ci: Option<ConnectInfo<SocketAddr>>) -> Response {
    if !app.scaffold.auth_enabled {
        return ok(json!({"id": "", "username": "admin", "display_name": "Admin", "role": "owner", "auth_enabled": false}));
    }
    let p = auth!(app, h, ci, Scope::Read);
    if p.user_id.is_empty() {
        return ok(json!({"id": "", "username": "admin", "display_name": "Admin", "role": "owner", "auth_enabled": true}));
    }
    let st = app.scaffold.lock();
    match st.users.iter().find(|u| u.id == p.user_id) {
        Some(u) => {
            let mut v = u.public();
            v["auth_enabled"] = json!(true);
            ok(v)
        }
        None => error_response(&NodeError::detail(404, "User not found")),
    }
}

async fn status(State(app): State<App>, h: HeaderMap, ci: Option<ConnectInfo<SocketAddr>>) -> Response {
    auth!(app, h, ci, Scope::Read);
    let mut v = app.registry.snapshot();
    v["active_scenario_id"] = json!(app.focus.active().scenario_id);
    // Constants Python reports from automation and the supervisor settings.
    v["capabilities"] = json!(["automation.workflow"]);
    v["meeting_detect"] = json!({"configured": false, "status_url": "/api/v1/meeting/status"});
    ok(v)
}

#[derive(Deserialize)]
struct TokenQuery {
    token: Option<String>,
}

async fn events_ws(
    State(app): State<App>,
    ci: Option<ConnectInfo<SocketAddr>>,
    Query(q): Query<TokenQuery>,
    ws: WebSocketUpgrade,
) -> Response {
    if app.scaffold.auth_enabled {
        let token = q.token.unwrap_or_default();
        let ok = app
            .scaffold
            .authenticate_bearer(&token, &ip(&ci))
            .is_some_and(|p| p.has(Scope::Read));
        if !ok {
            return (StatusCode::FORBIDDEN, "Authentication required").into_response();
        }
    }
    // Subscribe before the snapshot so no event falls between the two.
    let rx = app.bus.subscribe();
    let snapshot = json!({"type": "snapshot", "data": app.registry.snapshot()});
    ws.on_upgrade(move |socket| pump(socket, rx, snapshot))
}

async fn pump(mut socket: WebSocket, mut rx: tokio::sync::broadcast::Receiver<CoreEvent>, snapshot: Value) {
    if socket.send(Message::Text(snapshot.to_string())).await.is_err() {
        return;
    }
    loop {
        tokio::select! {
            ev = rx.recv() => match ev {
                Ok(ev) => {
                    if socket.send(Message::Text(ev.frame().to_string())).await.is_err() {
                        return;
                    }
                }
                Err(tokio::sync::broadcast::error::RecvError::Lagged(n)) => {
                    tracing::warn!(n, "event stream subscriber lagged");
                }
                Err(_) => return,
            },
            msg = socket.recv() => match msg {
                Some(Ok(Message::Close(_))) | None | Some(Err(_)) => return,
                _ => {}
            },
        }
    }
}

#[derive(Deserialize)]
struct ScenarioQuery {
    scenario_id: String,
}

async fn create_scenario(
    State(app): State<App>,
    h: HeaderMap,
    ci: Option<ConnectInfo<SocketAddr>>,
    Query(q): Query<ScenarioQuery>,
    body: Bytes,
) -> Response {
    auth!(app, h, ci, Scope::Write);
    let Some(body) = body_object(&body) else {
        return (StatusCode::UNPROCESSABLE_ENTITY, Json(json!({"detail": "body must be an object"}))).into_response();
    };
    let Some(name) = body.get("name").and_then(Value::as_str) else {
        return (StatusCode::UNPROCESSABLE_ENTITY, Json(json!({"detail": "name is required"}))).into_response();
    };
    let node_id = body.get("node_id").and_then(Value::as_str).filter(|s| !s.is_empty());
    let sc = &app.scaffold;
    let mut st = sc.lock();
    if st.scenarios.iter().any(|s| s["id"] == q.scenario_id.as_str()) {
        return error_response(&NodeError::detail(409, format!("Scenario already exists: {}", q.scenario_id)));
    }
    let scenario = json!({
        "id": q.scenario_id, "name": name, "node_id": node_id, "color": "#888888",
        "transition_in": {"style": "cut", "duration_ms": 400},
    });
    st.scenarios.push(scenario.clone());
    st.scenarios_written = true;
    if let Err(e) = sc.save(&st) {
        return error_response(&NodeError::detail(500, e.to_string()));
    }
    drop(st);
    sc.publish("scenario.created", json!({"scenario": scenario}));
    ok(scenario)
}

async fn list_scenarios(State(app): State<App>, h: HeaderMap, ci: Option<ConnectInfo<SocketAddr>>) -> Response {
    auth!(app, h, ci, Scope::Read);
    let scenarios = app.scaffold.lock().scenarios.clone();
    ok(json!({"scenarios": scenarios, "active_id": app.focus.active().scenario_id}))
}

fn hex_rgb(c: &str) -> Value {
    let c = c.trim_start_matches('#');
    let p = |i: usize| u8::from_str_radix(c.get(i..i + 2).unwrap_or("88"), 16).unwrap_or(0x88);
    json!([p(0), p(2), p(4)])
}

async fn activate_scenario(
    State(app): State<App>,
    h: HeaderMap,
    ci: Option<ConnectInfo<SocketAddr>>,
    Path(scenario_id): Path<String>,
) -> Response {
    auth!(app, h, ci, Scope::Write);
    let scenario = app.scaffold.lock().scenarios.iter().find(|s| s["id"] == scenario_id.as_str()).cloned();
    let Some(scenario) = scenario else {
        return error_response(&NodeError::detail(404, "Scenario not found"));
    };
    let previous = app.focus.active().scenario_id;
    let prev_color = previous
        .as_ref()
        .and_then(|p| app.scaffold.lock().scenarios.iter().find(|s| s["id"] == p.as_str()).cloned())
        .and_then(|s| s["color"].as_str().map(str::to_string))
        .unwrap_or_else(|| "#888888".into());
    let bound = scenario["node_id"].as_str().map(str::to_string);
    let focus = app.focus.clone();
    let id = scenario_id.clone();
    // Automation -> core: focus.activate {node_id, scenario_id}, or record an
    // unbound scenario. The core knows the scenario by ID only.
    let result = tokio::task::spawn_blocking(move || match bound {
        Some(node) => focus.activate(&node, Some(&id)).map(|_| ()).map_err(|e| (e, Some(node))),
        None => focus.set_unbound_scenario(&id).map(|_| ()).map_err(|e| (e, None)),
    })
    .await
    .unwrap_or_else(|e| std::panic::resume_unwind(e.into_panic()));
    match result {
        Ok(()) => {}
        // D5: the bound node is not registered. Focus and the active
        // scenario are unchanged and nothing is announced.
        Err((FocusError::NotFound(_), Some(node))) => {
            return error_response(&NodeError {
                status: 409,
                body: json!({"detail": {
                    "code": "scenario_node_offline",
                    "message": format!("scenario '{scenario_id}' is bound to node '{node}', which is not online"),
                    "scenario_id": scenario_id,
                    "node_id": node,
                }}),
            });
        }
        Err((e, _)) => return error_response(&e.to_node_error()),
    }
    let color = scenario["color"].as_str().unwrap_or("#888888").to_string();
    app.scaffold.publish(
        "scenario.transitioning",
        json!({"scenario": scenario, "previous_id": previous, "transition": {
            "style": "cut", "duration_ms": 400, "color_from": hex_rgb(&prev_color), "color_to": hex_rgb(&color)}}),
    );
    app.scaffold.publish("scenario.activated", json!({"scenario": scenario, "previous_id": previous}));
    ok(json!({"ok": true, "scenario": scenario}))
}

fn bearer(h: &HeaderMap) -> String {
    h.get("authorization")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.get(..7).filter(|p| p.eq_ignore_ascii_case("bearer ")).map(|_| v[7..].trim().to_string()))
        .unwrap_or_default()
}

fn node_token_required() -> Response {
    error_response(&NodeError::coded(
        401,
        "mesh_node_token_required",
        "a node bearer token is required; provision it via the controller registration response or the mesh enrollment token endpoint",
    ))
}

#[derive(Deserialize)]
struct TurnQuery {
    node_id: Option<String>,
    session_id: Option<String>,
}

async fn turn_credentials(State(app): State<App>, h: HeaderMap, Query(q): Query<TurnQuery>) -> Response {
    let identity = app.registry.node_bearer_identity(&bearer(&h));
    if app.scaffold.auth_enabled && identity.is_none() {
        return node_token_required();
    }
    if q.node_id.is_some_and(|s| !s.is_empty()) && q.session_id.is_some_and(|s| !s.is_empty()) {
        return error_response(&NodeError::coded(400, "turn_subject_invalid", "supply node_id or session_id, not both"));
    }
    error_response(&NodeError::coded(503, "turn_not_configured", "TURN credential issuance is not configured"))
}

async fn mesh_revocations(State(app): State<App>, h: HeaderMap) -> Response {
    if app.scaffold.auth_enabled && app.registry.node_bearer_identity(&bearer(&h)).is_none() {
        return node_token_required();
    }
    error_response(&NodeError::coded(404, "mesh_ca_not_configured", "the controller mesh CA is not configured"))
}
