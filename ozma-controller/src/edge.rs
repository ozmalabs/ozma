// SPDX-License-Identifier: AGPL-3.0-only
//! The controller edge in front of [`ozma_capability::edge::Edge`].
//!
//! Before a request reaches the capability edge, this layer:
//!
//! 1. removes every client-sent `x-ozma-legacy-*` header, so only the core
//!    sets them;
//! 2. refuses client requests for the tunnel paths ([`TUNNEL_PREFIX`]);
//! 3. moves the request onto a tunnel path when no route template can
//!    match its raw path (`/`, a trailing slash, an empty segment, bytes
//!    outside the wire's raw-path grammar) or when it is a WebSocket
//!    upgrade, carrying the raw path in `x-ozma-legacy-raw-path`;
//! 4. with the transitional credential pass-through on, moves
//!    `authorization`, `cookie` and `proxy-authorization` (which the host
//!    strips by contract) into `x-ozma-legacy-credential-<name>`, and adds
//!    the TCP peer and local address the Python controller reads as
//!    `request.client` / `scope["server"]` (its WireGuard and loopback
//!    trust rules depend on the client address);
//! 5. answers 414 or 431 for a request the wire cannot carry, rather than
//!    letting it reach the capability connection.
//!
//! The launcher reverses 3 and 4 before the app sees the request. The
//! pass-through is core-local configuration for the capability with ID
//! `legacy` only; it is not a manifest field or a contract change, and is
//! off whenever the core authenticates.
//!
//! With `--core-auth` (C1), steps 3 and 4 are replaced by
//! [`ozma_controller_auth::edge::CoreEdge::prepare`]: the core authenticates
//! for the route's class, answers 401/403 itself, forwards principal and
//! scopes, and picks the tunnel path by class. The addresses are still
//! carried (they are not credentials; handlers log and rate-limit by them).
//! Core routes (`POST /api/v1/auth/token`, the user routes) go to the
//! core's router, and with the IdP enabled so do the local-login routes.

use std::net::SocketAddr;

