// SPDX-License-Identifier: AGPL-3.0-only
//! Route classes of the `legacy` capability with core authentication.
//!
//! A port of the Python auth middleware's tables (`api.py`:
//! `_AUTH_EXEMPT`, `_AUTH_EXEMPT_PREFIXES`, `_NODE_TOKEN_PATHS`,
//! `_ADMIN_PREFIXES`, `_READ_POST_EXACT`, `_required_scope` and the special
//! cases in `auth_middleware`). It serves two purposes:
//!
//! * [`routes`] generates the legacy manifest's route table, so the host
//!   enforces auth class and scope from manifest data (`auth: none` for
//!   public routes, `scope` for the rest);
//! * [`classify`] gives the class of a request the edge must send on a
//!   tunnel path (raw paths no template can match, WebSocket upgrades), for
//!   which the manifest's tunnel route alone cannot tell.
//!
//! Classes beyond `auth: none` and `scope` are core-local policy keyed by
//! route ID, like the unauthenticated-route policy: [`node_credential_routes`]
//! (the core `node_credentials` policy: the edge accepts a node bearer token
//! there) and [`capability_credential_routes`] (routes whose handler checks
//! a credential of its own that is not a user or node token: mesh-CA
//! enrollment tokens, peer grant tokens, component update tokens and
//! app-host publisher tokens). On the latter the edge forwards the
//! `authorization` header to the capability in a carrier; this is the one
//! remaining credential forward, listed for A4.4 (route `principals`).

use serde_json::{json, Value};

use crate::scopes::Scope;

/// HTTP tunnel paths, one per class (raw paths no template can match).
pub const TUNNEL_HTTP_PUBLIC: &str = "/_ozma/legacy/http";
pub const TUNNEL_HTTP_CREDENTIAL: &str = "/_ozma/legacy/http/credential";
pub const TUNNEL_HTTP_READ: &str = "/_ozma/legacy/http/read";
pub const TUNNEL_HTTP_WRITE: &str = "/_ozma/legacy/http/write";
pub const TUNNEL_HTTP_ADMIN: &str = "/_ozma/legacy/http/admin";
/// WebSocket tunnels (EDGE-WS-AUTH: scope checked at the upgrade).
pub const TUNNEL_WS_READ: &str = "/_ozma/legacy/ws";
pub const TUNNEL_WS_WRITE: &str = "/_ozma/legacy/ws/write";
/// Service-proxy requests carrying a peer grant token, which the
/// capability verifies (`x-ozma-grant-token` is not a stripped header).
pub const TUNNEL_GRANT: &str = "/_ozma/legacy/grant";

pub const APP_HOST_PATH: &str = "/api/v1/app-host/instances";

/// How a request to the legacy capability is authenticated.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Class {
    /// `auth: none`; credentials are stripped.
    Public,
    /// `auth: none`; `authorization` is carried for the capability's own check.
    CapabilityCredential,
    /// A node bearer token (or a user credential) with this scope.
    NodeCredential(Scope),
    /// A user credential with this scope.
    User(Scope),
}

const SAFE: [&str; 3] = ["GET", "HEAD", "OPTIONS"];
const ALL_METHODS: [&str; 7] = ["GET", "HEAD", "OPTIONS", "POST", "PUT", "PATCH", "DELETE"];
const WRITE_METHODS: [&str; 4] = ["POST", "PUT", "PATCH", "DELETE"];

