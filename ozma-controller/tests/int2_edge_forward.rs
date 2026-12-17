// SPDX-License-Identifier: AGPL-3.0-only
//! INT-2: an edge-forward route reaches a fake node through the core's
//! node-credential handles (C7) and B1.2's `NodeForwarder`, over HTTP
//! through the edge.
//!
//! An ABI 1.2 capability answers its route with `ozma-node-forward: <handle>`
//! and `ozma-node-path`, for a handle it opened `for_request` with
//! `nodes.credential.open`. The edge fetches the node with the node's token
//! added by the core and streams the answer to the client. A4.5: a node
//! 401 or 403 is always 502 `node_credential_rejected`; under `errors: map`
//! a node error with `detail` keeps its status; a refused handle is 502
//! `Node unreachable` and reaches no node.
//!
//! The same capability has an `auth: none` route with `browser_session:
//! optional` (ABI 1.4, A4.7), read through the controller's session store
//! (C1's `SessionStore` behind `browser_session::CoreSessions`), and it
//! subscribes to `capability.state_changed`, which the core publishes for
//! each lifecycle change of another capability.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, OnceLock};

use async_trait::async_trait;
use bytes::Bytes;
use ozma_capability::capability::{Capability, Cx, HandlerError, HttpRequest, HttpResponse};
use ozma_capability::client::CapabilityRuntime;
use ozma_capability::context::{Principal, PrincipalId, PrincipalKind, SessionId};
use ozma_capability::edge::{Authenticator, Edge};
use ozma_capability::host::{Authenticated, Host, HostConfig};
use ozma_capability::manifest::ManifestDocument;
use ozma_capability::scopes::Scope;
use ozma_capability::signing::{sign_with_seed, ManifestKey, ManifestVerifier};
use ozma_controller::core_service::{ControllerCore, CoreParts};
use serde_json::{json, Value};

const SEED: [u8; 32] = [12; 32];
const KEY_ID: &str = "int2-test";
const CORE: &str = "org.ozma.controller.core";
const NODE_TOKEN: &str = "int2-node-token";

/// Requests the fake node saw: (target, authorization).
type NodeLog = Arc<Mutex<Vec<(String, Option<String>)>>>;

async fn fake_node(log: NodeLog) -> u16 {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let app = axum::Router::new().fallback(move |req: axum::extract::Request| {
        let log = log.clone();
        async move {
            let target = req.uri().path_and_query().map(|p| p.to_string()).unwrap_or_default();
            let auth = req.headers().get("authorization").and_then(|v| v.to_str().ok()).map(str::to_string);
            log.lock().unwrap().push((target.clone(), auth));
            let r = axum::response::Response::builder();
            match target.as_str() {
                "/display/stall" => std::future::pending().await,
                "/display/denied" => r.status(401).header("www-authenticate", "Bearer").body(axum::body::Body::from("who?")),
                "/display/forbidden" => r.status(403).body(axum::body::Body::from("no")),
                "/display/missing" => r
                    .status(404)
                    .header("content-type", "application/json")
                    .body(axum::body::Body::from(json!({"detail": "no such frame"}).to_string())),
                _ => r
                    .status(200)
                    .header("content-type", "application/json")
                    .header("set-cookie", "node=1")
                    .header("x-node-private", "1")
                    .body(axum::body::Body::from(json!({"target": target, "frame": "x".repeat(50_000)}).to_string())),
            }
            .unwrap()
        }
    });
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    port
}

/// Opens a single-use handle for the request and answers with an edge
/// forward of `/display/<name>`; `/int2/stale/<name>` forwards outside the
/// handle's prefix.
#[derive(Default)]
struct Viewer {
    events: Mutex<Vec<Value>>,
}

#[async_trait]
impl Capability for Viewer {
    async fn event(&self, event: ozma_capability::capability::EventDelivery, _cx: Cx) -> Result<(), HandlerError> {
        if event.topic.ends_with(".capability.state_changed") {
            self.events.lock().unwrap().push(Value::Object(event.data));
        }
        Ok(())
    }

