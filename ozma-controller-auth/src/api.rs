// SPDX-License-Identifier: AGPL-3.0-only
//! The core's own HTTP routes for auth and users.
//!
//! [`router`] serves the core-reserved routes `POST /api/v1/auth/token`,
//! `GET|POST /api/v1/users`, `GET /api/v1/users/me` and
//! `GET|PUT|DELETE /api/v1/users/{user_id}` with the request and response
//! shapes of `controller/api.py`, except:
//!
//! * D3: a token of a deleted user is no longer a credential (401), and a
//!   demoted user's token loses the scopes the new role does not have;
//! * D6: `PUT /api/v1/users/{id}` needs write scope (not admin), so a user
//!   can update their own `display_name`, `email` and `password`; changing
//!   another user, or anyone's `role`, still needs admin;
//! * bodies with non-string fields are refused with 422 instead of a 500.
//!
//! [`local_login_router`] serves the local-login part of `idp.py`
//! (`POST /auth/login`, `POST /auth/logout`, `GET /auth/userinfo`,
//! `GET /auth/jwks`) on the core's session store. A failed form login
//! redirects to `GET /auth/login?error=…`, the page identity-services still
//! renders, instead of rendering the page inline.

use std::net::IpAddr;
use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Extension, Json, Router};
use serde_json::{json, Value};

use crate::authn::{CoreAuth, Identity, PeerAddr};
use crate::pyjson::{self, J};
use crate::scopes::{Role, Scope};
use crate::users::{StoreError, UserUpdate};

/// Where the core publishes `user.created` / `user.deleted`.
pub trait CoreEvents: Send + Sync + 'static {
    fn publish(&self, topic: &str, data: serde_json::Map<String, Value>);
}

/// Topic names (core contract).
pub const TOPIC_USER_CREATED: &str = "org.ozma.controller.core.user.created";
pub const TOPIC_USER_DELETED: &str = "org.ozma.controller.core.user.deleted";

/// Events go nowhere (tests, or a core without a bus).
#[derive(Debug, Default)]
pub struct NoEvents;

impl CoreEvents for NoEvents {
    fn publish(&self, _topic: &str, _data: serde_json::Map<String, Value>) {}
}

/// Shared state of the core routes.
#[derive(Clone)]
pub struct ApiState {
    pub auth: CoreAuth,
    pub events: Arc<dyn CoreEvents>,
}

/// An early answer from a handler step.
type Reject = Box<Response>;

/// A JSON response with FastAPI's exact bytes (key order, separators,
/// `ensure_ascii=False`).
pub fn py_json(code: StatusCode, body: &J) -> Response {
    let text = pyjson::fastapi(body).unwrap_or_else(|_| "null".into());
    (
        code,
        [(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/json"),
        )],
        text,
    )
        .into_response()
}

/// `{"detail": "<text>"}` (FastAPI `HTTPException`).
pub fn detail(code: StatusCode, text: &str) -> Response {
    py_json(code, &J::obj([("detail", J::str(text))]))
}

/// The middleware's 401: `{"error": "Authentication required", "auth_enabled": true}`.
pub fn unauthenticated() -> Response {
    py_json(
        StatusCode::UNAUTHORIZED,
        &J::obj([
            ("error", J::str("Authentication required")),
            ("auth_enabled", J::Bool(true)),
        ]),
    )
}

/// A typed FastAPI error: `{"detail": {"code": ..., "message": ...}}`.
pub fn coded(code: StatusCode, error_code: &str, message: &str) -> Response {
    py_json(
        code,
        &J::obj([(
            "detail",
            J::obj([("code", J::str(error_code)), ("message", J::str(message))]),
        )]),
    )
}

/// The middleware's 403: `{"detail": {"code": "insufficient_scope", ...}}`.
pub fn insufficient_scope(required: Scope) -> Response {
    coded(
        StatusCode::FORBIDDEN,
        "insufficient_scope",
        &format!("Scope '{}' required", required.as_str()),
    )
}

fn scope_names(scopes: &[Scope]) -> J {
    J::Arr(
        crate::scopes::names(scopes)
            .into_iter()
            .map(J::str)
            .collect(),
    )
}