/// `_AUTH_EXEMPT`, without `/api/v1/auth/token` (a core route) and the two
/// paths whose handler checks its own bearer credential.
pub const EXEMPT: [&str; 18] = [
    "/api/v1/enroll",
    "/api/v1/mobile/enroll",
    "/api/v1/mobile/renew",
    "/api/v1/nodes/register",
    "/api/v1/nodes/heartbeat",
    "/api/v1/mesh/ca",
    "/api/v1/connect/status",
    "/health",
    "/docs",
    "/openapi.json",
    "/redoc",
    "/.well-known/openid-configuration",
    "/auth/jwks",
    "/auth/login",
    "/auth/logout",
    "/auth/token",
    "/auth/userinfo",
    "/ui/setup",
];
/// Exempt paths whose handler reads a bearer credential of its own.
pub const EXEMPT_WITH_CREDENTIAL: [&str; 2] = ["/api/v1/mesh/ca/enroll", "/api/v1/shares/verify"];
/// `_AUTH_EXEMPT_PREFIXES` (without the trailing slash).
pub const EXEMPT_PREFIXES: [&str; 8] = [
    "/auth/login",
    "/auth/callback",
    "/console",
    "/terminal",
    "/.well-known",
    "/ui/assets",
    "/ui/setup-client",
    "/ui/models",
];
/// `_NODE_TOKEN_PATHS`.
pub const NODE_TOKEN_PATHS: [&str; 2] = ["/api/v1/turn/credentials", "/api/v1/mesh/ca/revocations"];
pub const CLIPBOARD_SYNC_PREFIX: &str = "/api/v1/clipboard/sync/nodes";
/// `_ADMIN_PREFIXES` (`/api/v1/security` is listed there but maps to read/write first).
pub const ADMIN_PREFIXES: [&str; 3] = ["/api/v1/users", "/api/v1/pairing", "/api/v1/mesh/pair"];
pub const READ_POST_EXACT: [&str; 11] = [
    "/api/v1/codecs/resolve",
    "/api/v1/screen/read",
    "/api/v1/screen/read-prompt",
    "/api/v1/screen/find-button",
    "/api/v1/screen/vectors",
    "/api/v1/vision/detect",
    "/api/v1/metrics/query",
    "/api/v1/bluetooth/pair-keys/export",
    "/api/v1/audio/room-correction/detect-phone",
    "/api/v1/audio/media/artwork",
    "/api/v1/descriptions/describe",
];

fn under(path: &str, prefix: &str) -> bool {
    path == prefix || path.strip_prefix(prefix).is_some_and(|r| r.starts_with('/'))
}

fn is_read_post(path: &str) -> bool {
    READ_POST_EXACT.contains(&path)
        || (path.starts_with("/api/v1/cameras/") && path.ends_with("/advise"))
        || (path.starts_with("/api/v1/captures/") && path.ends_with("/ocr"))
        || (path.starts_with("/api/v1/nodes/") && (path.ends_with("/rpa/screenshot") || path.ends_with("/rpa/ocr")))
}

/// `_required_scope(method, path)`. The `esphome.action:<device>:<entity>`
/// scope Python requires for ESPHome actions is held only through admin
/// (no role grants it), so it maps to admin here.
pub fn required_scope(method: &str, path: &str) -> Scope {
    let safe = SAFE.contains(&method);
    let rw = if safe { Scope::Read } else { Scope::Write };
    const ESPHOME: &str = "/api/v1/esphome/devices/";
    if method == "POST" {
        if let Some(rest) = path.strip_prefix(ESPHOME) {
            let parts: Vec<&str> = rest.split('/').collect();
            if parts.len() >= 4 && parts[1] == "entities" && parts.last() == Some(&"action") {
                return Scope::Admin;
            }
        }
    }
    if under(path, "/api/v1/security") || path == "/api/v1/users/me" {
        return rw;
    }
    if ADMIN_PREFIXES.iter().any(|p| under(path, p)) {
        return Scope::Admin;
    }
    if !safe && (under(path, "/api/v1/wg/peer") || under(path, "/api/v1/peers")) {
        return Scope::Admin;
    }
    if method == "POST" && is_read_post(path) {
        return Scope::Read;
    }
    rw
}