    async fn http(&self, request: HttpRequest, cx: Cx) -> Result<HttpResponse, HandlerError> {
        if request.route == "whoami" {
            let c = &request.context;
            return Ok(HttpResponse::json(200, &json!({
                "principal": c.principal.as_ref().map(|p| p.id.as_wire().to_string()),
                "scopes": c.scopes, "session": c.session.as_ref().map(|s| s.as_wire().to_string()),
                "authenticated_at_ms": c.authenticated_at_ms,
                "auth_failed": c.auth_failed,
            })));
        }
        let name = request.path.rsplit('/').next().unwrap_or_default().to_string();
        let ttl_ms = if name == "stall" { 1_000 } else { 10_000 };
        let args = json!({"node_id": "n1", "methods": ["GET"], "path_prefix": "/display", "ttl_ms": ttl_ms,
                          "purpose": "int2-forward", "for_request": cx.request_id, "max_uses": 1});
        let v = cx.core.call(CORE, 1, "nodes.credential.open", args).await.map_err(HandlerError::Fault)?;
        let path = if request.route == "stale" { format!("/other/{name}") } else { format!("/display/{name}") };
        Ok(HttpResponse::new(200, Bytes::new())
            .header("ozma-node-forward", v["handle"].as_str().unwrap_or_default())
            .header("ozma-node-path", &path))
    }
}

fn sign(manifest: Value) -> ManifestDocument {
    let mut doc = ManifestDocument::from_value(json!({
        "schema": "org.ozma.controller-capability/1",
        "manifest": manifest,
        "signatures": [{"algorithm": "ed25519", "key_id": "placeholder", "signature": "00"}]
    }))
    .unwrap();
    doc.signatures.clear();
    sign_with_seed(&mut doc, "ml-dsa-65", KEY_ID, &SEED).unwrap();
    ManifestDocument::from_value(doc.to_value()).unwrap()
}

/// A second capability with no routes, loaded and unloaded to change state.
fn other_manifest() -> Value {
    let mut m = manifest();
    m["id"] = json!("other");
    m["entrypoint"] = json!("other");
    m["provides"] = json!([{"contract": "org.ozma.controller.other", "major": 1, "minor": 0}]);
    m["routes"] = json!([]);
    m["events"] = json!({"publish": [], "subscribe": []});
    m["dispatch"] = json!({"template": {"id": "controller.other", "revision": "1"}, "instance_key": "singleton"});
    m
}

fn manifest() -> Value {
    json!({
        "id": "viewer", "version": "1.0.0", "contract": {"major": 1, "minor": 5},
        "implementation": "rust-inproc", "origin": {"kind": "in-tree"}, "entrypoint": "viewer",
        "provides": [{"contract": "org.ozma.controller.viewer", "major": 1, "minor": 0}],
        "requires": [{"contract": CORE, "major": 1, "min_minor": 0, "methods": ["nodes.credential.open"]}],
        "routes": [
            {"id": "frame", "path": "/api/v1/int2/frame/{name}", "methods": ["GET"], "scope": "read", "kind": "http",
             "forward": {"errors": "map"}},
            {"id": "stale", "path": "/api/v1/int2/stale/{name}", "methods": ["GET"], "scope": "read", "kind": "http"},
            {"id": "whoami", "path": "/api/v1/int2/whoami", "methods": ["GET"], "auth": "none", "kind": "http",
             "browser_session": "optional"}
        ],
        "events": {"publish": [], "subscribe": [{"topic": "org.ozma.controller.core.capability.state_changed", "major": 1}]},
        "resources": [],
        "dispatch": {"template": {"id": "controller.viewer", "revision": "1"}, "instance_key": "singleton"},
        "lifecycle": {"health_timeout_ms": 2000, "drain_timeout_ms": 500}
    })
}

fn verifier() -> ManifestVerifier {
    let mut doc = sign(manifest());
    doc.signatures.clear();
    let pk = sign_with_seed(&mut doc, "ml-dsa-65", KEY_ID, &SEED).unwrap();
    ManifestVerifier::default_policy(&[ManifestKey { algorithm: "ml-dsa-65".into(), key_id: KEY_ID.into(), public_key: pk }]).unwrap()
}

/// Every request is olga with read scope.
struct Olga;