fn anonymous_me(auth_enabled: bool) -> J {
    J::obj([
        ("id", J::str("")),
        ("username", J::str("admin")),
        ("display_name", J::str("Admin")),
        ("role", J::str("owner")),
        ("auth_enabled", J::Bool(auth_enabled)),
    ])
}

fn validation(msg: &str) -> Response {
    (
        StatusCode::UNPROCESSABLE_ENTITY,
        Json(json!({"detail": [{"type": "value_error", "loc": ["body"], "msg": msg, "input": null}]})),
    )
        .into_response()
}

fn store_error(e: StoreError) -> Response {
    match e {
        StoreError::UsernameTaken(_) => detail(StatusCode::CONFLICT, &e.to_string()),
        other => {
            tracing::error!(%other, "user store");
            detail(StatusCode::SERVICE_UNAVAILABLE, "User store unavailable")
        }
    }
}

/// Authenticate and check `required`, as the Python middleware does
/// before the handler runs.
fn require(
    state: &ApiState,
    headers: &HeaderMap,
    peer: Option<IpAddr>,
    required: Scope,
) -> Result<Identity, Reject> {
    let id = state
        .auth
        .authenticate(headers, peer, None)
        .ok_or_else(|| Box::new(unauthenticated()))?;
    if !id.has(required) {
        return Err(Box::new(insufficient_scope(required)));
    }
    Ok(id)
}

fn peer(ext: Option<Extension<PeerAddr>>) -> Option<IpAddr> {
    ext.map(|Extension(p)| p.0)
}

/// FastAPI `body: dict`: a JSON object, else 422.
fn json_object(body: &Bytes) -> Result<serde_json::Map<String, Value>, Reject> {
    match serde_json::from_slice::<Value>(body) {
        Ok(Value::Object(m)) => Ok(m),
        Ok(_) => Err(Box::new(validation("Input should be a valid dictionary"))),
        Err(_) => Err(Box::new(validation("JSON decode error"))),
    }
}

/// An optional string field; a present non-string is a 422.
fn opt_str(m: &serde_json::Map<String, Value>, k: &str) -> Result<Option<String>, Reject> {
    match m.get(k) {
        None => Ok(None),
        Some(Value::String(s)) => Ok(Some(s.clone())),
        Some(_) => Err(Box::new(validation(&format!("{k} must be a string")))),
    }
}

/// The core auth and user routes.
pub fn router(state: ApiState) -> Router {
    Router::new()
        .route("/api/v1/auth/token", post(create_token))
        .route("/api/v1/users", get(list_users).post(create_user))
        .route("/api/v1/users/me", get(current_user))
        .route(
            "/api/v1/users/:user_id",
            get(get_user).put(update_user).delete(delete_user),
        )
        .with_state(state)
}

async fn create_token(State(st): State<ApiState>, body: Bytes) -> Response {
    let body = match json_object(&body) {
        Ok(b) => b,
        Err(r) => return *r,
    };
    let (password, username) = match (opt_str(&body, "password"), opt_str(&body, "username")) {
        (Ok(p), Ok(u)) => (p.unwrap_or_default(), u.unwrap_or_default()),
        (Err(r), _) | (_, Err(r)) => return *r,
    };
    let expires_in = st.auth.config.jwt_expiry_seconds;
    if !username.is_empty() {
        let users = st.auth.users.clone();
        let result =
            tokio::task::spawn_blocking(move || users.authenticate(&username, &password)).await;
        let user = match result {
            Ok(Ok(Some(u))) => u,
            Ok(Ok(None)) => return detail(StatusCode::UNAUTHORIZED, "Invalid credentials"),
            Ok(Err(e)) => return store_error(e),
            Err(_) => return detail(StatusCode::INTERNAL_SERVER_ERROR, "Internal Server Error"),
        };
        let scopes = CoreAuth::login_scopes(user.role());
        let token = st.auth.issue(&user.id, &scopes);
        return py_json(
            StatusCode::OK,
            &J::obj([
                ("token", J::str(token)),
                ("expires_in", J::Int(expires_in as i128)),
                ("scopes", scope_names(&scopes)),
                ("user", user.to_j_model()),
            ]),
        );
    }
    let auth = st.auth.clone();
    let ok = tokio::task::spawn_blocking(move || auth.verify_legacy_password(&password))
        .await
        .unwrap_or(false);
    if !ok {
        return detail(StatusCode::UNAUTHORIZED, "Invalid password");
    }
    let token = st
        .auth
        .issue(crate::jwt::LEGACY_ADMIN_SUBJECT, &crate::scopes::ALL);
    py_json(
        StatusCode::OK,
        &J::obj([
            ("token", J::str(token)),
            ("expires_in", J::Int(expires_in as i128)),
            ("scopes", scope_names(&crate::scopes::ALL)),
        ]),
    )
}

