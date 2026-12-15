// SPDX-License-Identifier: AGPL-3.0-only
//! The `legacy` capability: the whole Python controller behind one manifest.
//!
//! Routes without `--core-auth` (all `auth: none`, see [`crate::edge`] for
//! the transitional credential pass-through):
//!
//! * `legacy.read`: `/{rest:path}` for GET, HEAD, OPTIONS;
//! * `legacy.write`: `/{rest:path}` for POST, PUT, PATCH, DELETE;
//! * `legacy.ws`: the WebSocket tunnel [`WS_TUNNEL_PATH`].
//!
//! With `--core-auth` the route table comes from
//! [`ozma_controller_auth::legacy_policy::routes`]: `auth: none` for the
//! routes the Python middleware exempted, `scope` for the rest, one tunnel
//! path per class, and subscriptions to the core's user topics.
//!
//! The A4 route grammar has no template for `/`, a trailing slash or an
//! empty segment, and one route per method decides between HTTP and
//! WebSocket. So the edge forwards such paths, and every WebSocket upgrade,
//! on a fixed tunnel path with the original raw path in a carrier header,
//! and the launcher restores it before the app sees the request. Both
//! tunnel paths are static, so they outrank the tails.

use ozma_capability::manifest::ManifestDocument;
use ozma_capability::set::{CoreDescriptor, RoutePolicy};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

/// The only capability the transitional pass-through applies to.
pub const LEGACY_ID: &str = "legacy";
/// Static path every WebSocket upgrade is forwarded on.
pub const WS_TUNNEL_PATH: &str = "/_ozma/legacy/ws";
/// Static path for HTTP requests whose raw path no template can match.
pub const RAW_TUNNEL_PATH: &str = "/_ozma/legacy/http";
/// Prefix of both tunnel paths; clients cannot request it directly.
pub const TUNNEL_PREFIX: &str = "/_ozma/legacy/";

/// Longest deadline the contract allows; the legacy app has slow routes
/// (node proxies, scans) and its own timeouts.
pub const ROUTE_TIMEOUT_MS: u64 = 300_000;
/// Register runs the app's startup handlers (lifespan); the contract's maximum.
pub const HEALTH_TIMEOUT_MS: u64 = 60_000;
pub const DRAIN_TIMEOUT_MS: u64 = 30_000;

/// The launcher served as the legacy worker, embedded so the artifact the
/// core starts is the one it hashed into the manifest.
pub const LAUNCHER_SOURCE: &str = include_str!("../legacy/ozma_legacy_capability.py");
pub const LAUNCHER_FILE: &str = "ozma_legacy_capability.py";

/// SHA-256 of the launcher source (manifest `artifact_sha256` and the
/// workload backend's artifact key).
pub fn launcher_digest() -> String {
    crate::devkey::hex(&Sha256::digest(LAUNCHER_SOURCE.as_bytes()))
}

/// Core topics the legacy capability subscribes to with `--core-auth`: the
/// core now owns user management and the launcher replays these onto the
/// Python controller's event queue.
pub const CORE_USER_TOPICS: [&str; 2] = [
    ozma_controller_auth::api::TOPIC_USER_CREATED,
    ozma_controller_auth::api::TOPIC_USER_DELETED,
];

/// The legacy manifest object (unsigned).
pub fn manifest(artifact_sha256: &str, core_auth: bool) -> Value {
    let mut m = manifest_passthrough(artifact_sha256);
    if core_auth {
        // ABI 1.1 (A4.4): route `principals`, so node credentials reach the
        // node-credential routes, and `auth_method` in every context.
        m["contract"]["minor"] = json!(1);
        m["routes"] = Value::Array(core_auth_routes());
        m["events"]["subscribe"] = Value::Array(CORE_USER_TOPICS.iter().map(|t| json!({"topic": t, "major": 1})).collect());
    }
    m
}