/// The class of `method path` (decoded path, as `request.url.path`), in the
/// middleware's order. WebSocket upgrades bypass Python's HTTP middleware;
/// their handlers require an authenticated caller, write scope for input.
pub fn classify(method: &str, path: &str, websocket: bool) -> Class {
    if websocket {
        let input = path.starts_with("/api/v1/input/") && path.ends_with("/ws");
        return Class::User(if input { Scope::Write } else { Scope::Read });
    }
    let app_host = (method == "POST" && path == APP_HOST_PATH)
        || (matches!(method, "PUT" | "DELETE") && path.rsplit_once('/').is_some_and(|(p, _)| p == APP_HOST_PATH));
    if app_host {
        return Class::CapabilityCredential;
    }
    if method == "POST" && path.starts_with("/api/v1/software/hosts/") && path.ends_with("/inventory") {
        return Class::Public;
    }
    if path.starts_with("/api/v1/clipboard/sync/nodes/") {
        return Class::NodeCredential(required_scope(method, path));
    }
    let seg: Vec<&str> = path.split('/').collect();
    let component_status = method == "POST"
        && seg.len() == 7
        && seg[..5] == ["", "api", "v1", "node-components", "nodes"]
        && !seg[5].is_empty()
        && seg[6] == "status";
    if (method == "GET" && path.starts_with("/api/v1/node-components/nodes/")) || component_status {
        return Class::CapabilityCredential;
    }
    if EXEMPT_WITH_CREDENTIAL.contains(&path) {
        return Class::CapabilityCredential;
    }
    let ui_shell = matches!(method, "GET" | "HEAD") && (path == "/ui" || path == "/ui/");
    if EXEMPT.contains(&path)
        || path == "/api/v1/auth/token"
        || path == "/ui/setup/"
        || ui_shell
        || path.starts_with("/static")
        || path == "/"
        || EXEMPT_PREFIXES.iter().any(|p| path.starts_with(&format!("{p}/")))
    {
        return Class::Public;
    }
    if NODE_TOKEN_PATHS.contains(&path) {
        return Class::NodeCredential(required_scope(method, path));
    }
    Class::User(required_scope(method, path))
}

/// The tunnel path for a request of `class`.
pub fn tunnel_for(class: Class, websocket: bool) -> &'static str {
    match (websocket, class) {
        (true, Class::User(Scope::Write | Scope::Admin) | Class::NodeCredential(Scope::Write | Scope::Admin)) => TUNNEL_WS_WRITE,
        (true, _) => TUNNEL_WS_READ,
        (false, Class::Public) => TUNNEL_HTTP_PUBLIC,
        (false, Class::CapabilityCredential) => TUNNEL_HTTP_CREDENTIAL,
        (false, Class::User(Scope::Read) | Class::NodeCredential(Scope::Read)) => TUNNEL_HTTP_READ,
        (false, Class::User(Scope::Write) | Class::NodeCredential(Scope::Write)) => TUNNEL_HTTP_WRITE,
        (false, Class::User(Scope::Admin) | Class::NodeCredential(Scope::Admin)) => TUNNEL_HTTP_ADMIN,
    }
}

struct Builder {
    routes: Vec<Value>,
    timeout_ms: u64,
    node: Vec<String>,
    credential: Vec<String>,
}

impl Builder {
    fn add(&mut self, id: String, path: &str, methods: &[&str], class: Class, kind: &str) {
        let mut r = json!({"id": id, "path": path, "methods": methods, "kind": kind, "timeout_ms": self.timeout_ms});
        match class {
            Class::Public => r["auth"] = json!("none"),
            Class::CapabilityCredential => {
                r["auth"] = json!("none");
                self.credential.push(id.clone());
            }
            Class::NodeCredential(s) => {
                r["scope"] = json!(s.as_str());
                // ABI 1.1: node principals reach these routes (users too,
                // with the scope), never on any other route.
                r["principals"] = json!(["user", "node"]);
                self.node.push(id.clone());
            }
            Class::User(s) => r["scope"] = json!(s.as_str()),
        }
        self.routes.push(r);
    }

