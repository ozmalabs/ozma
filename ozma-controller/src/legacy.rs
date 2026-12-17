// SPDX-License-Identifier: AGPL-3.0-only
//! The `legacy` capability: the whole Python controller behind one manifest.
//!
//! Routes ([`routes`]): C1's [`ozma_controller_auth::legacy_policy::routes`]
//! (`auth: none` for the routes the Python middleware exempted, `scope` for
//! the rest, node-credential routes with `principals: [user, node]`, one
//! tunnel path per class) without the paths the core serves itself
//! ([`reserved_routes`]: auth, users, nodes, tokens, focus), plus the
//! launcher's two core-only control paths. ABI 1.2: C1's
//! capability-credential routes declare route `credential`. It subscribes to the
//! core's user, node, seat and focus topics and requires the core methods
//! its launcher's registry shim calls ([`LEGACY_CORE_METHODS`]).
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

/// The legacy capability's ID.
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

/// Core topics the legacy capability subscribes to: the core owns users
/// (C1), nodes, seats and focus (C2, C3), and the launcher keeps main.py's
/// `AppState` in step and replays them onto its event queue.
pub fn core_subscriptions() -> Vec<&'static str> {
    let mut t: Vec<&'static str> = CORE_USER_TOPICS.to_vec();
    t.extend(
        crate::core_nodes::published_topics()
            .iter()
            .filter(|t| t.contains(".node.") || t.contains(".seat.") || t.ends_with(".focus.changed")),
    );
    // C8: main.py's peer browser follows the core's `_ozma-ctrl._tcp`
    // browse when the core runs mDNS (`--core-mdns`).
    t.push(crate::core_mdns::TOPIC_MDNS_SERVICE_CHANGED);
    t
}

/// The core contract methods the legacy launcher calls (the registry
/// client of main.py's `AppState` and `ScenarioManager`, C6's shim).
pub const LEGACY_CORE_METHODS: [&str; 12] = [
    "focus.activate",
    "focus.active",
    "focus.set_scenario",
    "legacy.audit.append",
    "mdns.browse",
    "nodes.credential.open",
    "nodes.credential.revoke",
    "nodes.get",
    "nodes.http",
    "nodes.list",
    "nodes.remove",
    "nodes.upsert",
];

/// The legacy manifest object (unsigned). ABI 1.2 (A4.5): route
/// `principals` (1.1), so node credentials reach the node-credential
/// routes, `auth_method` in every context, and route `credential` on C1's
/// capability-credential routes ([`credential_kind`]), so the
/// `authorization` their handlers verify arrives as `context.credential`
/// (INT-1's carrier header is retired).
pub fn manifest(artifact_sha256: &str) -> Value {
    json!({
        "id": LEGACY_ID,
        "version": env!("CARGO_PKG_VERSION"),
        // ABI 1.2 adds request-bound node edge forwarding for the controller's
        // long-lived serial/video/display streams.
        "contract": {"major": 1, "minor": 2},
        "implementation": "python-process",
        "origin": {"kind": "in-tree"},
        "entrypoint": format!("ozma-controller/legacy/{LAUNCHER_FILE}"),
        "artifact_sha256": artifact_sha256,
        "worker_group": LEGACY_ID,
        "provides": [],
        "requires": [{
            "contract": crate::core_service::CORE_CONTRACT, "major": 1, "min_minor": 6,
            "methods": LEGACY_CORE_METHODS
        }],
        "routes": routes(),
        "events": {
            "publish": [],
            "subscribe": core_subscriptions().iter().map(|t| json!({"topic": t, "major": 1})).collect::<Vec<_>>()
        },
        "resources": [],
        "dispatch": {"template": {"id": "controller.legacy", "revision": "1"}, "instance_key": "singleton"},
        "lifecycle": {"health_timeout_ms": HEALTH_TIMEOUT_MS, "drain_timeout_ms": DRAIN_TIMEOUT_MS}
    })
}

