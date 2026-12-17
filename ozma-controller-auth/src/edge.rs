// SPDX-License-Identifier: AGPL-3.0-only
//! The controller edge with core authentication (`--core-auth`).
//!
//! [`CoreEdge::prepare`] runs on every request for the `legacy` capability
//! before [`ozma_capability::edge::Edge::dispatch`]:
//!
//! 1. finds the request's route class: from the legacy manifest route the
//!    path resolves to, or, for a request that must travel on a tunnel path
//!    (raw paths no template matches, WebSocket upgrades, service-proxy
//!    requests with a peer grant token), from [`legacy_policy::classify`];
//! 2. authenticates for that class and answers 401/403 itself, with the
//!    bodies the Python middleware returned (`{"error": "Authentication
//!    required", "auth_enabled": true}`, `insufficient_scope`,
//!    `mesh_node_token_required`);
//! 3. records the decision as a [`Decided`] extension, which
//!    [`CoreAuthenticator`](crate::authn::CoreAuthenticator) hands to the
//!    host, so the capability receives `context.principal` and `scopes`
//!    and never a credential (the host strips `authorization`, `cookie` and
//!    `proxy-authorization`);
//! 4. on a WebSocket upgrade reads the JWT from `token` and removes it from
//!    the forwarded query (EDGE-WS-AUTH);
//! 5. with a valid `ozma_session` cookie adds `x-ozma-legacy-session-user`
//!    (the service-proxy login gate). The caller has already removed every
//!    client-sent `x-ozma-legacy-*` header. On capability-credential routes
//!    the `authorization` header stays where it is: those routes declare
//!    route `credential` (ABI 1.2, B1.2), and the host forwards it only as
//!    `context.credential` (INT-1's carrier header is retired).

use std::net::SocketAddr;
use std::sync::Arc;

use axum::extract::Request;
use axum::http::{HeaderName, HeaderValue, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use axum::Json;
use ozma_capability::manifest::{Method, Route};
use ozma_capability::routes::{resolve, Resolution, TemplateMatcher};
use serde_json::json;

use crate::api::{insufficient_scope, unauthenticated};
use crate::authn::{query_param, strip_query_param, CoreAuth, Decided, Identity, PeerAddr};
use crate::legacy_policy::{self, Class, LegacyRoutes};
use crate::scopes::Scope;

pub const RAW_PATH_HEADER: &str = "x-ozma-legacy-raw-path";
/// INT-1's credential carrier, retired at B1.2 (route `credential`, ABI
/// 1.2): the edge no longer sets it. Kept so tests can check its absence.
pub const CREDENTIAL_AUTHORIZATION_HEADER: &str = "x-ozma-legacy-credential-authorization";
pub const SESSION_USER_HEADER: &str = "x-ozma-legacy-session-user";
pub const GRANT_TOKEN_HEADER: &str = "x-ozma-grant-token";
const SERVICE_PROXY_PREFIX: &str = "/api/v1/services/proxy/";

/// The edge's authentication step for the legacy capability.
#[derive(Clone)]
pub struct CoreEdge {
    pub auth: CoreAuth,
    lists: Arc<LegacyRoutes>,
    routes: Arc<Vec<Route>>,
}

impl std::fmt::Debug for CoreEdge {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CoreEdge").field("routes", &self.routes.len()).finish()
    }
}