impl Authenticator for Olga {
    fn authenticate(&self, _: &axum::http::request::Parts) -> Option<Authenticated> {
        Some(Authenticated {
            principal: Principal { kind: PrincipalKind::User, id: PrincipalId::new("olga").unwrap() },
            scopes: vec![Scope::Read],
            session: SessionId::new("sess-int2"),
            auth_method: None,
        })
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn edge_forward_reaches_the_node_and_never_relays_401() {
    let dir = tempfile::tempdir().unwrap();
    let ctl = dir.path().join("ctl");
    let state = dir.path().join("state");
    std::fs::create_dir_all(&ctl).unwrap();
    std::fs::create_dir_all(&state).unwrap();
    std::env::set_var("OZMA_NODE_API_TOKEN", NODE_TOKEN);
    std::env::remove_var("OZMA_AUTH");
    let paths = ozma_controller_keystore::KeyPaths::from_env(&ctl);
    let master = paths.load_master_key(true).unwrap();
    let (reg, _, _) = ozma_controller_keystore::registry::create_for_tests(&master).unwrap();
    ozma_controller_keystore::fsio::write_private(&paths.registry, serde_json::to_string_pretty(&reg).unwrap().as_bytes()).unwrap();

    let host_cell = Arc::new(OnceLock::new());
    let setup = ozma_controller::core_auth::setup(ozma_controller::core_auth::SetupPaths {
        controller_dir: &ctl,
        state_dir: &state,
        legacy_plain_tokens: false,
        host: host_cell.clone(),
    })
    .unwrap();
    let log: NodeLog = Arc::default();
    let node_port = fake_node(log.clone()).await;
    let reg = ozma_controller_core::nodes::NodeRegistration::from_contract(&json!({
        "id": "n1", "host": "127.0.0.1", "port": 7331, "role": "compute", "hw": "int2", "fw_version": "1",
        "proto_version": 1, "api_port": node_port
    }))
    .unwrap();
    setup.nodes.registry.register(reg, None).unwrap();

    let nodes = ozma_controller::node_gateway::NodeAccess::new(setup.nodes.registry.clone(), host_cell.clone()).unwrap();
    nodes.serve_gateway(0).await.unwrap();
    let core = ControllerCore::build(CoreParts {
        setup: &setup,
        host: host_cell.clone(),
        state_dir: &state,
        controller_dir: &ctl,
        plan_settings: BTreeMap::new(),
        plan_leases: BTreeMap::new(),
        nodes: nodes.clone(),
        api_port: None,
        host_routes: BTreeMap::new(),
    })
    .unwrap();
    let mut config = HostConfig::new(ozma_controller::legacy::core_descriptor());
    config.node_forwarder = Some(nodes.clone());
    config.session_store = Some(Arc::new(ozma_controller::browser_session::CoreSessions(setup.auth.clone())));
    config.route_policy = ozma_capability::set::RoutePolicy::from_value(&json!({
        "unauthenticated": {"viewer": {}},
        "browser_session_optional": {"viewer": ["whoami"]}
    }))
    .unwrap();
    let host = Host::new(config, verifier(), core.clone());
    let _ = host_cell.set(host.clone());
    core.attach(&host);
    let ticket = host.admit(&sign(manifest())).unwrap();
    let viewer = Arc::new(Viewer::default());
    let runtime = CapabilityRuntime::with_rules(ticket.manifest.clone(), viewer.clone(), host.config().rules.clone());
    host.attach_runtime(&ticket, runtime);
    host.activate(&ticket).await.unwrap();

    // The edge over HTTP on an ephemeral loopback port.
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let edge = listener.local_addr().unwrap();
    let router = Edge::new(host.clone(), Arc::new(Olga)).router();
    tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    let http = reqwest::Client::builder().no_proxy().build().unwrap();
    let get = |p: &str| http.get(format!("http://{edge}{p}")).send();

    // The node's answer reaches the client, with the node's token added by
    // the core and the node's cookie and private headers dropped.
    let r = get("/api/v1/int2/frame/frame").await.unwrap();
    assert_eq!(r.status(), 200);
    assert!(r.headers().get("set-cookie").is_none(), "no node set-cookie");
    assert!(r.headers().get("x-node-private").is_none(), "only kept headers");
    let body: Value = r.json().await.unwrap();
    assert_eq!(body["target"], "/display/frame");
    assert_eq!(body["frame"].as_str().unwrap().len(), 50_000, "the whole node body streamed");
    assert_eq!(log.lock().unwrap().last().cloned(), Some(("/display/frame".into(), Some(format!("Bearer {NODE_TOKEN}")))));

    // A stalled node cannot hold an edge-forward request past the credential lifetime.
    let stalled = tokio::time::timeout(std::time::Duration::from_secs(3), get("/api/v1/int2/frame/stall"))
        .await
        .expect("node fetch must end at the 1 s handle deadline")
        .unwrap();
    assert_eq!(stalled.status(), 502);
    assert_eq!(log.lock().unwrap().last().unwrap().0, "/display/stall");

    // A node 401 and 403 are never relayed: 502 node_credential_rejected.
    for path in ["denied", "forbidden"] {
        let r = get(&format!("/api/v1/int2/frame/{path}")).await.unwrap();
        assert_eq!(r.status(), 502, "node {path}");
        assert!(r.headers().get("www-authenticate").is_none());
        let body: Value = r.json().await.unwrap();
        assert_eq!(body["detail"]["code"], "node_credential_rejected", "{body}");
    }

    // errors: map keeps a node error's status and detail.
    let r = get("/api/v1/int2/frame/missing").await.unwrap();
    assert_eq!(r.status(), 404);
    assert_eq!(r.json::<Value>().await.unwrap(), json!({"detail": "no such frame"}));

    // Outside the handle's prefix: refused by the core, no node request.
    let before = log.lock().unwrap().len();
    let r = get("/api/v1/int2/stale/frame").await.unwrap();
    assert_eq!(r.status(), 502);
    assert_eq!(r.json::<Value>().await.unwrap(), json!({"detail": "Node unreachable"}));
    assert_eq!(log.lock().unwrap().len(), before, "a refused handle reaches no node");

    // browser_session: optional over C1's session store.
    let olga = setup.auth.users.create_user("olga", "Olga", "pw-int2", "olga@int2.example", "member").unwrap();
    let now = ozma_controller_auth::jwt::now_secs();
    let verified_auth_time_ms = 1_700_000_000_123;
    let cookie = setup.auth.sessions.create_with(
        &olga.id,
        "127.0.0.1",
        "federated:google",
        None,
        Some(verified_auth_time_ms),
        now,
    ).0;
    let whoami = |cookie: Option<String>| {
        let mut req = http.get(format!("http://{edge}/api/v1/int2/whoami"));
        if let Some(c) = cookie {
            req = req.header("cookie", format!("ozma_session={c}"));
        }
        req.send()
    };
    let with = http.get(format!("http://{edge}/api/v1/int2/whoami"))
        .header("cookie", format!("ozma_session={cookie}"))
        .header("authenticated_at_ms", "1")
        .send().await.unwrap().json::<Value>().await.unwrap();
    assert_eq!(with["principal"], olga.id.as_str(), "{with}");
    assert_eq!(with["session"], ozma_controller::browser_session::session_reference(&cookie));
    assert_eq!(with["authenticated_at_ms"], verified_auth_time_ms, "client header cannot override core session evidence");
    assert!(!with.to_string().contains(&cookie), "the cookie never reaches the capability");
    let without_evidence_cookie = setup.auth.sessions.create_with(
        &olga.id, "127.0.0.1", "federated:google", None, None, now,
    ).0;
    let without_evidence = whoami(Some(without_evidence_cookie)).await.unwrap().json::<Value>().await.unwrap();
    assert!(without_evidence["authenticated_at_ms"].is_null(), "missing evidence stays absent: {without_evidence}");
    let bad = whoami(Some("not-a-session".into())).await.unwrap().json::<Value>().await.unwrap();
    assert_eq!((bad["principal"].clone(), bad["auth_failed"].clone()), (Value::Null, json!(true)), "{bad}");
    let none = whoami(None).await.unwrap().json::<Value>().await.unwrap();
    assert_eq!(none["principal"], Value::Null, "{none}");

    // capability.state_changed: another capability loads and unloads.
    let ticket = host.admit(&sign(other_manifest())).unwrap();
    let generation = ticket.generation;
    struct Idle;
    impl Capability for Idle {}
    let runtime = CapabilityRuntime::with_rules(ticket.manifest.clone(), Arc::new(Idle), host.config().rules.clone());
    host.attach_runtime(&ticket, runtime);
    host.activate(&ticket).await.unwrap();
    host.unload("other").await.unwrap();
    let want: Vec<Value> = ["registered", "healthy", "serving", "draining", "unregistered"]
        .iter()
        .map(|s| json!({"capability": "other", "generation": generation, "state": s}))
        .collect();
    let others = || -> Vec<Value> { viewer.events.lock().unwrap().iter().filter(|e| e["capability"] == "other").cloned().collect() };
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while others().len() < want.len() && std::time::Instant::now() < deadline {
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    assert_eq!(others(), want);
    // The viewer saw its own `serving` (it subscribes from then on).
    assert_eq!(viewer.events.lock().unwrap()[0], json!({"capability": "viewer", "generation": 1, "state": "serving"}));
}