/// The route table: C1's legacy policy without the paths the core serves
/// (they are reserved core routes and win anyway; leaving them out keeps
/// the set unambiguous), plus the launcher's two core-only control paths
/// (B6 stand-in grants, the event bridge). Those are `auth: none` because
/// only the core calls them, on
/// [`Host::http`](ozma_capability::host::Host::http) with the control
/// header; the edge answers 404 for every client request under
/// [`TUNNEL_PREFIX`], and the launcher also requires the control header
/// and no raw-path carrier.
pub fn routes() -> Vec<Value> {
    let reserved: Vec<String> = reserved_routes().iter().filter_map(|r| r["path"].as_str().map(str::to_string)).collect();
    let mut routes: Vec<Value> = ozma_controller_auth::legacy_policy::routes(ROUTE_TIMEOUT_MS)
        .routes
        .into_iter()
        .filter(|r| !r["path"].as_str().is_some_and(|p| reserved.iter().any(|c| c == p)))
        .map(|mut r| {
            if let Some(kind) = r["id"].as_str().and_then(credential_kind) {
                // The whole header value: the Python handlers parse the
                // scheme themselves, as they did behind the carrier.
                r["credential"] = json!({"kind": kind, "sources": [{"in": "header", "name": "authorization"}]});
            }
            r
        })
        .collect();
    for (id, path, keep) in [
        (
            "legacy.node-stream.serial",
            "/api/v1/nodes/{node_id}/serial/stream",
            vec!["content-type", "cache-control"],
        ),
        (
            "legacy.node-stream.video",
            "/api/v1/nodes/{node_id}/video",
            vec![
                "content-type",
                "cache-control",
                "x-ozma-codec",
                "x-ozma-fps",
                "x-ozma-quality",
            ],
        ),
        (
            "legacy.node-stream.display-mjpeg",
            "/api/v1/nodes/{node_id}/display/mjpeg",
            vec!["content-type"],
        ),
    ] {
        // The catch-all legacy routes still serve Python's rollback mode. These
        // more specific capability routes attach the edge-forward policy while
        // preserving the same authenticated read scope.
        routes.push(json!({
            "id": id,
            "path": path,
            "methods": ["GET"],
            "scope": "read",
            "kind": "http",
            "timeout_ms": ROUTE_TIMEOUT_MS,
            "forward": {"errors": "relay", "headers": {"keep": keep}}
        }));
    }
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

/// The credential kind of C1's capability-credential routes (the four
/// token classes and the tunnel for their raw paths), or `None`.
pub fn credential_kind(route_id: &str) -> Option<&'static str> {
    Some(match route_id {
        "legacy.credential.0" => "mesh_enrollment",
        "legacy.credential.1" => "share_grant",
        "legacy.credential.app-host" | "legacy.credential.app-host-instance" => "app_publisher",
        "legacy.credential.component-pull" | "legacy.credential.component-status" => "component_update",
        "legacy.tunnel.credential" => "legacy_credential",
        _ => return None,
    })
}

/// An unsigned document for [`manifest`]; sign it before admission.
pub fn document(artifact_sha256: &str) -> anyhow::Result<ManifestDocument> {
    // The strict parser wants a signature entry; the caller replaces it.
    ManifestDocument::from_value(json!({
        "schema": "org.ozma.controller-capability/1",
        "manifest": manifest(artifact_sha256),
        "signatures": [{"algorithm": "ml-dsa-65", "key_id": "unsigned", "signature": "00"}]
    }))
    .map_err(|e| anyhow::anyhow!("legacy manifest: {e}"))
}

/// Local route policy: the legacy capability may expose its `auth: none`
/// routes, including the write routes. Core-local, never a manifest field.
pub fn route_policy() -> RoutePolicy {
    let routes = routes();
    let writes = ozma_controller_auth::legacy_policy::unauthenticated_write_routes(&routes);
    let credential: Vec<&str> =
        routes.iter().filter(|r| r.get("credential").is_some()).filter_map(|r| r["id"].as_str()).collect();
    let policy: RoutePolicy = serde_json::from_value(json!({
        "unauthenticated": {LEGACY_ID: {"write_routes": writes}},
        "credential_routes": {LEGACY_ID: credential}
    }))
    .expect("static route policy");
    #[cfg(feature = "identity-inproc")]
    let policy = {
        let mut policy = policy;
        let id = ozma_identity_services::CAPABILITY_ID;
        policy.unauthenticated.insert(
            id.into(),
            ozma_capability::set::UnauthenticatedAllowance { write_routes: vec!["auth.token.public".into()] },
        );
        policy.credential_routes.insert(id.into(), vec!["auth.token.public".into(), "auth.userinfo.public".into()]);
        policy.browser_session_optional.insert(id.into(), vec!["auth.authorize.public".into(), "auth.userinfo.public".into()]);
        policy.set_cookie.insert(id.into(), vec!["auth.callback.provider.public".into()]);
        policy
    };
    policy
}

