// SPDX-License-Identifier: AGPL-3.0-only
//! The controller edge in front of [`ozma_capability::edge::Edge`].
//!
//! Before a request reaches the capability edge, this layer:
//!
//! 1. removes every client-sent `x-ozma-legacy-*` header, so only the core
//!    sets them;
//! 2. refuses client requests for the launcher's paths ([`TUNNEL_PREFIX`]:
//!    tunnels and the core-only control paths);
//! 3. for a reserved core route (auth, users, nodes, tokens, focus), hands
//!    the request to the core's router with the peer address
//!    ([`PeerAddr`], `ConnectInfo<SocketAddr>`); the core authenticates.
//!    As for split-out capabilities (A4.4), `HEAD` on a GET-only core route
//!    is implicit and the core-local CORS policy applies to the answer;
//! 4. for every other route, [`ozma_controller_auth::edge::CoreEdge::prepare`]
//!    (C1) authenticates for the route's class, answers 401/403 itself,
//!    forwards principal, scopes and `auth_method`, and picks a tunnel
//!    path by class when no route template can match the raw path (`/`, a
//!    trailing slash, an empty segment) or the request is a WebSocket
//!    upgrade, carrying the raw path in `x-ozma-legacy-raw-path`;
//! 5. adds the TCP peer and local address the Python controller reads as
//!    `request.client` / `scope["server"]` (not credentials: handlers log
//!    and rate-limit by them);
//! 6. answers 414 or 431 for a request the wire cannot carry, rather than
//!    letting it reach the capability connection.
//!
//! The launcher reverses 4 and 5 before the app sees the request. The host
//! strips `authorization`, `cookie` and `proxy-authorization`; no client
//! credential reaches the legacy capability except on the routes whose
//! handlers check a credential of their own (C1's capability-credential
//! class). B3's transitional credential pass-through (`legacy_passthrough`)
//! was removed at INT-1. With the IdP enabled the local-login routes go to
//! the core's login router.
//!
//! Requests that resolve to a route of a capability in the catalog
//! ([`crate::selection`]) take the split path instead:
//!
//! * a CORS preflight for such a path is answered here from core-local
//!   policy and never forwarded ([`crate::cors`], A4.4);
//! * `HEAD` on a route that lists only `GET` is implicit (A4.4): the edge
//!   forwards it as `GET` without an idempotency key and drops the body;
//! * the request goes through the capability's [`Gate`]; when the legacy
//!   capability serves it, it then takes the path above. Otherwise none of
//!   4 and 5 applies: no carrier header reaches the worker, the credentials
//!   stay in their headers for the authenticator (the core's, C1), and the
//!   host strips them before forwarding. The
//!   edge asks the host who owns the route before dispatch and answers
//!   `unavailable` unless it is the selected capability, so a split route
//!   never falls through to the legacy tail without its credentials;
//! * with `error_profile: legacy` the edge answers missing credentials and
//!   missing scopes itself, with the legacy bodies and scope rule;
//! * CORS is applied to every answer.
//!
//! Every such request is logged on target `ozma_controller::audit`
//! (`<capability> request`) with the implementation that served it and who
//! answered.

use std::net::SocketAddr;