    /// One route per scope class for `path`, splitting `methods` by
    /// [`required_scope`]; `node` makes them node-credential routes.
    fn scoped(&mut self, base: &str, path: &str, methods: &[&str], node: bool) {
        for (suffix, scope) in [("read", Scope::Read), ("write", Scope::Write), ("admin", Scope::Admin)] {
            let ms: Vec<&str> = methods.iter().copied().filter(|m| required_scope(m, &concrete(path)) == scope).collect();
            if !ms.is_empty() {
                let class = if node { Class::NodeCredential(scope) } else { Class::User(scope) };
                self.add(format!("{base}.{suffix}"), path, &ms, class, "http");
            }
        }
    }
}

/// A concrete path for a template (parameters filled), to evaluate rules.
fn concrete(template: &str) -> String {
    template
        .split('/')
        .map(|s| if s.starts_with('{') { "x" } else { s })
        .collect::<Vec<_>>()
        .join("/")
}

/// The legacy manifest's routes with core authentication, and the IDs of
/// its node-credential and capability-credential routes.
pub struct LegacyRoutes {
    pub routes: Vec<Value>,
    pub node_credential_routes: Vec<String>,
    pub capability_credential_routes: Vec<String>,
}

/// Generate the route table (see module docs). `core_methods` lists the
/// methods the core serves itself on `/api/v1/users` (left out here).
pub fn routes(timeout_ms: u64) -> LegacyRoutes {
    let mut b = Builder {
        routes: Vec::new(),
        timeout_ms,
        node: Vec::new(),
        credential: Vec::new(),
    };
    for (i, p) in EXEMPT.iter().enumerate() {
        b.add(format!("legacy.public.{i}"), p, &ALL_METHODS, Class::Public, "http");
    }
    for (i, p) in EXEMPT_PREFIXES.iter().enumerate() {
        b.add(format!("legacy.public-tree.{i}"), &format!("{p}/{{rest:path}}"), &ALL_METHODS, Class::Public, "http");
    }
    b.add("legacy.public.static".into(), "/static", &ALL_METHODS, Class::Public, "http");
    b.add("legacy.public.static-tree".into(), "/static/{rest:path}", &ALL_METHODS, Class::Public, "http");
    b.add("legacy.public.ui".into(), "/ui", &["GET", "HEAD"], Class::Public, "http");
    b.add(
        "legacy.public.software-inventory".into(),
        "/api/v1/software/hosts/{host}/inventory",
        &["POST"],
        Class::Public,
        "http",
    );
    for (i, p) in EXEMPT_WITH_CREDENTIAL.iter().enumerate() {
        b.add(format!("legacy.credential.{i}"), p, &ALL_METHODS, Class::CapabilityCredential, "http");
    }
    b.add("legacy.credential.app-host".into(), APP_HOST_PATH, &["POST"], Class::CapabilityCredential, "http");
    b.add(
        "legacy.credential.app-host-instance".into(),
        &format!("{APP_HOST_PATH}/{{instance}}"),
        &["PUT", "DELETE"],
        Class::CapabilityCredential,
        "http",
    );
    b.add(
        "legacy.credential.component-pull".into(),
        "/api/v1/node-components/nodes/{rest:path}",
        &["GET"],
        Class::CapabilityCredential,
        "http",
    );
    b.add(
        "legacy.credential.component-status".into(),
        "/api/v1/node-components/nodes/{node}/status",
        &["POST"],
        Class::CapabilityCredential,
        "http",
    );
    for (i, p) in NODE_TOKEN_PATHS.iter().enumerate() {
        b.scoped(&format!("legacy.node.{i}"), p, &ALL_METHODS, true);
    }
    b.scoped("legacy.node.clipboard", &format!("{CLIPBOARD_SYNC_PREFIX}/{{rest:path}}"), &ALL_METHODS, true);
    for (i, p) in ADMIN_PREFIXES.iter().enumerate() {
        // GET and POST /api/v1/users are core routes.
        let exact: &[&str] = if *p == "/api/v1/users" { &["HEAD", "OPTIONS", "PUT", "PATCH", "DELETE"] } else { &ALL_METHODS };
        b.add(format!("legacy.admin.{i}"), p, exact, Class::User(Scope::Admin), "http");
        b.add(format!("legacy.admin-tree.{i}"), &format!("{p}/{{rest:path}}"), &ALL_METHODS, Class::User(Scope::Admin), "http");
    }
    for (i, p) in ["/api/v1/wg/peer", "/api/v1/peers"].iter().enumerate() {
        b.add(format!("legacy.peer-admin.{i}"), p, &WRITE_METHODS, Class::User(Scope::Admin), "http");
        b.add(format!("legacy.peer-admin-tree.{i}"), &format!("{p}/{{rest:path}}"), &WRITE_METHODS, Class::User(Scope::Admin), "http");
    }
    for (i, p) in READ_POST_EXACT.iter().enumerate() {
        b.add(format!("legacy.read-post.{i}"), p, &["POST"], Class::User(Scope::Read), "http");
    }
    for (i, p) in [
        "/api/v1/cameras/{camera}/advise",
        "/api/v1/captures/{capture}/ocr",
        "/api/v1/nodes/{node}/rpa/screenshot",
        "/api/v1/nodes/{node}/rpa/ocr",
    ]
    .iter()
    .enumerate()
    {
        b.add(format!("legacy.read-post-param.{i}"), p, &["POST"], Class::User(Scope::Read), "http");
    }
    b.add(
        "legacy.esphome-action".into(),
        "/api/v1/esphome/devices/{device}/entities/{rest:path}",
        &["POST"],
        Class::User(Scope::Admin),
        "http",
    );
    b.add("legacy.read".into(), "/{rest:path}", &SAFE, Class::User(Scope::Read), "http");
    b.add("legacy.write".into(), "/{rest:path}", &WRITE_METHODS, Class::User(Scope::Write), "http");
    // Tunnels.
    b.add("legacy.tunnel.public".into(), TUNNEL_HTTP_PUBLIC, &ALL_METHODS, Class::Public, "http");
    b.add("legacy.tunnel.credential".into(), TUNNEL_HTTP_CREDENTIAL, &ALL_METHODS, Class::CapabilityCredential, "http");
    b.add("legacy.tunnel.read".into(), TUNNEL_HTTP_READ, &ALL_METHODS, Class::User(Scope::Read), "http");
    b.add("legacy.tunnel.write".into(), TUNNEL_HTTP_WRITE, &ALL_METHODS, Class::User(Scope::Write), "http");
    b.add("legacy.tunnel.admin".into(), TUNNEL_HTTP_ADMIN, &ALL_METHODS, Class::User(Scope::Admin), "http");
    b.add("legacy.tunnel.grant".into(), TUNNEL_GRANT, &ALL_METHODS, Class::Public, "http");
    b.add("legacy.ws".into(), TUNNEL_WS_READ, &["GET"], Class::User(Scope::Read), "websocket");
    b.add("legacy.ws.write".into(), TUNNEL_WS_WRITE, &["GET"], Class::User(Scope::Write), "websocket");
    LegacyRoutes {
        routes: b.routes,
        node_credential_routes: b.node,
        capability_credential_routes: b.credential,
    }
}