async fn list_users(
    State(st): State<ApiState>,
    headers: HeaderMap,
    p: Option<Extension<PeerAddr>>,
) -> Response {
    if let Err(r) = require(&st, &headers, peer(p), Scope::Admin) {
        return *r;
    }
    let users: Vec<J> = st.auth.users.list().iter().map(|u| u.to_j()).collect();
    py_json(StatusCode::OK, &J::obj([("users", J::Arr(users))]))
}

async fn current_user(
    State(st): State<ApiState>,
    headers: HeaderMap,
    p: Option<Extension<PeerAddr>>,
) -> Response {
    if !st.auth.enabled() {
        return py_json(StatusCode::OK, &anonymous_me(false));
    }
    let id = match require(&st, &headers, peer(p), Scope::Read) {
        Ok(id) => id,
        Err(r) => return *r,
    };
    if id.user_id().is_empty() {
        return py_json(StatusCode::OK, &anonymous_me(true));
    }
    match st.auth.users.get(id.user_id()) {
        Some(u) => {
            let J::Obj(mut m) = u.to_j() else {
                unreachable!("to_j is an object")
            };
            m.push(("auth_enabled".into(), J::Bool(true)));
            py_json(StatusCode::OK, &J::Obj(m))
        }
        None => detail(StatusCode::NOT_FOUND, "User not found"),
    }
}

async fn get_user(
    State(st): State<ApiState>,
    Path(user_id): Path<String>,
    headers: HeaderMap,
    p: Option<Extension<PeerAddr>>,
) -> Response {
    if let Err(r) = require(&st, &headers, peer(p), Scope::Admin) {
        return *r;
    }
    match st.auth.users.get(&user_id) {
        Some(u) => py_json(StatusCode::OK, &u.to_j()),
        None => detail(StatusCode::NOT_FOUND, "User not found"),
    }
}

async fn create_user(
    State(st): State<ApiState>,
    headers: HeaderMap,
    p: Option<Extension<PeerAddr>>,
    body: Bytes,
) -> Response {
    if let Err(r) = require(&st, &headers, peer(p), Scope::Admin) {
        return *r;
    }
    let body = match json_object(&body) {
        Ok(b) => b,
        Err(r) => return *r,
    };
    let fields = (|| -> Result<_, Reject> {
        let username = opt_str(&body, "username")?
            .unwrap_or_default()
            .trim()
            .to_string();
        let display_name = opt_str(&body, "display_name")?
            .unwrap_or_else(|| username.clone())
            .trim()
            .to_string();
        let password = opt_str(&body, "password")?.unwrap_or_default();
        let email = opt_str(&body, "email")?.unwrap_or_default();
        let role = opt_str(&body, "role")?.unwrap_or_else(|| "member".into());
        Ok((username, display_name, password, email, role))
    })();
    let (username, display_name, password, email, role) = match fields {
        Ok(f) => f,
        Err(r) => return *r,
    };
    if username.is_empty() {
        return detail(StatusCode::BAD_REQUEST, "Username is required");
    }
    if !Role::valid_name(&role) {
        return detail(StatusCode::BAD_REQUEST, "Invalid role");
    }
    let users = st.auth.users.clone();
    let created = tokio::task::spawn_blocking(move || {
        users.create_user(&username, &display_name, &password, &email, &role)
    })
    .await;
    match created {
        Ok(Ok(user)) => {
            let mut data = serde_json::Map::new();
            data.insert("user".into(), user.to_json());
            st.events.publish(TOPIC_USER_CREATED, data);
            py_json(StatusCode::OK, &user.to_j())
        }
        Ok(Err(e)) => store_error(e),
        Err(_) => detail(StatusCode::INTERNAL_SERVER_ERROR, "Internal Server Error"),
    }
}