/// The reserved routes the core serves: auth token and users (C1;
/// `users.user_id` includes PUT: D6), and the node, token and focus routes
/// of `capabilities/core/core.json` (C2, C3). Every other reserved route of
/// `core.json` is still forwarded to the legacy capability.
pub fn reserved_routes() -> Vec<Value> {
    let mut r = vec![
        json!({"id": "auth.token", "path": "/api/v1/auth/token", "methods": ["POST"]}),
        json!({"id": "users", "path": "/api/v1/users", "methods": ["GET", "POST"]}),
        json!({"id": "users.me", "path": "/api/v1/users/me", "methods": ["GET"]}),
        json!({"id": "users.user_id", "path": "/api/v1/users/{user_id}", "methods": ["GET", "PUT", "DELETE"]}),
    ];
    r.extend(crate::core_nodes::served_reserved_routes());
    r
}

/// The core's side: contract ABI 1.5 (revision 8; a worker that offers an
/// older minor negotiates it per connection), the core contract name, the topics the
/// core publishes (users, nodes, focus, seats) and [`reserved_routes`].
pub fn core_descriptor() -> CoreDescriptor {
    let mut topics: Vec<&str> = CORE_USER_TOPICS.to_vec();
    topics.extend(crate::core_nodes::published_topics());
    topics.extend([
        crate::core_settings::TOPIC_SETTINGS_CHANGED,
        crate::core_ext::TOPIC_RESOURCE_OWNER_CHANGED,
        crate::core_service::TOPIC_CAPABILITY_STATE_CHANGED,
        crate::core_mdns::TOPIC_MDNS_SERVICE_CHANGED,
    ]);
    CoreDescriptor::from_value(&json!({
        "contract": {"major": 1, "minor": 5},
        "contracts": [{"contract": "org.ozma.controller.core", "major": 1, "minor": crate::contract::CORE_MINOR}],
        "topics": topics.iter().map(|t| json!({"topic": t, "major": 1})).collect::<Vec<_>>(),
        "reserved_routes": reserved_routes()
    }))
    .expect("static core descriptor")
}

#[cfg(test)]
mod tests {
    use super::*;
    use ozma_capability::manifest::Method;
    use ozma_capability::routes::{resolve, Resolution, TemplateMatcher};

    /// Who serves `method path`: `core:<id>` or `legacy:<route id>`, with
    /// the host's precedence (reserved core routes and the legacy manifest).
    fn owner(method: Method, path: &str) -> Option<String> {
        let doc = document(&launcher_digest()).unwrap();
        let core = core_descriptor();
        let mut candidates: Vec<(String, _)> =
            core.reserved_routes.iter().map(|r| (format!("core:{}", r.id.as_deref().unwrap_or("")), r.shape())).collect();
        candidates.extend(doc.manifest.routes.iter().map(|r| (format!("legacy:{}", r.id), r.shape())));
        match resolve(&TemplateMatcher, candidates, method, path) {
            Resolution::Route(id, _) => Some(id),
            _ => None,
        }
    }