/// The route table with `--core-auth`: C1's legacy policy, plus the
/// launcher's two core-only control paths (B6 stand-in grants, the
/// registry bridge). They are `auth: none` because only the core calls
/// them, on [`Host::http`](ozma_capability::host::Host::http) with the
/// control header; the edge answers 404 for every client request under
/// [`TUNNEL_PREFIX`], and the launcher also requires the control header and
/// no raw-path carrier.
pub fn core_auth_routes() -> Vec<Value> {
    let mut routes = ozma_controller_auth::legacy_policy::routes(ROUTE_TIMEOUT_MS).routes;
    for (id, path) in [
        ("legacy.control.capability", crate::selection::CONTROL_PATH),
        ("legacy.control.core", crate::core_service::BRIDGE_PATH),
    ] {
        routes.push(json!({
            "id": id, "path": path, "methods": ["POST"], "auth": "none",
            "kind": "http", "timeout_ms": ROUTE_TIMEOUT_MS
        }));
    }
    routes
}

fn manifest_passthrough(artifact_sha256: &str) -> Value {
    let http = |id: &str, methods: &[&str]| {
        json!({
            "id": id, "path": "/{rest:path}", "methods": methods, "auth": "none",
            "kind": "http", "timeout_ms": ROUTE_TIMEOUT_MS
        })
    };
    json!({
        "id": LEGACY_ID,
        "version": env!("CARGO_PKG_VERSION"),
        "contract": {"major": 1, "minor": 0},
        "implementation": "python-process",
        "origin": {"kind": "in-tree"},
        "entrypoint": format!("ozma-controller/legacy/{LAUNCHER_FILE}"),
        "artifact_sha256": artifact_sha256,
        "worker_group": LEGACY_ID,
        "provides": [],
        "requires": [],
        "routes": [
            http("legacy.read", &["GET", "HEAD", "OPTIONS"]),
            http("legacy.write", &["POST", "PUT", "PATCH", "DELETE"]),
            {
                "id": "legacy.ws", "path": WS_TUNNEL_PATH, "methods": ["GET"], "auth": "none",
                "kind": "websocket", "timeout_ms": ROUTE_TIMEOUT_MS
            }
        ],
        "events": {"publish": [], "subscribe": []},
        "resources": [],
        "dispatch": {"template": {"id": "controller.legacy", "revision": "1"}, "instance_key": "singleton"},
        "lifecycle": {"health_timeout_ms": HEALTH_TIMEOUT_MS, "drain_timeout_ms": DRAIN_TIMEOUT_MS}
    })
}

/// An unsigned document for [`manifest`]; sign it before admission.
pub fn document(artifact_sha256: &str, core_auth: bool) -> anyhow::Result<ManifestDocument> {
    // The strict parser wants a signature entry; the caller replaces it.
    ManifestDocument::from_value(json!({
        "schema": "org.ozma.controller-capability/1",
        "manifest": manifest(artifact_sha256, core_auth),
        "signatures": [{"algorithm": "ml-dsa-65", "key_id": "unsigned", "signature": "00"}]
    }))
    .map_err(|e| anyhow::anyhow!("legacy manifest: {e}"))
}

/// Local route policy: the legacy capability may expose its `auth: none`
/// routes, including the write routes. Core-local, never a manifest field.
pub fn route_policy(core_auth: bool) -> RoutePolicy {
    let writes: Vec<String> = if core_auth {
        ozma_controller_auth::legacy_policy::unauthenticated_write_routes(&core_auth_routes())
    } else {
        vec!["legacy.write".into(), "legacy.ws".into()]
    };
    serde_json::from_value(json!({
        "unauthenticated": {LEGACY_ID: {"write_routes": writes}}
    }))
    .expect("static route policy")
}