use axum::extract::connect_info::{ConnectInfo, Connected};
use axum::extract::Request;
use axum::http::{HeaderMap, HeaderName, HeaderValue, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use axum::serve::IncomingStream;
use ozma_capability::edge::Edge;
use ozma_capability::manifest::Method;
use ozma_capability::naming::valid_raw_path;
use ozma_controller_auth::authn::PeerAddr;
use ozma_controller_auth::edge::CoreEdge;

pub use crate::legacy::{RAW_TUNNEL_PATH, TUNNEL_PREFIX, WS_TUNNEL_PATH};

pub const CARRIER_PREFIX: &str = "x-ozma-legacy-";
pub const CREDENTIAL_PREFIX: &str = "x-ozma-legacy-credential-";
pub const RAW_PATH_HEADER: &str = "x-ozma-legacy-raw-path";
pub const CLIENT_HOST_HEADER: &str = "x-ozma-legacy-client-host";
pub const CLIENT_PORT_HEADER: &str = "x-ozma-legacy-client-port";
pub const SERVER_HOST_HEADER: &str = "x-ozma-legacy-server-host";
pub const SERVER_PORT_HEADER: &str = "x-ozma-legacy-server-port";

/// Headers the host strips that the pass-through carries instead.
pub const CREDENTIAL_HEADERS: [&str; 3] = ozma_capability::host::STRIPPED_HEADERS;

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
    /// Transitional credential pass-through for the `legacy` capability
    /// (on exactly when `core_auth` is `None`).
    pub legacy_passthrough: bool,
    pub core_auth: Option<CoreAuthEdge>,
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
        if let Some(login) = self.core_auth.as_ref().and_then(|c| c.local_login.clone()) {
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
        match self.prepare(conn, req) {
            Ok(req) => self.edge.dispatch(req).await,
            Err(response) => *response,
        }
    }

    /// Apply steps 1 to 5 of the module docs.
    pub fn prepare(&self, conn: ConnInfo, mut req: Request) -> Result<Request, Box<Response>> {
        let path = req.uri().path().to_string();
        let query = req.uri().query().map(str::to_string);
        if path.starts_with(TUNNEL_PREFIX) {
            return Err(detail(StatusCode::NOT_FOUND, "Not Found"));
        }
        if query.as_deref().is_some_and(|q| q.chars().count() > MAX_QUERY_CHARS) {
            return Err(detail(StatusCode::URI_TOO_LONG, "query too long"));
        }
        strip_carriers(req.headers_mut());
        if let Some(core) = &self.core_auth {
            let core_route = Method::parse(req.method().as_str()).is_some_and(|m| self.edge.host.is_core_route(m, &path));
            let mut req = if core_route {
                req.extensions_mut().insert(PeerAddr(conn.peer.ip()));
                req
            } else {
                core.prepare.prepare(req, conn.peer, plain_path(&path))?
            };
            add_addresses(req.headers_mut(), conn);
            check_head(req.headers(), req.uri())?;
            return Ok(req);
        }
        let upgrade = req.method() == axum::http::Method::GET
            && req
                .headers()
                .get(axum::http::header::UPGRADE)
                .is_some_and(|v| v.as_bytes().eq_ignore_ascii_case(b"websocket"));
        let tunnel = if upgrade {
            Some(WS_TUNNEL_PATH)
        } else if !plain_path(&path) {
            Some(RAW_TUNNEL_PATH)
        } else {
            None
        };
        if let Some(tunnel) = tunnel {
            if path.chars().count() > MAX_HEADER_VALUE_CHARS {
                return Err(detail(StatusCode::URI_TOO_LONG, "path too long"));
            }
            let value = HeaderValue::from_str(&path)
                .map_err(|_| detail(StatusCode::BAD_REQUEST, "invalid path"))?;
            req.headers_mut().insert(RAW_PATH_HEADER, value);
            let target = match &query {
                Some(q) => format!("{tunnel}?{q}"),
                None => tunnel.to_string(),
            };
            *req.uri_mut() = Uri::try_from(target).map_err(|_| detail(StatusCode::BAD_REQUEST, "invalid query"))?;
        }
        if self.legacy_passthrough {
            carry_credentials(req.headers_mut());
            add_addresses(req.headers_mut(), conn);
        }
        check_head(req.headers(), req.uri())?;
        Ok(req)
    }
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

fn carry_credentials(headers: &mut HeaderMap) {
    for name in CREDENTIAL_HEADERS {
        let values: Vec<HeaderValue> = headers.get_all(name).iter().cloned().collect();
        if values.is_empty() {
            continue;
        }
        headers.remove(name);
        let carrier = HeaderName::try_from(format!("{CREDENTIAL_PREFIX}{name}")).expect("static header name");
        for v in values {
            headers.append(carrier.clone(), v);
        }
    }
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
    use std::sync::Arc;

    use axum::body::Body;
    use ozma_capability::edge::Anonymous;
    use ozma_capability::host::{Host, HostConfig, NoCoreService};
    use ozma_capability::signing::ManifestVerifier;

    fn edge() -> ControllerEdge {
        let host = Host::new(
            HostConfig::new(crate::legacy::core_descriptor(false)),
            ManifestVerifier::default_policy(&[]).unwrap(),
            Arc::new(NoCoreService),
        );
        ControllerEdge {
            edge: Edge::new(host, Arc::new(Anonymous)),
            legacy_passthrough: true,
            core_auth: None,
        }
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
    fn credentials_and_addresses_carried_spoofed_carriers_removed() {
        let req = edge()
            .prepare(
                conn(),
                get(
                    "/api/v1/nodes?x=1",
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
        assert!(h.get("authorization").is_none() && h.get("cookie").is_none());
        let auth: Vec<_> = h.get_all("x-ozma-legacy-credential-authorization").iter().collect();
        assert_eq!(auth, vec!["Bearer t"]);
        assert_eq!(h["x-ozma-legacy-credential-cookie"], "a=1");
        assert_eq!(h[CLIENT_HOST_HEADER], "10.0.0.9");
        assert_eq!(h[CLIENT_PORT_HEADER], "50123");
        assert_eq!(h[SERVER_PORT_HEADER], "7380");
        assert!(h.get(RAW_PATH_HEADER).is_none());
        assert_eq!(req.uri(), "/api/v1/nodes?x=1");
    }

    #[test]
    fn tunnels() {
        let req = edge().prepare(conn(), get("/?a=b", &[])).unwrap();
        assert_eq!(req.uri(), "/_ozma/legacy/http?a=b");
        assert_eq!(req.headers()[RAW_PATH_HEADER], "/");
        let req = edge().prepare(conn(), get("/ui/", &[])).unwrap();
        assert_eq!(req.headers()[RAW_PATH_HEADER], "/ui/");
        let req = edge()
            .prepare(conn(), get("/api/v1/events?token=x", &[("upgrade", "websocket"), ("connection", "upgrade")]))
            .unwrap();
        assert_eq!(req.uri(), "/_ozma/legacy/ws?token=x");
        assert_eq!(req.headers()[RAW_PATH_HEADER], "/api/v1/events");
    }

    #[test]
    fn refusals() {
        let e = edge();
        assert_eq!(e.prepare(conn(), get("/_ozma/legacy/ws", &[])).unwrap_err().status(), 404);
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