    #[test]
    fn core_routes_win_and_legacy_keeps_the_rest() {
        assert_eq!(owner(Method::Get, "/api/v1/nodes").as_deref(), Some("core:nodes"));
        assert_eq!(owner(Method::Post, "/api/v1/nodes/register").as_deref(), Some("core:nodes.register"));
        assert_eq!(owner(Method::Post, "/api/v1/nodes/heartbeat").as_deref(), Some("core:nodes.heartbeat"));
        assert_eq!(owner(Method::Put, "/api/v1/nodes/n1/token").as_deref(), Some("core:nodes.node_id.token"));
        assert_eq!(owner(Method::Post, "/api/v1/nodes/n1/activate").as_deref(), Some("core:nodes.node_id.activate"));
        assert_eq!(owner(Method::Post, "/api/v1/auth/token").as_deref(), Some("core:auth.token"));
        assert_eq!(owner(Method::Get, "/api/v1/status").as_deref(), Some("legacy:legacy.read"));
        assert_eq!(owner(Method::Get, "/api/v1/events").as_deref(), Some("legacy:legacy.read"));
        assert_eq!(owner(Method::Post, "/api/v1/scenarios/s/activate").as_deref(), Some("legacy:legacy.write"));
        assert_eq!(owner(Method::Get, "/api/v1/nodes/n1/serial/stream").as_deref(), Some("legacy:legacy.node-stream.serial"));
        // A method the core route does not list stays legacy's.
        assert_eq!(owner(Method::Delete, "/api/v1/nodes/n1").as_deref(), Some("legacy:legacy.write"));
        assert_eq!(owner(Method::Get, WS_TUNNEL_PATH).as_deref(), Some("legacy:legacy.ws"));
        // What the tunnels exist for.
        assert_eq!(owner(Method::Get, "/"), None);
        assert_eq!(owner(Method::Get, "/ui/"), None);
    }

    #[test]
    fn credential_routes_declare_the_authorization_source() {
        let doc = document(&launcher_digest()).unwrap();
        let declared: Vec<&str> =
            doc.manifest.routes.iter().filter(|r| r.credential.is_some()).map(|r| r.id.as_str()).collect();
        assert_eq!(declared.len(), 7, "{declared:?}");
        for r in doc.manifest.routes.iter().filter(|r| r.credential.is_some()) {
            assert!(r.is_unauthenticated(), "{}", r.id);
            let c = r.credential.as_ref().unwrap();
            assert_eq!(c.sources.len(), 1);
            assert_eq!(c.sources[0].name, "authorization");
        }
        assert_eq!(route_policy().credential_routes[LEGACY_ID].len(), 7);
    }

    #[test]
    fn policy_admits_the_manifest() {
        let doc = document(&launcher_digest()).unwrap();
        ozma_capability::set::check_route_policy(&doc.manifest, &route_policy()).unwrap();
        assert!(ozma_capability::set::check_route_policy(&doc.manifest, &RoutePolicy::default()).is_err());
        assert_eq!(doc.manifest.contract.minor, 2);
        let requirement = &doc.manifest.requires[0];
        assert_eq!(requirement.min_minor, 6);
        assert!(requirement
            .methods
            .as_ref()
            .is_some_and(|methods| methods.iter().any(|m| m == "nodes.http")));
        let raw = manifest(&launcher_digest());
        for path in [
            "/api/v1/nodes/{node_id}/serial/stream",
            "/api/v1/nodes/{node_id}/video",
            "/api/v1/nodes/{node_id}/display/mjpeg",
        ] {
            assert!(raw["routes"].as_array().unwrap().iter().any(|route| {
                route["path"] == path && route["forward"]["errors"] == "relay"
            }), "edge-forward relay policy missing for {path}");
        }
    }

    #[test]
    fn set_verifies_against_the_core_descriptor() {
        use ozma_capability::set::{verify_set, SetRules};
        use ozma_capability::topics::WildcardTopics;
        let doc = document(&launcher_digest()).unwrap();
        let policy = route_policy();
        let rules = SetRules { routes: &TemplateMatcher, topics: &WildcardTopics, policy: &policy };
        verify_set(&[&doc.manifest], &core_descriptor(), &rules).expect("legacy set with core routes");
        let subs: Vec<&str> = doc.manifest.events.subscribe.iter().map(|t| t.topic.as_str()).collect();
        for t in ["org.ozma.controller.core.node.registered", "org.ozma.controller.core.focus.changed", "org.ozma.controller.core.user.created"] {
            assert!(subs.contains(&t), "{t}");
        }
    }
}