use axum::extract::connect_info::{ConnectInfo, Connected};
use axum::extract::Request;
use axum::http::{HeaderMap, HeaderName, HeaderValue, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use axum::serve::IncomingStream;
use ozma_capability::edge::{AsyncAuthenticator, Edge};
use ozma_capability::host::RouteLookup;
use ozma_capability::manifest::Method;
use ozma_capability::naming::valid_raw_path;
use ozma_capability::Fault;
use ozma_controller_auth::authn::PeerAddr;
use ozma_controller_auth::edge::CoreEdge;
use std::collections::BTreeMap;
use std::sync::Arc;

use crate::auth::legacy_has_scope;
use crate::config::ErrorProfile;
use crate::cors::{is_preflight, CorsPolicy};
use crate::selection::{Gate, Implementation, RouteTable, SplitRoute};

pub use crate::legacy::{RAW_TUNNEL_PATH, TUNNEL_PREFIX, WS_TUNNEL_PATH};

pub const CARRIER_PREFIX: &str = "x-ozma-legacy-";
pub const RAW_PATH_HEADER: &str = "x-ozma-legacy-raw-path";
pub const CLIENT_HOST_HEADER: &str = "x-ozma-legacy-client-host";
pub const CLIENT_PORT_HEADER: &str = "x-ozma-legacy-client-port";
pub const SERVER_HOST_HEADER: &str = "x-ozma-legacy-server-host";
pub const SERVER_PORT_HEADER: &str = "x-ozma-legacy-server-port";


/// Wire bounds (`org.ozma.capability-wire/1` http payload).
pub const MAX_HEADERS: usize = 128;
pub const MAX_HEADER_VALUE_CHARS: usize = 8192;
pub const MAX_QUERY_CHARS: usize = 8192;
pub const MAX_RAW_PATH_CHARS: usize = 2048;
/// Headers, path and query must fit one 64 KiB frame with the envelope.
pub const MAX_REQUEST_HEAD_BYTES: usize = 48 * 1024;

/// Peer and local address of the TCP connection.
#[derive(Debug, Clone, Copy)]
pub struct ConnInfo {
    pub peer: SocketAddr,
    pub local: Option<SocketAddr>,
}

impl Connected<IncomingStream<'_>> for ConnInfo {
    fn connect_info(target: IncomingStream<'_>) -> Self {
        Self {
            peer: target.remote_addr(),
            local: target.local_addr().ok(),
        }
    }
}

/// Core authentication at the edge (`--core-auth`).
#[derive(Clone)]
pub struct CoreAuthEdge {
    pub prepare: CoreEdge,
    /// `POST /auth/login`, `POST /auth/logout`, `GET /auth/userinfo` and
    /// `GET /auth/jwks`, served by the core when the IdP is enabled.
    pub local_login: Option<axum::Router>,
}

const LOCAL_LOGIN_ROUTES: [(&str, &str); 4] = [
    ("POST", "/auth/login"),
    ("POST", "/auth/logout"),
    ("GET", "/auth/userinfo"),
    ("GET", "/auth/jwks"),
];

/// The controller edge.
#[derive(Clone)]
pub struct ControllerEdge {
    pub edge: Edge,
    /// Core authentication (C1).
    pub core_auth: CoreAuthEdge,
    /// Routing of catalog capabilities; `None` keeps B3's behaviour.
    pub split: Option<SplitEdge>,
}

/// What the edge needs to route catalog capabilities' requests.
#[derive(Clone)]
pub struct SplitEdge {
    pub routes: Arc<RouteTable>,
    /// Per capability ID.
    pub gates: Arc<BTreeMap<String, Arc<Gate>>>,
    /// The authenticator the capability edge uses (the legacy JWT shim).
    pub auth: Arc<dyn AsyncAuthenticator>,
    pub profile: ErrorProfile,
    pub cors: Arc<CorsPolicy>,
}

/// How a request is handled on the split path.
enum SplitKind {
    Route(SplitRoute),
    /// Implicit HEAD on this GET route.
    Head(SplitRoute),
    /// A preflight for a path whose catalog routes serve these methods.
    Preflight(String, Vec<Method>),
}

impl ControllerEdge {
    /// An axum router; serve it with
    /// `into_make_service_with_connect_info::<ConnInfo>()`.
    pub fn router(self) -> axum::Router {
        axum::Router::new().fallback(move |ConnectInfo(conn): ConnectInfo<ConnInfo>, req: Request| {
            let edge = self.clone();
            async move { edge.dispatch(conn, req).await }
        })
    }