async fn update_user(
    State(st): State<ApiState>,
    Path(user_id): Path<String>,
    headers: HeaderMap,
    p: Option<Extension<PeerAddr>>,
    body: Bytes,
) -> Response {
    // D6: write scope, then self or admin (Python's middleware asked for admin).
    let id = match require(&st, &headers, peer(p), Scope::Write) {
        Ok(id) => id,
        Err(r) => return *r,
    };
    let body = match json_object(&body) {
        Ok(b) => b,
        Err(r) => return *r,
    };
    let admin = id.has(Scope::Admin);
    if id.user_id() != user_id && !admin {
        return detail(StatusCode::FORBIDDEN, "Cannot modify other users");
    }
    let update = (|| -> Result<_, Reject> {
        Ok(UserUpdate {
            display_name: opt_str(&body, "display_name")?,
            email: opt_str(&body, "email")?,
            password: opt_str(&body, "password")?,
            // Only admin can change roles; others' role field is ignored, as in Python.
            role: if admin { opt_str(&body, "role")? } else { None },
            connect_account_id: None,
        })
    })();
    let update = match update {
        Ok(u) => u,
        Err(r) => return *r,
    };
    let users = st.auth.users.clone();
    let uid = user_id.clone();
    match tokio::task::spawn_blocking(move || users.update_user(&uid, update)).await {
        Ok(Ok(Some(u))) => py_json(StatusCode::OK, &u.to_j()),
        Ok(Ok(None)) => detail(StatusCode::NOT_FOUND, "User not found"),
        Ok(Err(e)) => store_error(e),
        Err(_) => detail(StatusCode::INTERNAL_SERVER_ERROR, "Internal Server Error"),
    }
}

async fn delete_user(
    State(st): State<ApiState>,
    Path(user_id): Path<String>,
    headers: HeaderMap,
    p: Option<Extension<PeerAddr>>,
) -> Response {
    if let Err(r) = require(&st, &headers, peer(p), Scope::Admin) {
        return *r;
    }
    match st.auth.users.delete_user(&user_id) {
        Ok(true) => {
            st.auth.sessions.revoke_user(&user_id);
            let mut data = serde_json::Map::new();
            data.insert("user_id".into(), Value::String(user_id));
            st.events.publish(TOPIC_USER_DELETED, data);
            py_json(StatusCode::OK, &J::obj([("ok", J::Bool(true))]))
        }
        Ok(false) => detail(StatusCode::NOT_FOUND, "User not found"),
        Err(e) => store_error(e),
    }
}

// ── Local login (moved out of idp.py) ───────────────────────────────────────

/// Settings of the local login routes.
#[derive(Debug, Clone)]
pub struct LocalLogin {
    /// Set `Secure` on the session cookie (the IdP issuer URL is https).
    pub secure_cookie: bool,
}

#[derive(Clone)]
struct LoginState {
    api: ApiState,
    login: LocalLogin,
}

/// `IdentityProvider._safe_redirect`: relative paths only.
pub fn safe_redirect(url: &str) -> String {
    if url.is_empty()
        || url.starts_with("//")
        || url.split('/').next().is_some_and(|s| s.contains(':'))
        || !url.starts_with('/')
    {
        return "/".into();
    }
    url.into()
}

/// `POST /auth/login`, `POST /auth/logout`, `GET /auth/userinfo`, `GET /auth/jwks`.
pub fn local_login_router(api: ApiState, login: LocalLogin) -> Router {
    Router::new()
        .route("/auth/login", post(handle_login))
        .route("/auth/logout", post(handle_logout))
        .route("/auth/userinfo", get(userinfo))
        .route("/auth/jwks", get(jwks))
        .with_state(LoginState { api, login })
}

fn see_other(location: &str) -> Response {
    let mut r = StatusCode::SEE_OTHER.into_response();
    if let Ok(v) = HeaderValue::from_str(location) {
        r.headers_mut().insert(header::LOCATION, v);
    }
    r
}