/// IDs of `auth: none` write routes (for the unauthenticated-route policy).
pub fn unauthenticated_write_routes(routes: &[Value]) -> Vec<String> {
    routes
        .iter()
        .filter(|r| r.get("auth").and_then(Value::as_str) == Some("none"))
        .filter(|r| {
            r["kind"] == "websocket"
                || r["methods"].as_array().is_some_and(|ms| ms.iter().any(|m| !SAFE.contains(&m.as_str().unwrap_or(""))))
        })
        .filter_map(|r| r["id"].as_str().map(str::to_string))
        .collect()
}

/// The class a manifest route gives, from its auth, scope and the policies.
pub fn class_of_route(route_id: &str, auth_none: bool, scope: Option<Scope>, lists: &LegacyRoutes) -> Class {
    if auth_none {
        if lists.capability_credential_routes.iter().any(|r| r == route_id) {
            return Class::CapabilityCredential;
        }
        return Class::Public;
    }
    let s = scope.unwrap_or(Scope::Admin);
    if lists.node_credential_routes.iter().any(|r| r == route_id) {
        Class::NodeCredential(s)
    } else {
        Class::User(s)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn required_scope_matches_python_table() {
        let cases = [
            ("GET", "/api/v1/nodes", Scope::Read),
            ("POST", "/api/v1/nodes/x/activate", Scope::Write),
            ("PUT", "/api/v1/nodes/x/token", Scope::Write),
            ("GET", "/api/v1/users", Scope::Admin),
            ("PUT", "/api/v1/users/abc", Scope::Admin),
            ("GET", "/api/v1/users/me", Scope::Read),
            ("PUT", "/api/v1/users/me", Scope::Write),
            ("GET", "/api/v1/security/events", Scope::Read),
            ("POST", "/api/v1/security/events", Scope::Write),
            ("GET", "/api/v1/pairing", Scope::Admin),
            ("GET", "/api/v1/mesh/pair/x", Scope::Admin),
            ("GET", "/api/v1/mesh/pairing", Scope::Read),
            ("GET", "/api/v1/wg/peer", Scope::Read),
            ("POST", "/api/v1/wg/peer", Scope::Admin),
            ("DELETE", "/api/v1/peers/x", Scope::Admin),
            ("POST", "/api/v1/screen/read", Scope::Read),
            ("POST", "/api/v1/cameras/c1/advise", Scope::Read),
            ("POST", "/api/v1/nodes/n/rpa/ocr", Scope::Read),
            ("POST", "/api/v1/esphome/devices/d/entities/light/1/action", Scope::Admin),
            ("POST", "/api/v1/esphome/devices/d/connect", Scope::Write),
        ];
        for (m, p, want) in cases {
            assert_eq!(required_scope(m, p), want, "{m} {p}");
        }
    }

    #[test]
    fn classes() {
        assert_eq!(classify("POST", "/api/v1/nodes/register", false), Class::Public);
        assert_eq!(classify("GET", "/ui/", false), Class::Public);
        assert_eq!(classify("POST", "/ui", false), Class::User(Scope::Write));
        assert_eq!(classify("GET", "/static/x.js", false), Class::Public);
        assert_eq!(classify("GET", "/auth/callback/google", false), Class::Public);
        assert_eq!(classify("POST", "/api/v1/mesh/ca/enroll", false), Class::CapabilityCredential);
        assert_eq!(classify("PUT", "/api/v1/app-host/instances/a", false), Class::CapabilityCredential);
        assert_eq!(classify("POST", "/api/v1/node-components/nodes/n/status", false), Class::CapabilityCredential);
        assert_eq!(classify("GET", "/api/v1/turn/credentials", false), Class::NodeCredential(Scope::Read));
        assert_eq!(classify("POST", "/api/v1/clipboard/sync/nodes/n", false), Class::NodeCredential(Scope::Write));
        assert_eq!(classify("GET", "/api/v1/events", true), Class::User(Scope::Read));
        assert_eq!(classify("GET", "/api/v1/input/n/ws", true), Class::User(Scope::Write));
        assert_eq!(classify("GET", "/api/v1/users/", false), Class::User(Scope::Admin));
    }

    /// The generated manifest resolves every sample path to a route of the
    /// class `classify` gives, so manifest data and the edge agree.
    #[test]
    fn manifest_routes_agree_with_classify() {
        use ozma_capability::manifest::{validate_rules, ManifestDocument, Method};
        use ozma_capability::routes::{resolve, Resolution, TemplateMatcher};
        let lr = routes(300_000);
        let doc = ManifestDocument::from_value(json!({"schema": "org.ozma.controller-capability/1", "manifest": {
            "id": "legacy", "version": "0.1.0", "contract": {"major": 1, "minor": 1},
            "implementation": "python-process", "origin": {"kind": "in-tree"},
            "entrypoint": "x.py", "artifact_sha256": "0".repeat(64), "worker_group": "legacy",
            "provides": [], "requires": [], "routes": lr.routes,
            "events": {"publish": [], "subscribe": []}, "resources": [],
            "dispatch": {"template": {"id": "controller.legacy", "revision": "1"}, "instance_key": "singleton"},
            "lifecycle": {"health_timeout_ms": 60000, "drain_timeout_ms": 30000}
        }, "signatures": [{"algorithm": "ml-dsa-65", "key_id": "unsigned", "signature": "00"}]}))
        .expect("manifest parses");
        let m = doc.manifest;
        validate_rules(&m, &TemplateMatcher).expect("route rules hold");
        let samples = [
            ("GET", "/health"),
            ("DELETE", "/health"),
            ("POST", "/api/v1/nodes/register"),
            ("POST", "/api/v1/nodes/heartbeat"),
            ("GET", "/api/v1/nodes"),
            ("POST", "/api/v1/nodes/hw-1._ozma._udp.local./activate"),
            ("PUT", "/api/v1/nodes/hw-1._ozma._udp.local./token"),
            ("GET", "/api/v1/status"),
            ("GET", "/ui"),
            ("POST", "/ui"),
            ("GET", "/ui/assets/app.js"),
            ("GET", "/static"),
            ("GET", "/static/a/b.css"),
            ("GET", "/.well-known/openid-configuration"),
            ("GET", "/auth/login/google"),
            ("POST", "/api/v1/software/hosts/h1/inventory"),
            ("POST", "/api/v1/mesh/ca/enroll"),
            ("POST", "/api/v1/shares/verify"),
            ("POST", "/api/v1/app-host/instances"),
            ("DELETE", "/api/v1/app-host/instances/a1"),
            ("GET", "/api/v1/node-components/nodes/n1/releases/x"),
            ("POST", "/api/v1/node-components/nodes/n1/status"),
            ("GET", "/api/v1/turn/credentials"),
            ("POST", "/api/v1/turn/credentials"),
            ("GET", "/api/v1/mesh/ca/revocations"),
            ("POST", "/api/v1/clipboard/sync/nodes/n1"),
            ("GET", "/api/v1/clipboard/sync/nodes/n1"),
            ("DELETE", "/api/v1/users"),
            ("GET", "/api/v1/users/a/b"),
            ("GET", "/api/v1/pairing"),
            ("POST", "/api/v1/pairing/start"),
            ("GET", "/api/v1/mesh/pair/status"),
            ("POST", "/api/v1/wg/peer"),
            ("GET", "/api/v1/wg/peer"),
            ("DELETE", "/api/v1/peers/p1"),
            ("POST", "/api/v1/screen/read"),
            ("POST", "/api/v1/captures/c1/ocr"),
            ("POST", "/api/v1/nodes/n1/rpa/screenshot"),
            ("POST", "/api/v1/esphome/devices/d1/entities/light/1/action"),
            ("GET", "/api/v1/security/events"),
            ("PATCH", "/api/v1/anything/else"),
            ("OPTIONS", "/api/v1/anything"),
        ];
        for (method, path) in samples {
            let mm = Method::parse(method).unwrap();
            let route = match resolve(&TemplateMatcher, m.routes.iter().map(|r| (r.id.clone(), r.shape())), mm, path) {
                Resolution::Route(id, _) => m.routes.iter().find(|r| r.id == id).unwrap(),
                other => panic!("{method} {path}: {other:?}"),
            };
            let got = class_of_route(&route.id, route.is_unauthenticated(), route.scope, &lr);
            assert_eq!(got, classify(method, path, false), "{method} {path} -> {}", route.id);
        }
    }
}