    pub async fn dispatch(&self, conn: ConnInfo, mut req: Request) -> Response {
        if req.extensions().get::<ConnectInfo<ConnInfo>>().is_none() {
            req.extensions_mut().insert(ConnectInfo(conn));
        }
        if let Some(login) = self.core_auth.local_login.clone() {
            let (m, p) = (req.method().as_str(), req.uri().path());
            if LOCAL_LOGIN_ROUTES.iter().any(|(lm, lp)| *lm == m && *lp == p) {
                strip_carriers(req.headers_mut());
                req.extensions_mut().insert(PeerAddr(conn.peer.ip()));
                use tower::ServiceExt;
                return match login.oneshot(req).await {
                    Ok(r) => r,
                    Err(e) => match e {},
                };
            }
        }
        if let Some(split) = &self.split {
            if let Some(kind) = split_kind(split, &req) {
                return self.dispatch_split(split, kind, conn, req).await;
            }
        }
        // Core routes (A4.4 at the edge, as for split-out capabilities):
        // implicit HEAD on a GET-only core route, and the core-local CORS
        // policy on every answer. Preflights still reach the legacy tail,
        // which answers them as main.py did.
        // One route lookup per request here (the host's lookup resolves the
        // whole route set); HEAD looks up the GET route once more.
        let path = req.uri().path().to_string();
        let method = Method::parse(req.method().as_str());
        let host = &self.edge.host;
        let core = method.is_some_and(|m| host.is_core_route(m, &path));
        let core_head = !core && method == Some(Method::Head) && host.is_core_route(Method::Get, &path);
        if core || core_head {
            return self.dispatch_core(conn, req, core_head).await;
        }
        match self.prepare_routed(conn, req, false) {
            Ok(req) => self.edge.dispatch(req).await,
            Err(response) => *response,
        }
    }

    /// A reserved core route: served by the core's router.
    async fn dispatch_core(&self, conn: ConnInfo, mut req: Request, head: bool) -> Response {
        let request_headers = req.headers().clone();
        if head {
            *req.method_mut() = axum::http::Method::GET;
            req.headers_mut().remove("idempotency-key");
        }
        let mut response = match self.prepare_routed(conn, req, true) {
            Ok(req) => self.edge.dispatch(req).await,
            Err(response) => *response,
        };
        if head {
            use axum::body::HttpBody;
            let exact = response.body().size_hint().exact();
            if let (Some(n), false) = (exact, response.headers().contains_key(axum::http::header::CONTENT_LENGTH)) {
                response.headers_mut().insert(axum::http::header::CONTENT_LENGTH, HeaderValue::from(n));
            }
            *response.body_mut() = axum::body::Body::empty();
        }
        if let Some(split) = &self.split {
            split.cors.apply(&request_headers, &mut response);
        }
        response
    }

    async fn dispatch_split(&self, split: &SplitEdge, kind: SplitKind, conn: ConnInfo, mut req: Request) -> Response {
        let method = req.method().to_string();
        let request_id = req
            .headers()
            .get("idempotency-key")
            .and_then(|v| v.to_str().ok())
            .filter(|k| ozma_capability::naming::valid_request_id(k))
            .unwrap_or("")
            .to_string();
        let request_headers = req.headers().clone();
        let (route, head) = match kind {
            SplitKind::Preflight(capability, methods) => {
                let response = split.cors.preflight(&request_headers, &methods);
                audit(&capability, "preflight", None, &method, &request_id, response.status().as_u16(), "edge-cors");
                return response;
            }
            SplitKind::Route(r) => (r, false),
            SplitKind::Head(r) => (r, true),
        };
        let audit = |implementation, status, by| audit(&route.capability, &route.id, implementation, &method, &request_id, status, by);
        let pass = split.gates.get(&route.capability).and_then(|g| g.enter());
        let Some(pass) = pass else {
            audit(None, 503, "edge-gate");
            let mut r = ozma_capability::edge::fault(Fault::Unavailable);
            split.cors.apply(&request_headers, &mut r);
            return r;
        };
        if head {
            // A4.4 implicit HEAD: forwarded as GET, keeps no receipt.
            *req.method_mut() = axum::http::Method::GET;
            req.headers_mut().remove("idempotency-key");
        }
        let implementation = pass.implementation;
        let (mut response, by) = if implementation == Implementation::Legacy {
            match self.prepare(conn, req) {
                Ok(req) => (self.edge.dispatch(req).await, "capability"),
                Err(r) => (*r, "edge"),
            }
        } else {
            match self.prepare_split(split, &route, req).await {
                Ok(req) => match self.edge.host.route_owner(Method::parse(req.method().as_str()).unwrap_or(Method::Get), req.uri().path()) {
                    RouteLookup::Capability(o) if o.capability == route.capability => (self.edge.dispatch(req).await, "capability"),
                    _ => (ozma_capability::edge::fault(Fault::Unavailable), "edge-owner"),
                },
                Err(r) => (*r, "edge-auth"),
            }
        };
        if head {
            // Keep the GET answer's length; the body goes.
            use axum::body::HttpBody;
            let exact = response.body().size_hint().exact();
            if let (Some(n), false) = (exact, response.headers().contains_key(axum::http::header::CONTENT_LENGTH)) {
                response.headers_mut().insert(axum::http::header::CONTENT_LENGTH, HeaderValue::from(n));
            }
            *response.body_mut() = axum::body::Body::empty();
        }
        split.cors.apply(&request_headers, &mut response);
        audit(Some(implementation), response.status().as_u16(), by);
        drop(pass);
        response
    }