async fn handle_login(
    State(st): State<LoginState>,
    p: Option<Extension<PeerAddr>>,
    body: Bytes,
) -> Response {
    let form: std::collections::HashMap<String, String> =
        form_urlencoded::parse(&body).into_owned().collect();
    let username = form.get("username").cloned().unwrap_or_default();
    let password = form.get("password").cloned().unwrap_or_default();
    let redirect_to = safe_redirect(form.get("redirect_to").map(String::as_str).unwrap_or("/"));
    let users = st.api.auth.users.clone();
    let user = tokio::task::spawn_blocking(move || users.authenticate(&username, &password)).await;
    let Ok(Ok(Some(user))) = user else {
        let q: String = form_urlencoded::Serializer::new(String::new())
            .append_pair("error", "Invalid username or password")
            .append_pair("redirect_to", &redirect_to)
            .finish();
        return see_other(&format!("/auth/login?{q}"));
    };
    let ip = peer(p)
        .map(|i| i.to_string())
        .unwrap_or_else(|| "127.0.0.1".into());
    let authenticated_at = crate::jwt::now_secs();
    let sid = st
        .api
        .auth
        .sessions
        .create_with(
            &user.id,
            &ip,
            "password",
            None,
            Some((authenticated_at * 1000.0) as u64),
            authenticated_at,
        )
        .0;
    let mut r = see_other(&redirect_to);
    let mut cookie = format!(
        "{}={sid}; HttpOnly; Max-Age={}; Path=/; SameSite=lax",
        crate::sessions::SESSION_COOKIE,
        st.api.auth.sessions.ttl_seconds()
    );
    if st.login.secure_cookie {
        cookie.push_str("; Secure");
    }
    if let Ok(v) = HeaderValue::from_str(&cookie) {
        r.headers_mut().append(header::SET_COOKIE, v);
    }
    r
}

async fn handle_logout(State(st): State<LoginState>, headers: HeaderMap) -> Response {
    if let Some(sid) = st.api.auth.session_id(&headers) {
        st.api.auth.sessions.revoke(sid);
    }
    let mut r = see_other("/auth/login");
    r.headers_mut().append(
        header::SET_COOKIE,
        HeaderValue::from_static("ozma_session=\"\"; expires=Thu, 01 Jan 1970 00:00:00 GMT; Max-Age=0; Path=/; SameSite=lax"),
    );
    r
}

async fn userinfo(State(st): State<LoginState>, headers: HeaderMap) -> Response {
    let Some(sid) = st.api.auth.session_id(&headers) else {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({"error": "unauthenticated"})),
        )
            .into_response();
    };
    let Some(uid) = st.api.auth.sessions.validate(sid) else {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({"error": "unauthenticated"})),
        )
            .into_response();
    };
    match st.api.auth.users.get(&uid) {
        Some(u) => Json(json!({"sub": u.id, "preferred_username": u.username, "name": u.display_name, "email": u.email}))
            .into_response(),
        None => (StatusCode::NOT_FOUND, Json(json!({"error": "user_not_found"}))).into_response(),
    }
}