/// Percent-decode a raw path (Starlette's `request.url.path`).
pub fn decode_path(raw: &str) -> String {
    let b = raw.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            let hex = |c: u8| (c as char).to_digit(16);
            if let (Some(h), Some(l)) = (hex(b[i + 1]), hex(b[i + 2])) {
                out.push((h * 16 + l) as u8);
                i += 3;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn body(code: StatusCode, v: serde_json::Value) -> Box<Response> {
    Box::new((code, Json(v)).into_response())
}

fn mesh_node_token_required() -> Box<Response> {
    Box::new(crate::api::coded(
        StatusCode::UNAUTHORIZED,
        "mesh_node_token_required",
        "a node bearer token is required; provision it via the controller registration response or the mesh enrollment token endpoint",
    ))
}

impl CoreEdge {
    /// `routes` must be the legacy manifest's parsed routes, generated from
    /// `lists` ([`legacy_policy::routes`]).
    pub fn new(auth: CoreAuth, lists: LegacyRoutes, routes: Vec<Route>) -> Self {
        Self {
            auth,
            lists: Arc::new(lists),
            routes: Arc::new(routes),
        }
    }

    fn resolve_class(&self, method: Method, path: &str) -> Option<Class> {
        match resolve(&TemplateMatcher, self.routes.iter().map(|r| (r.id.clone(), r.shape())), method, path) {
            Resolution::Route(id, _) => {
                let r = self.routes.iter().find(|r| r.id == id)?;
                Some(legacy_policy::class_of_route(&r.id, r.is_unauthenticated(), r.scope, &self.lists))
            }
            _ => None,
        }
    }

    /// Steps 1 to 5 of the module docs. `plain` says whether a legacy route
    /// template can match the raw path as received.
    pub fn prepare(&self, mut req: Request, peer: SocketAddr, plain: bool) -> Result<Request, Box<Response>> {
        req.extensions_mut().insert(PeerAddr(peer.ip()));
        let raw_path = req.uri().path().to_string();
        let query = req.uri().query().unwrap_or("").to_string();
        let method_text = req.method().as_str().to_string();
        let upgrade = req.method() == axum::http::Method::GET
            && req
                .headers()
                .get(axum::http::header::UPGRADE)
                .is_some_and(|v| v.as_bytes().eq_ignore_ascii_case(b"websocket"));
        let grant = raw_path.starts_with(SERVICE_PROXY_PREFIX)
            && req
                .headers()
                .get(GRANT_TOKEN_HEADER)
                .and_then(|v| v.to_str().ok())
                .is_some_and(|v| !v.trim().is_empty());
        let decoded = decode_path(&raw_path);

        let (class, tunnel) = if upgrade {
            let c = legacy_policy::classify(&method_text, &decoded, true);
            (c, Some(legacy_policy::tunnel_for(c, true)))
        } else if grant {
            (Class::Public, Some(legacy_policy::TUNNEL_GRANT))
        } else if !plain {
            let c = legacy_policy::classify(&method_text, &decoded, false);
            (c, Some(legacy_policy::tunnel_for(c, false)))
        } else {
            match Method::parse(&method_text).and_then(|m| self.resolve_class(m, &raw_path)) {
                Some(c) => (c, None),
                // No route: the host answers 404 or 405.
                None => (Class::Public, None),
            }
        };

        let ws_token = if upgrade { query_param(&query, "token") } else { None };
        let decision = match class {
            Class::Public | Class::CapabilityCredential => None,
            Class::NodeCredential(scope) => {
                match self.auth.authenticate_node(req.headers(), vec![scope]) {
                    Some(node) => Some(node),
                    None => match self.auth.authenticate(req.headers(), Some(peer.ip()), ws_token.as_deref()) {
                        Some(id) => Some(check(id, scope)?),
                        None if legacy_policy::NODE_TOKEN_PATHS.contains(&decoded.as_str()) => return Err(mesh_node_token_required()),
                        None => return Err(Box::new(crate::api::detail(StatusCode::UNAUTHORIZED, "Valid node bearer token required"))),
                    },
                }
            }
            Class::User(scope) => match self.auth.authenticate(req.headers(), Some(peer.ip()), ws_token.as_deref()) {
                Some(id) => Some(check(id, scope)?),
                None => return Err(Box::new(unauthenticated())),
            },
        };

        if let Some(user) = self.auth.session_user(req.headers()) {
            if let Ok(v) = HeaderValue::from_str(&user.id) {
                req.headers_mut().insert(HeaderName::from_static(SESSION_USER_HEADER), v);
            }
        }

        let forwarded_query = if upgrade { strip_query_param(&query, "token") } else { query.clone() };
        if tunnel.is_some() {
            let v = HeaderValue::from_str(&raw_path).map_err(|_| body(StatusCode::BAD_REQUEST, json!({"detail": "invalid path"})))?;
            req.headers_mut().insert(HeaderName::from_static(RAW_PATH_HEADER), v);
        }
        let target_path = tunnel.map(str::to_string).unwrap_or(raw_path);
        let target = if forwarded_query.is_empty() {
            target_path
        } else {
            format!("{target_path}?{forwarded_query}")
        };
        *req.uri_mut() = Uri::try_from(target).map_err(|_| body(StatusCode::BAD_REQUEST, json!({"detail": "invalid query"})))?;
        req.extensions_mut().insert(Decided(decision));
        Ok(req)
    }
}

fn check(id: Identity, scope: Scope) -> Result<Identity, Box<Response>> {
    if id.has(scope) {
        Ok(id)
    } else {
        Err(Box::new(insufficient_scope(scope)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;

    fn edge() -> (tempfile::TempDir, CoreEdge, String) {
        let (dir, auth) = crate::authn::tests::test_auth(true);
        let lists = legacy_policy::routes(1000);
        let routes: Vec<Route> = lists.routes.iter().map(|r| serde_json::from_value(r.clone()).unwrap()).collect();
        let admin = auth.issue("admin", &crate::scopes::ALL);
        (dir, CoreEdge::new(auth, lists, routes), admin)
    }

    fn req(method: &str, uri: &str, headers: &[(&str, &str)]) -> Request {
        let mut b = axum::http::Request::builder().method(method).uri(uri);
        for (n, v) in headers {
            b = b.header(*n, *v);
        }
        b.body(Body::empty()).unwrap()
    }

    fn peer() -> SocketAddr {
        "192.168.1.9:5000".parse().unwrap()
    }

    fn status(r: Result<Request, Box<Response>>) -> u16 {
        match r {
            Ok(_) => 0,
            Err(r) => r.status().as_u16(),
        }
    }

    #[test]
    fn decisions() {
        let (_d, e, admin) = edge();
        let bearer = format!("Bearer {admin}");
        assert_eq!(status(e.prepare(req("GET", "/api/v1/nodes", &[]), peer(), true)), 401);
        assert_eq!(status(e.prepare(req("POST", "/api/v1/nodes/register", &[]), peer(), true)), 0);
        let r = e.prepare(req("GET", "/api/v1/nodes", &[("authorization", &bearer)]), peer(), true).unwrap();
        assert!(r.extensions().get::<Decided>().unwrap().0.is_some());
        // Node credential on a node route, typed 401 without one.
        let r = e.prepare(req("POST", "/api/v1/turn/credentials", &[("authorization", "Bearer node-tok-1")]), peer(), true).unwrap();
        assert_eq!(r.extensions().get::<Decided>().unwrap().0.as_ref().unwrap().principal.id.as_wire(), "n1");
        let err = e.prepare(req("POST", "/api/v1/turn/credentials", &[]), peer(), true).unwrap_err();
        assert_eq!(err.status(), 401);
        // A node token is not a user credential elsewhere.
        assert_eq!(status(e.prepare(req("GET", "/api/v1/nodes", &[("authorization", "Bearer node-tok-1")]), peer(), true)), 401);
        // A capability-verified credential stays in authorization for the
        // host, which forwards it only as context.credential (ABI 1.2).
        let r = e.prepare(req("POST", "/api/v1/mesh/ca/enroll", &[("authorization", "Bearer one-time")]), peer(), true).unwrap();
        assert!(r.headers().get(CREDENTIAL_AUTHORIZATION_HEADER).is_none());
        assert_eq!(r.headers()["authorization"], "Bearer one-time");
    }

    #[test]
    fn websocket_token_and_tunnels() {
        let (_d, e, admin) = edge();
        let ws = [("upgrade", "websocket"), ("connection", "upgrade")];
        assert_eq!(status(e.prepare(req("GET", "/api/v1/events", &ws), peer(), true)), 401);
        let r = e.prepare(req("GET", &format!("/api/v1/events?a=1&token={admin}"), &ws), peer(), true).unwrap();
        assert_eq!(r.uri(), "/_ozma/legacy/ws?a=1");
        assert_eq!(r.headers()[RAW_PATH_HEADER], "/api/v1/events");
        let r = e.prepare(req("GET", &format!("/api/v1/input/n1/ws?token={admin}"), &ws), peer(), true).unwrap();
        assert_eq!(r.uri().path(), legacy_policy::TUNNEL_WS_WRITE);
        let r = e.prepare(req("GET", "/ui/", &[]), peer(), false).unwrap();
        assert_eq!(r.uri(), legacy_policy::TUNNEL_HTTP_PUBLIC);
        assert_eq!(status(e.prepare(req("GET", "/api/v1/users/", &[]), peer(), false)), 401);
        let r = e
            .prepare(req("GET", "/api/v1/services/proxy/svc/x", &[("x-ozma-grant-token", "g")]), peer(), true)
            .unwrap();
        assert_eq!(r.uri().path(), legacy_policy::TUNNEL_GRANT);
        assert_eq!(decode_path("/a%20b/%zz"), "/a b/%zz");
    }
}