    /// A request for a capability other than `legacy`: spoofed carrier
    /// headers removed, wire bounds checked, and with the legacy error
    /// profile the legacy controller's credential and scope check.
    async fn prepare_split(&self, split: &SplitEdge, route: &SplitRoute, mut req: Request) -> Result<Request, Box<Response>> {
        if req.uri().query().is_some_and(|q| q.chars().count() > MAX_QUERY_CHARS) {
            return Err(detail(StatusCode::URI_TOO_LONG, "query too long"));
        }
        let headers = req.headers_mut();
        let carried: Vec<HeaderName> = headers
            .keys()
            .filter(|n| n.as_str().starts_with(CARRIER_PREFIX))
            .cloned()
            .collect();
        for name in carried {
            headers.remove(name);
        }
        check_head(req.headers(), req.uri())?;
        if let Some(ConnectInfo(conn)) = req.extensions().get::<ConnectInfo<ConnInfo>>().copied() {
            req.extensions_mut().insert(PeerAddr(conn.peer.ip()));
        }
        if split.profile == ErrorProfile::Legacy {
            let (parts, body) = req.into_parts();
            match split.auth.authenticate(&parts).await {
                None => return Err(Box::new(legacy_unauthenticated())),
                Some(a) if !legacy_has_scope(&a.scopes, route.scope) => {
                    return Err(Box::new(legacy_scope_denied(route.scope)));
                }
                Some(_) => {}
            }
            req = Request::from_parts(parts, body);
        }
        Ok(req)
    }

    /// Apply steps 1 to 6 of the module docs.
    pub fn prepare(&self, conn: ConnInfo, req: Request) -> Result<Request, Box<Response>> {
        let core_route =
            Method::parse(req.method().as_str()).is_some_and(|m| self.edge.host.is_core_route(m, req.uri().path()));
        self.prepare_routed(conn, req, core_route)
    }

    /// [`Self::prepare`] when the caller already knows whether the request
    /// is for a reserved core route.
    fn prepare_routed(&self, conn: ConnInfo, mut req: Request, core_route: bool) -> Result<Request, Box<Response>> {
        let path = req.uri().path().to_string();
        let query = req.uri().query().map(str::to_string);
        if path.starts_with(TUNNEL_PREFIX) {
            return Err(detail(StatusCode::NOT_FOUND, "Not Found"));
        }
        if query.as_deref().is_some_and(|q| q.chars().count() > MAX_QUERY_CHARS) {
            return Err(detail(StatusCode::URI_TOO_LONG, "query too long"));
        }
        strip_carriers(req.headers_mut());
        let mut req = if core_route {
            req.extensions_mut().insert(PeerAddr(conn.peer.ip()));
            req.extensions_mut().insert(ConnectInfo(conn.peer));
            req
        } else {
            if path.chars().count() > MAX_HEADER_VALUE_CHARS {
                return Err(detail(StatusCode::URI_TOO_LONG, "path too long"));
            }
            self.core_auth.prepare.prepare(req, conn.peer, plain_path(&path))?
        };
        add_addresses(req.headers_mut(), conn);
        check_head(req.headers(), req.uri())?;
        Ok(req)
    }
}