async fn jwks(State(st): State<LoginState>) -> Response {
    Json(st.api.auth.jwks()).into_response()
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use tower::ServiceExt;

    fn app(enabled: bool) -> (tempfile::TempDir, ApiState, Router) {
        let (dir, auth) = crate::authn::tests::test_auth(enabled);
        let state = ApiState {
            auth,
            events: Arc::new(NoEvents),
        };
        let router = router(state.clone()).merge(local_login_router(
            state.clone(),
            LocalLogin {
                secure_cookie: false,
            },
        ));
        (dir, state, router)
    }

    #[derive(Default)]
    struct RecordingEvents(std::sync::Mutex<Vec<(String, serde_json::Map<String, Value>)>>);

    impl CoreEvents for RecordingEvents {
        fn publish(&self, topic: &str, data: serde_json::Map<String, Value>) {
            self.0.lock().unwrap().push((topic.to_owned(), data));
        }
    }

    async fn call(
        router: &Router,
        method: &str,
        uri: &str,
        token: Option<&str>,
        body: Option<Value>,
    ) -> (StatusCode, Value) {
        let mut request = axum::http::Request::builder().method(method).uri(uri);
        if let Some(token) = token {
            request = request.header("authorization", format!("Bearer {token}"));
        }
        let request = request
            .header("content-type", "application/json")
            .body(
                body.map(|value| Body::from(value.to_string()))
                    .unwrap_or_else(Body::empty),
            )
            .unwrap();
        let response = router.clone().oneshot(request).await.unwrap();
        let status = response.status();
        let bytes = axum::body::to_bytes(response.into_body(), 1 << 20)
            .await
            .unwrap();
        (
            status,
            serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        )
    }

    #[tokio::test]
    async fn user_lifecycle_routes_publish_contract_events() {
        let (_dir, auth) = crate::authn::tests::test_auth(true);
        let events = Arc::new(RecordingEvents::default());
        let state = ApiState {
            auth,
            events: events.clone(),
        };
        let router = router(state.clone());
        let admin = state
            .auth
            .issue("admin", crate::scopes::Role::Owner.scopes());
        let (status, user) = call(
            &router,
            "POST",
            "/api/v1/users",
            Some(&admin),
            Some(json!({"username": "event-user", "password": "pw"})),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(events.0.lock().unwrap()[0].0, TOPIC_USER_CREATED);
        let user_id = user["id"].as_str().unwrap().to_owned();
        let (status, _) = call(
            &router,
            "DELETE",
            &format!("/api/v1/users/{user_id}"),
            Some(&admin),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            events.0.lock().unwrap()[1],
            (
                TOPIC_USER_DELETED.to_owned(),
                serde_json::Map::from_iter([("user_id".into(), Value::String(user_id))])
            )
        );
    }

    #[tokio::test]
    async fn python_body_bytes() {
        let (_dir, state, router) = app(true);
        let raw = |response: Response| async move {
            String::from_utf8(
                axum::body::to_bytes(response.into_body(), 1 << 20)
                    .await
                    .unwrap()
                    .to_vec(),
            )
            .unwrap()
        };
        let request = axum::http::Request::builder()
            .uri("/api/v1/users/me")
            .body(Body::empty())
            .unwrap();
        assert_eq!(
            raw(router.clone().oneshot(request).await.unwrap()).await,
            r#"{"error":"Authentication required","auth_enabled":true}"#
        );
        let user = state
            .auth
            .users
            .create_user("zoë", "Zoë", "z-1", "", "guest")
            .unwrap();
        let token = state.auth.issue(&user.id, Role::Guest.scopes());
        let request = axum::http::Request::builder()
            .uri("/api/v1/users/me")
            .header("authorization", format!("Bearer {token}"))
            .body(Body::empty())
            .unwrap();
        let text = raw(router.clone().oneshot(request).await.unwrap()).await;
        assert!(text.starts_with(&format!(r#"{{"id":"{}","username":"zoë","display_name":"Zoë","email":"","connect_account_id":"","role":"guest","created_at":"#, user.id)), "{text}");
        assert!(text.ends_with(r#","auth_enabled":true}"#), "{text}");
        let request = axum::http::Request::builder()
            .uri("/api/v1/users")
            .header("authorization", format!("Bearer {token}"))
            .body(Body::empty())
            .unwrap();
        assert_eq!(
            raw(router.oneshot(request).await.unwrap()).await,
            r#"{"detail":{"code":"insufficient_scope","message":"Scope 'admin' required"}}"#
        );
    }

    #[tokio::test]
    async fn login_and_user_crud_with_d3_and_d6() {
        let (_dir, _state, router) = app(true);
        let (status, body) = call(
            &router,
            "POST",
            "/api/v1/auth/token",
            None,
            Some(json!({"password": "legacy-pw"})),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let admin = body["token"].as_str().unwrap().to_owned();
        assert_eq!(
            call(&router, "POST", "/api/v1/auth/token", None, None)
                .await
                .0,
            StatusCode::UNPROCESSABLE_ENTITY
        );
        let (status, user) = call(
            &router,
            "POST",
            "/api/v1/users",
            Some(&admin),
            Some(json!({"username": "milo", "password": "m-1"})),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let user_id = user["id"].as_str().unwrap().to_owned();
        let (status, body) = call(
            &router,
            "POST",
            "/api/v1/auth/token",
            None,
            Some(json!({"username": "milo", "password": "m-1"})),
        )
        .await;
        assert_eq!(
            (status, body["scopes"].clone()),
            (StatusCode::OK, json!(["read", "write"]))
        );
        let member = body["token"].as_str().unwrap();
        let (status, denied) = call(
            &router,
            "GET",
            &format!("/api/v1/users/{user_id}"),
            Some(member),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        assert!(denied.get("username").is_none());
        let (status, user) = call(
            &router,
            "PUT",
            &format!("/api/v1/users/{user_id}"),
            Some(member),
            Some(json!({"display_name": "Milo", "role": "owner"})),
        )
        .await;
        assert_eq!(
            (status, user["display_name"].as_str(), user["role"].as_str()),
            (StatusCode::OK, Some("Milo"), Some("member"))
        );
        assert_eq!(
            call(
                &router,
                "PUT",
                "/api/v1/users/another",
                Some(member),
                Some(json!({}))
            )
            .await
            .0,
            StatusCode::FORBIDDEN
        );
    }

    #[tokio::test]
    async fn auth_disabled_mode() {
        let (_dir, _state, router) = app(false);
        let (status, me) = call(&router, "GET", "/api/v1/users/me", Some("garbage"), None).await;
        assert_eq!(
            (status, me["auth_enabled"].as_bool()),
            (StatusCode::OK, Some(false))
        );
        assert_eq!(
            call(
                &router,
                "POST",
                "/api/v1/users",
                None,
                Some(json!({"username": "dora", "password": "d-1"}))
            )
            .await
            .0,
            StatusCode::OK
        );
        assert_eq!(
            call(
                &router,
                "POST",
                "/api/v1/auth/token",
                None,
                Some(json!({"username": "dora", "password": "d-1"}))
            )
            .await
            .0,
            StatusCode::OK
        );
    }

    #[tokio::test]
    async fn local_login_sessions() {
        let (_dir, state, router) = app(true);
        state
            .auth
            .users
            .create_user("olga", "Olga", "o-1", "o@example.org", "owner")
            .unwrap();
        let request = |body: &str| {
            axum::http::Request::builder()
                .method("POST")
                .uri("/auth/login")
                .header("content-type", "application/x-www-form-urlencoded")
                .body(Body::from(body.to_owned()))
                .unwrap()
        };
        let response = router
            .clone()
            .oneshot(request("username=olga&password=bad&redirect_to=%2Fui"))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::SEE_OTHER);
        assert_eq!(
            state.auth.sessions.active_count(),
            0,
            "failed password verification creates no session or authentication-time evidence"
        );
        let response = router
            .clone()
            .oneshot(request(
                "username=olga&password=o-1&redirect_to=https%3A%2F%2Fevil",
            ))
            .await
            .unwrap();
        assert_eq!(response.headers()["location"], "/");
        let cookie = response.headers()["set-cookie"]
            .to_str()
            .unwrap()
            .split(';')
            .next()
            .unwrap()
            .to_owned();
        let sid = cookie.split_once('=').unwrap().1;
        let session = state.auth.sessions.get(sid).unwrap();
        assert_eq!(session.auth_method, "password");
        let authenticated_at_ms = session
            .authenticated_at_ms
            .expect("successful password verification establishes authentication time");
        let session_created_at_ms = (session.created_at * 1000.0) as u64;
        assert!(authenticated_at_ms.abs_diff(session_created_at_ms) <= 1);
        let userinfo = axum::http::Request::builder()
            .uri("/auth/userinfo")
            .header("cookie", &cookie)
            .body(Body::empty())
            .unwrap();
        assert_eq!(
            router.clone().oneshot(userinfo).await.unwrap().status(),
            StatusCode::OK
        );
        let api = axum::http::Request::builder()
            .uri("/api/v1/users")
            .header("cookie", &cookie)
            .body(Body::empty())
            .unwrap();
        assert_eq!(
            router.clone().oneshot(api).await.unwrap().status(),
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(safe_redirect("//evil"), "/");
        assert_eq!(safe_redirect("/ui?x=1"), "/ui?x=1");
    }
}