/// The core's side: contract ABI 1.1 (revision 4; workers that offer 1.0
/// negotiate 1.0 per connection) and the core contract name, no topics and
/// no reserved routes. The generated `capabilities/core/core.json` reserves
/// 56 routes the Rust core will serve from C1 on; in B3 the core serves
/// none of them, so every one is forwarded to the legacy capability.
///
/// With `--core-auth` (C1) the core serves the auth-token and user routes
/// itself (`users.user_id` includes PUT: D6) and publishes the user topics.
pub fn core_descriptor(core_auth: bool) -> CoreDescriptor {
    let (topics, reserved) = if core_auth {
        (
            CORE_USER_TOPICS.iter().map(|t| json!({"topic": t, "major": 1})).collect::<Vec<_>>(),
            vec![
                json!({"id": "auth.token", "path": "/api/v1/auth/token", "methods": ["POST"]}),
                json!({"id": "users", "path": "/api/v1/users", "methods": ["GET", "POST"]}),
                json!({"id": "users.me", "path": "/api/v1/users/me", "methods": ["GET"]}),
                json!({"id": "users.user_id", "path": "/api/v1/users/{user_id}", "methods": ["GET", "PUT", "DELETE"]}),
            ],
        )
    } else {
        (Vec::new(), Vec::new())
    };
    CoreDescriptor::from_value(&json!({
        "contract": {"major": 1, "minor": 1},
        "contracts": [{"contract": "org.ozma.controller.core", "major": 1, "minor": 0}],
        "topics": topics,
        "reserved_routes": reserved
    }))
    .expect("static core descriptor")
}

#[cfg(test)]
mod tests {
    use super::*;
    use ozma_capability::manifest::Method;
    use ozma_capability::routes::{resolve, Resolution, TemplateMatcher};

    fn resolve_route(method: Method, path: &str) -> Option<String> {
        let doc = document(&launcher_digest(), false).unwrap();
        let routes = doc.manifest.routes.clone();
        match resolve(
            &TemplateMatcher,
            routes.iter().map(|r| (r.id.clone(), r.shape())),
            method,
            path,
        ) {
            Resolution::Route(id, _) => Some(id),
            _ => None,
        }
    }

    #[test]
    fn manifest_parses_and_routes_cover_every_method() {
        assert_eq!(resolve_route(Method::Get, "/api/v1/nodes").as_deref(), Some("legacy.read"));
        assert_eq!(resolve_route(Method::Head, "/x").as_deref(), Some("legacy.read"));
        assert_eq!(resolve_route(Method::Options, "/x").as_deref(), Some("legacy.read"));
        for m in [Method::Post, Method::Put, Method::Patch, Method::Delete] {
            assert_eq!(resolve_route(m, "/api/v1/nodes/register").as_deref(), Some("legacy.write"));
        }
        assert_eq!(resolve_route(Method::Get, WS_TUNNEL_PATH).as_deref(), Some("legacy.ws"));
        assert_eq!(resolve_route(Method::Get, RAW_TUNNEL_PATH).as_deref(), Some("legacy.read"));
        // What the tunnel exists for.
        assert_eq!(resolve_route(Method::Get, "/"), None);
        assert_eq!(resolve_route(Method::Get, "/ui/"), None);
    }

    #[test]
    fn policy_admits_the_manifest() {
        for core_auth in [false, true] {
            let doc = document(&launcher_digest(), core_auth).unwrap();
            ozma_capability::set::check_route_policy(&doc.manifest, &route_policy(core_auth)).unwrap();
            assert!(ozma_capability::set::check_route_policy(&doc.manifest, &RoutePolicy::default()).is_err());
        }
    }

    #[test]
    fn core_auth_set_verifies_against_the_core_descriptor() {
        use ozma_capability::routes::TemplateMatcher;
        use ozma_capability::set::{verify_set, SetRules};
        use ozma_capability::topics::WildcardTopics;
        let doc = document(&launcher_digest(), true).unwrap();
        let policy = route_policy(true);
        let rules = SetRules { routes: &TemplateMatcher, topics: &WildcardTopics, policy: &policy };
        verify_set(&[&doc.manifest], &core_descriptor(true), &rules).expect("legacy set with core routes");
    }
}