/// How a request takes the split path, if it does. WebSocket upgrades and
/// paths no template can match stay on the legacy tunnels.
fn split_kind(split: &SplitEdge, req: &Request) -> Option<SplitKind> {
    let path = req.uri().path();
    if path.starts_with(TUNNEL_PREFIX) || !plain_path(path) || req.headers().contains_key(axum::http::header::UPGRADE) {
        return None;
    }
    if is_preflight(req.method(), req.headers()) {
        let (capability, methods) = split.routes.methods_at(path)?;
        return Some(SplitKind::Preflight(capability, methods));
    }
    let method = Method::parse(req.method().as_str())?;
    if let Some(r) = split.routes.classify(method, path) {
        return Some(SplitKind::Route(r));
    }
    if method == Method::Head {
        return split.routes.classify(Method::Get, path).map(SplitKind::Head);
    }
    None
}

fn audit(
    capability: &str,
    route: &str,
    implementation: Option<Implementation>,
    method: &str,
    request_id: &str,
    status: u16,
    answered_by: &str,
) {
    let fault = match (answered_by, status) {
        ("edge-gate" | "edge-owner", _) => "unavailable",
        (_, 401) => "unauthenticated",
        (_, 403) => "denied",
        (_, 503) => "unavailable",
        (_, 504) => "uncertain",
        (_, 502) => "backend_unavailable",
        _ => "none",
    };
    tracing::info!(target: "ozma_controller::audit", capability, route, method, request_id,
        implementation = implementation.map(Implementation::holder).unwrap_or("none"),
        selection = implementation.map(Implementation::as_str).unwrap_or("none"),
        status, answered_by, fault, "{capability} request");
}

/// `auth_middleware`'s 401, keys in its order.
fn legacy_unauthenticated() -> Response {
    (
        StatusCode::UNAUTHORIZED,
        [(axum::http::header::CONTENT_TYPE, "application/json")],
        r#"{"error":"Authentication required","auth_enabled":true}"#,
    )
        .into_response()
}

/// `_scope_denied(required)`, keys in its order.
fn legacy_scope_denied(scope: ozma_capability::scopes::Scope) -> Response {
    (
        StatusCode::FORBIDDEN,
        [(axum::http::header::CONTENT_TYPE, "application/json")],
        format!(r#"{{"detail":{{"code":"insufficient_scope","message":"Scope '{}' required"}}}}"#, scope.as_str()),
    )
        .into_response()
}

/// Remove every client-sent `x-ozma-legacy-*` header.
fn strip_carriers(headers: &mut HeaderMap) {
    let carried: Vec<HeaderName> = headers
        .keys()
        .filter(|n| n.as_str().starts_with(CARRIER_PREFIX))
        .cloned()
        .collect();
    for name in carried {
        headers.remove(name);
    }
}

/// The TCP peer and local address the Python controller reads as
/// `request.client` / `scope["server"]`.
fn add_addresses(h: &mut HeaderMap, conn: ConnInfo) {
    h.insert(CLIENT_HOST_HEADER, header_value(&conn.peer.ip().to_string()));
    h.insert(CLIENT_PORT_HEADER, header_value(&conn.peer.port().to_string()));
    if let Some(local) = conn.local {
        h.insert(SERVER_HOST_HEADER, header_value(&local.ip().to_string()));
        h.insert(SERVER_PORT_HEADER, header_value(&local.port().to_string()));
    }
}

/// A raw path some `legacy` template matches as received.
pub fn plain_path(path: &str) -> bool {
    path.len() > 1
        && path.chars().count() <= MAX_RAW_PATH_CHARS
        && valid_raw_path(path)
        && !path.ends_with('/')
        && !path.contains("//")
}

fn check_head(headers: &HeaderMap, uri: &Uri) -> Result<(), Box<Response>> {
    if headers.len() > MAX_HEADERS {
        return Err(detail(StatusCode::REQUEST_HEADER_FIELDS_TOO_LARGE, "too many headers"));
    }
    let mut bytes = uri.path().len() + uri.query().map_or(0, str::len);
    for (name, value) in headers {
        if value.len() > MAX_HEADER_VALUE_CHARS {
            return Err(detail(StatusCode::REQUEST_HEADER_FIELDS_TOO_LARGE, "header value too long"));
        }
        // JSON escaping can double a value; count it twice to stay in one frame.
        bytes += name.as_str().len() + 2 * value.len() + 8;
    }
    if bytes > MAX_REQUEST_HEAD_BYTES {
        return Err(detail(StatusCode::REQUEST_HEADER_FIELDS_TOO_LARGE, "request head too large"));
    }
    Ok(())
}

fn header_value(s: &str) -> HeaderValue {
    HeaderValue::from_str(s).expect("address text is a valid header value")
}

/// A FastAPI-shaped error (`{"detail": ...}`).
fn detail(code: StatusCode, detail: &str) -> Box<Response> {
    Box::new((code, axum::Json(serde_json::json!({ "detail": detail }))).into_response())
}

#[cfg(test)]
mod tests {
    use super::*;

    use axum::body::Body;
    use ozma_capability::host::{Host, HostConfig, NoCoreService};
    use ozma_capability::signing::ManifestVerifier;
    use ozma_controller_auth::authn::{AuthConfig, CoreAuth, NodeTokens};
    use ozma_controller_auth::CoreAuthenticator;

    struct NoTokens;

    impl NodeTokens for NoTokens {
        fn find_by_token(&self, _token: &str) -> Option<String> {
            None
        }
    }

    /// An edge with core auth `enabled` or not, and no worker.
    fn edge_with(enabled: bool) -> (tempfile::TempDir, ControllerEdge) {
        let dir = tempfile::tempdir().unwrap();
        let host = Host::new(
            HostConfig::new(crate::legacy::core_descriptor()),
            ManifestVerifier::default_policy(&[]).unwrap(),
            Arc::new(NoCoreService),
        );
        let paths = ozma_controller_keystore::KeyPaths::in_dir(&dir.path().join("state"));
        let auth = CoreAuth::new(
            AuthConfig {
                enabled,
                ..Default::default()
            },
            Arc::new(ozma_controller_auth::users::UserStore::open(dir.path().join("users.json"))),
            Arc::new(ozma_controller_keystore::JwtKeyRing::open(&paths).unwrap()),
            Arc::new(ozma_controller_keystore::revocation::RevocationList::open(paths.jwt_revocations()).unwrap()),
            Arc::new(ozma_controller_auth::sessions::SessionStore::new(60)),
            Arc::new(NoTokens),
        );
        let doc = crate::legacy::document(&crate::legacy::launcher_digest()).unwrap();
        let prepare = CoreEdge::new(
            auth.clone(),
            ozma_controller_auth::legacy_policy::routes(crate::legacy::ROUTE_TIMEOUT_MS),
            doc.manifest.routes.clone(),
        );
        let edge = ControllerEdge {
            edge: Edge::new(host, Arc::new(CoreAuthenticator(auth))),
            core_auth: CoreAuthEdge {
                prepare,
                local_login: None,
            },
            split: None,
        };
        (dir, edge)
    }

    fn edge() -> (tempfile::TempDir, ControllerEdge) {
        edge_with(false)
    }

    fn conn() -> ConnInfo {
        ConnInfo {
            peer: "10.0.0.9:50123".parse().unwrap(),
            local: Some("10.0.0.1:7380".parse().unwrap()),
        }
    }

    fn get(uri: &str, headers: &[(&str, &str)]) -> Request {
        let mut b = axum::http::Request::builder().uri(uri);
        for (n, v) in headers {
            b = b.header(*n, *v);
        }
        b.body(Body::empty()).unwrap()
    }

    #[test]
    fn plain_paths() {
        assert!(plain_path("/api/v1/nodes"));
        assert!(plain_path("/api/v1/media/items/a%2Fb"));
        for p in ["/", "/ui/", "/a//b", "/a b", "/a\"b", "/%zz"] {
            assert!(!plain_path(p), "{p}");
        }
    }

    #[test]
    fn spoofed_carriers_removed_addresses_carried_no_credential_carrier() {
        let (_d, e) = edge();
        let req = e
            .prepare(
                conn(),
                get(
                    "/api/v1/status?x=1",
                    &[
                        ("authorization", "Bearer t"),
                        ("cookie", "a=1"),
                        ("x-ozma-legacy-client-host", "127.0.0.1"),
                        ("x-ozma-legacy-credential-authorization", "Bearer forged"),
                    ],
                ),
            )
            .unwrap();
        let h = req.headers();
        // The pass-through is gone: credentials are never carried (the host
        // strips them), forged carriers never pass.
        assert!(h.get("x-ozma-legacy-credential-authorization").is_none());
        assert!(h.get("x-ozma-legacy-credential-cookie").is_none());
        assert_eq!(h[CLIENT_HOST_HEADER], "10.0.0.9");
        assert_eq!(h[CLIENT_PORT_HEADER], "50123");
        assert_eq!(h[SERVER_PORT_HEADER], "7380");
        assert!(h.get(RAW_PATH_HEADER).is_none());
        assert_eq!(req.uri(), "/api/v1/status?x=1");
    }

    #[test]
    fn core_routes_get_the_peer_and_keep_their_credentials() {
        let (_d, e) = edge_with(true);
        let req = e.prepare(conn(), get("/api/v1/nodes", &[("authorization", "Bearer t")])).unwrap();
        assert_eq!(req.headers()["authorization"], "Bearer t");
        assert_eq!(req.extensions().get::<ConnectInfo<SocketAddr>>().unwrap().0, conn().peer);
        // A legacy route without credentials: the core answers 401.
        assert_eq!(e.prepare(conn(), get("/api/v1/status", &[])).unwrap_err().status(), 401);
    }

    #[test]
    fn tunnels() {
        let (_d, e) = edge();
        let req = e.prepare(conn(), get("/?a=b", &[])).unwrap();
        assert!(req.uri().path().starts_with(TUNNEL_PREFIX), "{}", req.uri());
        assert_eq!(req.uri().query(), Some("a=b"));
        assert_eq!(req.headers()[RAW_PATH_HEADER], "/");
        let req = e.prepare(conn(), get("/ui/", &[])).unwrap();
        assert_eq!(req.headers()[RAW_PATH_HEADER], "/ui/");
        let req = e
            .prepare(conn(), get("/api/v1/events?token=x", &[("upgrade", "websocket"), ("connection", "upgrade")]))
            .unwrap();
        assert_eq!(req.uri(), WS_TUNNEL_PATH);
        assert_eq!(req.headers()[RAW_PATH_HEADER], "/api/v1/events");
    }

    #[test]
    fn refusals() {
        let (_d, e) = edge();
        assert_eq!(e.prepare(conn(), get("/_ozma/legacy/ws", &[])).unwrap_err().status(), 404);
        assert_eq!(e.prepare(conn(), get("/_ozma/legacy/core", &[])).unwrap_err().status(), 404);
        let long = format!("/x?{}", "q".repeat(MAX_QUERY_CHARS + 1));
        assert_eq!(e.prepare(conn(), get(&long, &[])).unwrap_err().status(), 414);
        let big = "v".repeat(MAX_HEADER_VALUE_CHARS + 1);
        assert_eq!(e.prepare(conn(), get("/x", &[("x-big", &big)])).unwrap_err().status(), 431);
        let mut req = get("/x", &[]);
        for i in 0..MAX_HEADERS {
            req.headers_mut().insert(HeaderName::try_from(format!("x-h{i}")).unwrap(), HeaderValue::from_static("1"));
        }
        assert_eq!(e.prepare(conn(), req).unwrap_err().status(), 431);
    }
}
