// SPDX-License-Identifier: AGPL-3.0-only
//! C7 contract conformance: every core operation the 25 capability
//! manifests require (`tests/fixtures/c7/manifest-requires.json`), called
//! through the capability host by an in-process stub of each caller,
//! against the integrated core (`ControllerCore` over the real key store,
//! auth, node registry, focus owner, settings store and node gateway).
//!
//! Checked per operation:
//!
//! * every capability that lists it in `requires[].methods` and is inside
//!   the contract's allow-list gets a schema-valid answer
//!   (`rpc.<method>.response`), or a fault the operation documents when the
//!   caller's own state rules success out (for example `secrets.seal` for a
//!   capability without a `secret` lease);
//! * a lister outside the allow-list, a capability that does not list it
//!   (host, `requires`) and an intruder that requires every method (core,
//!   A4-GRANT allow-lists) are denied;
//! * schema-invalid arguments are `invalid_request`, and the operation's
//!   documented faults (`not_found`, `conflict`, `denied`, `unavailable`,
//!   `resource_exhausted`) are produced.
//!
//! Plus: extension callbacks through the host, `on_behalf_of` scope rules,
//! node credentials through the gateway and the edge forward, streamed
//! `nodes.http`, call deadlines, and fan-out of `settings.changed`,
//! `resource.owner_changed`, `node.*` and `user.*` to every subscriber.
//!
//! One test: the core reads its configuration from the process environment.
//! The result matrix goes to `target/tmp/c7/conformance.json`.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine;
use bytes::Bytes;
use ozma_capability::capability::{Capability, Cx, EventDelivery, HandlerError, HttpRequest, HttpResponse, RpcRequest};
use ozma_capability::client::{CallOptions, CapabilityRuntime, CoreClient};
use ozma_capability::context::{Principal, PrincipalId, PrincipalKind, SessionId};
use ozma_capability::host::{Authenticated, CallBody, CoreCall, CoreReply, CoreService, Host, HostConfig, HttpCall, HttpOutcome, ReplyBody};
use ozma_capability::manifest::{ManifestDocument, Method};
use ozma_capability::scopes::Scope;
use ozma_capability::session::Chunk;
use ozma_capability::signing::{sign_with_seed, ManifestKey, ManifestVerifier};
use ozma_capability::wire::Phase;
use ozma_capability::Fault;
use ozma_controller::contract::{self, Callers};
use ozma_controller::core_service::{ControllerCore, CoreParts};
use serde_json::{json, Map, Value};

const SEED: [u8; 32] = [11; 32];
const KEY_ID: &str = "c7-test";
const CORE: &str = "org.ozma.controller.core";
const INTRUDER: &str = "c7-intruder";
const NODE_TOKEN: &str = "c7-node-token";
const ISSUER: &str = "https://idp.c7.example";

// ── Fake node ──────────────────────────────────────────────────────────────

#[derive(Default)]
struct NodeLog {
    seen: Vec<(String, String, Option<String>, usize)>,
}

async fn fake_node(log: Arc<Mutex<NodeLog>>) -> u16 {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let app = axum::Router::new().fallback(move |req: axum::extract::Request| {
        let log = log.clone();
        async move {
            let (parts, body) = req.into_parts();
            let body = axum::body::to_bytes(body, 1 << 24).await.unwrap_or_default();
            let target = parts.uri.path_and_query().map(|p| p.to_string()).unwrap_or_default();
            let auth = parts.headers.get("authorization").and_then(|v| v.to_str().ok()).map(str::to_string);
            log.lock().unwrap().seen.push((parts.method.to_string(), target.clone(), auth, body.len()));
            if target.starts_with("/stall") {
                tokio::time::sleep(Duration::from_secs(3)).await;
            }
            if target.starts_with("/big") {
                return axum::response::Response::builder().status(200).body(axum::body::Body::from(vec![b'x'; 100_000])).unwrap();
            }
            if target.contains("forbidden") {
                return axum::response::Response::builder().status(403).body(axum::body::Body::from("no")).unwrap();
            }
            let echo = json!({"method": parts.method.as_str(), "target": target, "body_len": body.len()});
            axum::response::Response::builder()
                .status(200)
                .header("content-type", "application/json")
                .body(axum::body::Body::from(echo.to_string()))
                .unwrap()
        }
    });
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    port
}

// ── Stub capability ────────────────────────────────────────────────────────

#[derive(Clone)]
enum HttpPlan {
    /// Core calls on behalf of the request.
    Calls(Vec<(String, Value)>),
    /// Answer with an edge forward of `path` on `node_id`.
    Forward { node_id: String, path: String },
}

struct Stub {
    id: String,
    core: Mutex<Option<CoreClient>>,
    events: Mutex<Vec<(String, Value)>>,
    plan: Mutex<Option<HttpPlan>>,
    results: Mutex<Vec<Result<Value, Fault>>>,
    callbacks: Mutex<Vec<(String, Value)>>,
}

impl Stub {
    fn new(id: &str) -> Arc<Self> {
        Arc::new(Self {
            id: id.into(),
            core: Mutex::new(None),
            events: Mutex::new(Vec::new()),
            plan: Mutex::new(None),
            results: Mutex::new(Vec::new()),
            callbacks: Mutex::new(Vec::new()),
        })
    }

    fn client(&self) -> CoreClient {
        self.core.lock().unwrap().clone().expect("stub bound")
    }
}

#[async_trait]
impl Capability for Stub {
    async fn lifecycle(&self, _phase: Phase, cx: &Cx) -> Result<Option<String>, HandlerError> {
        let mut core = self.core.lock().unwrap();
        if core.is_none() {
            *core = Some(cx.core.clone());
        }
        Ok(None)
    }

    async fn http(&self, _request: HttpRequest, cx: Cx) -> Result<HttpResponse, HandlerError> {
        let plan = self.plan.lock().unwrap().clone();
        match plan {
            Some(HttpPlan::Calls(calls)) => {
                for (method, args) in calls {
                    let options = CallOptions {
                        on_behalf_of: Some(cx.request_id.clone()),
                        ..Default::default()
                    };
                    let r = cx.core.call_with(CORE, 1, &method, args, options).await.map(|(v, _)| v).map_err(|e| e.fault);
                    self.results.lock().unwrap().push(r);
                }
                Ok(HttpResponse::json(200, &json!({"ok": true})))
            }
            Some(HttpPlan::Forward { node_id, path }) => {
                let args = json!({"node_id": node_id, "methods": ["GET"], "path_prefix": "/display", "ttl_ms": 10_000,
                                  "purpose": "c7-forward", "for_request": cx.request_id, "max_uses": 1});
                match cx.core.call(CORE, 1, "nodes.credential.open", args).await {
                    Ok(v) => {
                        let h = v["handle"].as_str().unwrap_or_default().to_string();
                        self.results.lock().unwrap().push(Ok(v));
                        Ok(HttpResponse::new(200, Bytes::new()).header("ozma-node-forward", &h).header("ozma-node-path", &path))
                    }
                    Err(e) => {
                        self.results.lock().unwrap().push(Err(e.fault));
                        Ok(HttpResponse::json(500, &json!({"fault": format!("{:?}", e.fault)})))
                    }
                }
            }
            None => Ok(HttpResponse::json(200, &json!({"capability": self.id}))),
        }
    }

    async fn rpc(&self, request: RpcRequest, _cx: Cx) -> Result<Value, HandlerError> {
        self.callbacks.lock().unwrap().push((request.method.clone(), Value::Object(request.args.clone())));
        match request.method.as_str() {
            "pairing.registration_response" => Ok(json!({"turn_credentials": {"username": "u", "credential": "c"}, "not_allowed": 1})),
            "scenarios.status_section" => Ok(json!({"workflows": ["w1"], "active": 0})),
            "pairing.node_trust" => Ok(json!({"trusted": true, "node_certificate": "nc", "controller_certificate": "cc"})),
            "peers.list" => Ok(json!({"peers": [{"id": "peer-1", "online": true}]})),
            "proxy.host_routes" => Ok(json!({"routes": [
                {"host": "app.svc.example", "listener": "proxy", "mode": "redirect", "require_session": true},
                {"host": "evil.example", "listener": "proxy", "mode": "forward", "require_session": false}
            ]})),
            "slow.section" => {
                tokio::time::sleep(Duration::from_secs(2)).await;
                Ok(json!({}))
            }
            _ => Err(Fault::Unsupported.into()),
        }
    }

    async fn event(&self, event: EventDelivery, _cx: Cx) -> Result<(), HandlerError> {
        self.events.lock().unwrap().push((event.topic, Value::Object(event.data)));
        Ok(())
    }
}

// ── Manifests ──────────────────────────────────────────────────────────────

fn fixture() -> Value {
    serde_json::from_str(include_str!("fixtures/c7/manifest-requires.json")).unwrap()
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

fn verifier() -> ManifestVerifier {
    let mut doc = sign(stub_manifest("probe", &json!({"requires": [], "resources": [], "provides": []})));
    doc.signatures.clear();
    let pk = sign_with_seed(&mut doc, "ml-dsa-65", KEY_ID, &SEED).unwrap();
    ManifestVerifier::default_policy(&[ManifestKey {
        algorithm: "ml-dsa-65".into(),
        key_id: KEY_ID.into(),
        public_key: pk,
    }])
    .unwrap()
}

/// A stub manifest at the capability's own ABI minor (at least 1.1, which
/// leases need; INT-2: the host serves 1.4) with its core requirement, its
/// `setting` and `secret` leases, one read route and a subscription to every
/// core topic. Network-services gets a `port` lease for its host claims.
fn stub_manifest(id: &str, src: &Value) -> Value {
    let mut resources: Vec<Value> = src["resources"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|r| r["kind"] == "setting" || r["kind"] == "secret")
        .cloned()
        .collect();
    if id == "network-services" {
        resources.push(json!({"id": "proxy", "kind": "port", "name": "tcp/18443", "use": "exclusive", "access": "read-write"}));
    }
    json!({
        "id": id, "version": "1.0.0", "contract": {"major": 1, "minor": src["contract"]["minor"].as_u64().unwrap_or(1).max(1)},
        "implementation": "rust-inproc", "origin": {"kind": "in-tree"}, "entrypoint": id,
        "provides": [{"contract": format!("org.ozma.controller.{id}"), "major": 1, "minor": 0}],
        "requires": src["requires"].clone(),
        "routes": [{"id": "c7.probe", "path": format!("/c7/{id}"), "methods": ["GET"], "scope": "read", "kind": "http"}],
        "events": {"publish": [], "subscribe": [{"topic": "org.ozma.controller.core.*", "major": 1}]},
        "resources": resources,
        "dispatch": {"template": {"id": format!("controller.{id}"), "revision": "1"}, "instance_key": "singleton"},
        "lifecycle": {"health_timeout_ms": 2000, "drain_timeout_ms": 500}
    })
}

// ── World ──────────────────────────────────────────────────────────────────

struct World {
    _dir: tempfile::TempDir,
    host: Host,
    core: Arc<ControllerCore>,
    setup: Arc<ozma_controller::core_auth::Setup>,
    stubs: BTreeMap<String, Arc<Stub>>,
    /// `requires[].methods` on core per capability.
    requires: BTreeMap<String, BTreeSet<String>>,
    secret_lease: BTreeMap<String, String>,
    has_setting: BTreeSet<String>,
    node_log: Arc<Mutex<NodeLog>>,
    user_id: String,
}

fn user(scopes: &[Scope]) -> Option<Authenticated> {
    Some(Authenticated {
        principal: Principal {
            kind: PrincipalKind::User,
            id: PrincipalId::new("olga").unwrap(),
        },
        scopes: scopes.to_vec(),
        session: SessionId::new("sess-c7"),
        auth_method: None,
    })
}

fn get(path: &str, auth: Option<Authenticated>) -> HttpCall {
    HttpCall {
        method: Method::Get,
        path: path.into(),
        query: String::new(),
        headers: vec![],
        body: CallBody::Empty,
        content_length: None,
        auth,
        request_id: None,
        upgrade: false,
        client_cert: None,
    }
}

async fn world() -> World {
    let dir = tempfile::tempdir().unwrap();
    let ctl = dir.path().join("ctl");
    let state = dir.path().join("state");
    std::fs::create_dir_all(&ctl).unwrap();
    std::fs::create_dir_all(&state).unwrap();
    // The process environment the core reads (as main.py's).
    std::env::set_var("OZMA_MESH_CA_ENABLED", "1");
    std::env::set_var("OZMA_NODE_API_TOKEN", NODE_TOKEN);
    std::env::remove_var("OZMA_AUTH");
    std::env::set_var("OZMA_SUPERVISOR_STATUS_URL", "http://supervisor.c7.example/status");
    std::fs::write(ctl.join("idp_config.json"), json!({"issuer_url": ISSUER}).to_string()).unwrap();
    // Controller identity and Ed25519 mesh CA in a Python-layout registry.
    let paths = ozma_controller_keystore::KeyPaths::from_env(&ctl);
    let master = paths.load_master_key(true).unwrap();
    let (reg, _, _) = ozma_controller_keystore::registry::create_for_tests(&master).unwrap();
    ozma_controller_keystore::fsio::write_private(&paths.registry, serde_json::to_string_pretty(&reg).unwrap().as_bytes()).unwrap();

    let host_cell = Arc::new(OnceLock::new());
    let setup = Arc::new(
        ozma_controller::core_auth::setup(ozma_controller::core_auth::SetupPaths {
            controller_dir: &ctl,
            state_dir: &state,
            legacy_plain_tokens: false,
            host: host_cell.clone(),
        })
        .unwrap(),
    );
    // An export-method key store for the backup blob.
    setup.keys.zk().init_export().unwrap();
    let olga = setup.auth.users.create_user("olga", "Olga", "pw-c7", "olga@c7.example", "owner").unwrap();

    let node_log = Arc::new(Mutex::new(NodeLog::default()));
    let node_port = fake_node(node_log.clone()).await;
    let reg = ozma_controller_core::nodes::NodeRegistration::from_contract(&json!({
        "id": "n1", "host": "127.0.0.1", "port": 7331, "role": "compute", "hw": "c7", "fw_version": "1",
        "proto_version": 1, "api_port": node_port, "vnc_host": "127.0.0.1", "vnc_port": 5901
    }))
    .unwrap();
    setup.nodes.registry.register(reg, None).unwrap();

    let fx = fixture();
    let caps = fx["capabilities"].as_object().unwrap().clone();
    let mut requires = BTreeMap::new();
    let mut secret_lease = BTreeMap::new();
    let mut has_setting = BTreeSet::new();
    let mut plan_settings = BTreeMap::new();
    for (cap, v) in &caps {
        let methods: BTreeSet<String> = v["requires"]
            .as_array()
            .unwrap()
            .iter()
            .flat_map(|r| r["methods"].as_array().cloned().unwrap_or_default())
            .filter_map(|m| m.as_str().map(str::to_string))
            .collect();
        requires.insert(cap.clone(), methods);
        for r in v["resources"].as_array().unwrap() {
            if r["kind"] == "secret" && !secret_lease.contains_key(cap) {
                secret_lease.insert(cap.clone(), r["id"].as_str().unwrap().to_string());
            }
            if r["kind"] == "setting" {
                plan_settings.insert(format!("{}.c7", r["name"].as_str().unwrap()), json!("seed"));
                has_setting.insert(cap.clone());
            }
        }
    }
    let nodes = ozma_controller::node_gateway::NodeAccess::new(setup.nodes.registry.clone(), host_cell.clone()).unwrap();
    nodes.serve_gateway(0).await.unwrap();
    let core = ControllerCore::build(CoreParts {
        setup: &setup,
        host: host_cell.clone(),
        state_dir: &state,
        controller_dir: &ctl,
        plan_settings,
        plan_leases: BTreeMap::new(),
        nodes: nodes.clone(),
        api_port: Some(7380),
        host_routes: BTreeMap::from([("network-services".to_string(), vec!["*.svc.example".to_string()])]),
    })
    .unwrap();
    let mut config = HostConfig::new(ozma_controller::legacy::core_descriptor());
    config.node_forwarder = Some(nodes.clone());
    let host = Host::new(config, verifier(), core.clone());
    let _ = host_cell.set(host.clone());
    core.attach(&host);

    let mut stubs = BTreeMap::new();
    let mut all: Vec<(String, Value)> = caps.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
    all.push((INTRUDER.into(), json!({"requires": [{"contract": CORE, "major": 1, "min_minor": 0}], "resources": [
        {"id": "settings", "kind": "setting", "name": INTRUDER, "use": "exclusive", "access": "read-write"}
    ]})));
    for (cap, src) in all {
        let doc = sign(stub_manifest(&cap, &src));
        let ticket = host.admit(&doc).unwrap_or_else(|e| panic!("admit {cap}: {e}"));
        // The runtime's manifest requires every core method, so the SDK
        // refuses nothing locally: every denial is the host's or the core's.
        let mut widened = (*ticket.manifest).clone();
        for r in &mut widened.requires {
            r.methods = None;
        }
        let stub = Stub::new(&cap);
        let runtime = CapabilityRuntime::with_rules(Arc::new(widened), stub.clone(), host.config().rules.clone());
        host.attach_runtime(&ticket, runtime);
        host.activate(&ticket).await.unwrap_or_else(|e| panic!("activate {cap}: {e}"));
        stubs.insert(cap.clone(), stub);
    }
    World {
        _dir: dir,
        host,
        core,
        setup,
        stubs,
        requires,
        secret_lease,
        has_setting,
        node_log,
        user_id: olga.id,
    }
}

impl World {
    async fn call(&self, cap: &str, method: &str, args: Value) -> Result<Value, Fault> {
        self.stubs[cap].client().call(CORE, 1, method, args).await.map_err(|e| e.fault)
    }

    /// A call straight into the core service as `cap` (no host `requires` check).
    async fn core_call(&self, cap: &str, method: &str, args: Value) -> Result<Value, Fault> {
        let call = CoreCall {
            caller: ozma_capability::context::Caller { capability: cap.into(), generation: self.host.active_generation(cap).unwrap() },
            contract: CORE.into(),
            major: 1,
            method: method.into(),
            args: args.as_object().unwrap().clone(),
            delegated: None,
            timeout_ms: 5000,
        };
        self.core.call(call).await.map_err(|e| e.fault)
    }

    async fn call_timeout(&self, cap: &str, method: &str, args: Value, timeout_ms: u64) -> Result<Value, Fault> {
        let o = CallOptions {
            timeout_ms: Some(timeout_ms),
            ..Default::default()
        };
        self.stubs[cap].client().call_with(CORE, 1, method, args, o).await.map(|(v, _)| v).map_err(|e| e.fault)
    }

    /// Run `calls` as `cap` on behalf of a request with `scopes`.
    async fn on_behalf(&self, cap: &str, scopes: &[Scope], calls: Vec<(&str, Value)>) -> Vec<Result<Value, Fault>> {
        let stub = &self.stubs[cap];
        stub.results.lock().unwrap().clear();
        *stub.plan.lock().unwrap() = Some(HttpPlan::Calls(calls.into_iter().map(|(m, a)| (m.to_string(), a)).collect()));
        let out = self.host.http(get(&format!("/c7/{cap}"), user(scopes))).await;
        assert!(matches!(out, HttpOutcome::Response { status: 200, .. }), "{cap} http: {out:?}");
        *stub.plan.lock().unwrap() = None;
        std::mem::take(&mut *stub.results.lock().unwrap())
    }

    fn listers(&self, method: &str) -> Vec<String> {
        self.requires.iter().filter(|(_, m)| m.contains(method)).map(|(c, _)| c.clone()).collect()
    }
}

fn valid(method: &str, v: &Value) -> Result<(), String> {
    match contract::schema().check(&format!("rpc.{method}.response"), v) {
        Some(r) => r,
        None => Err(format!("no response schema for {method}")),
    }
}

/// A documented fault the caller's own state can produce on the valid path
/// (and why), else `None`.
fn tolerated(method: &str, cap: &str, w: &World) -> Option<(Fault, &'static str)> {
    let leased = w.secret_lease.contains_key(cap);
    match method {
        "secrets.open" if !leased => Some((Fault::Denied, "the capability declares no secret lease")),
        "secrets.seal" | "secrets.unseal" | "secrets.mac" if !leased => Some((Fault::NotFound, "no secret lease, so no handle")),
        "settings.get" if !w.has_setting.contains(cap) => Some((Fault::Denied, "the manifest declares no setting lease")),
        _ => None,
    }
}

/// The valid-path calls for `method` as `cap`: earlier calls set up state
/// (handles, sealed values); the last answer is the one checked.
async fn valid_path(w: &World, method: &str, cap: &str) -> Result<Value, Fault> {
    let lease = w.secret_lease.get(cap).cloned();
    let open = |ops: Value| match &lease {
        Some(l) => json!({"lease": l, "operations": ops}),
        None => json!({"lease": "c7-no-lease", "operations": ops}),
    };
    let handle = |v: &Result<Value, Fault>| v.as_ref().ok().and_then(|v| v["handle"].as_str().map(str::to_string)).unwrap_or_else(|| "h".repeat(32));
    match method {
        "settings.get" => w.call(cap, method, json!({"key": format!("{cap}.c7")})).await,
        "settings.set" => w.call(cap, method, json!({"key": format!("{cap}.c7-group"), "value": {"a": 1, "b_sealed": {"envelope_b64": "x"}}})).await,
        "secrets.open" => w.call(cap, method, open(json!(["seal", "unseal"]))).await,
        "secrets.close" => {
            let h = w.call(cap, "secrets.open", open(json!(["seal"]))).await;
            w.call(cap, method, json!({"handle": handle(&h)})).await
        }
        "secrets.seal" => {
            let h = w.call(cap, "secrets.open", open(json!(["seal"]))).await;
            if h.is_err() && lease.is_none() {
                return w.call(cap, method, json!({"handle": "h".repeat(32), "plaintext_b64": B64.encode("x")})).await;
            }
            w.call(cap, method, json!({"handle": handle(&h), "plaintext_b64": B64.encode("c7 secret"), "aad_b64": B64.encode(format!("org.ozma.controller.{cap}/c7/1/v"))})).await
        }
        "secrets.unseal" => {
            let h = w.call(cap, "secrets.open", open(json!(["seal", "unseal"]))).await;
            let aad = B64.encode(format!("org.ozma.controller.{cap}/c7/1/v"));
            let seal = json!({"handle": handle(&h), "plaintext_b64": B64.encode("c7 secret"), "aad_b64": aad});
            // A capability that only unseals (read-only lease, no
            // secrets.seal in requires) opens values the operator sealed
            // under its lease at import: seal in process, as that import.
            let sealed = if w.requires[cap].contains("secrets.seal") {
                w.call(cap, "secrets.seal", seal).await
            } else {
                w.core_call(cap, "secrets.seal", seal).await
            };
            let sealed = sealed.ok().and_then(|v| v["sealed"].as_str().map(str::to_string)).unwrap_or_else(|| "AAAA".into());
            let r = w.call(cap, method, json!({"handle": handle(&h), "sealed": sealed, "aad_b64": aad})).await;
            if let Ok(v) = &r {
                assert_eq!(v["plaintext_b64"], B64.encode("c7 secret"), "{cap} unseal round trip");
            }
            r
        }
        "secrets.mac" => {
            let h = w.call(cap, "secrets.open", open(json!(["seal", "mac"]))).await;
            let key = w.call(cap, "secrets.seal", json!({"handle": handle(&h), "plaintext_b64": B64.encode("turn-shared"), "usage": "mac-key"})).await;
            let key = key.ok().and_then(|v| v["sealed"].as_str().map(str::to_string)).unwrap_or_default();
            w.call(cap, method, json!({"handle": handle(&h), "key": key, "data_b64": B64.encode("1700000000:u"), "algorithm": "hmac-sha1"})).await
        }
        "secrets.derive" => w.call(cap, method, json!({"lease": lease.clone().unwrap_or_default(), "purpose": "c7", "operations": ["seal"]})).await,
        "identity.public_keys" => w.call(cap, method, json!({})).await,
        "identity.sign" => match cap {
            "msp-it" => {
                let h = w.call(cap, "secrets.open", json!({"key": "controller-identity", "operations": ["sign"]})).await;
                w.call(cap, method, json!({"handle": handle(&h), "domain": "scoped", "label": "catalog", "payload_b64": B64.encode("c7")})).await
            }
            "mesh-connect" => {
                let h = w.call(cap, "secrets.open", json!({"key": "mesh-ca", "operations": ["sign"]})).await;
                w.call(cap, method, json!({"handle": handle(&h), "domain": "mesh-node-certificate-v1", "node_id": "n1",
                    "public_key_b64": B64.encode([7u8; 32]), "capabilities": ["hid"], "not_after": 4_102_444_800.0})).await
            }
            _ => {
                let h = w.call(cap, "secrets.open", json!({"key": "jwt", "operations": ["sign"]})).await;
                let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs() as i64;
                let claims = json!({"iss": ISSUER, "sub": "olga", "aud": "client-1", "iat": now, "exp": now + 600});
                let r = w.call(cap, method, json!({"handle": handle(&h), "domain": "oidc-id-token-v1", "claims_b64": B64.encode(claims.to_string())})).await;
                if let Ok(v) = &r {
                    assert_eq!(v["token"].as_str().unwrap().split('.').count(), 3, "compact JWS");
                }
                r
            }
        },
        "identity.rotate_mesh_ca" => w.call(cap, method, json!({"overlap_seconds": 3600})).await,
        "identity.set_mesh_ca_overlap" => w.call(cap, method, json!({"overlap_seconds": 60})).await,
        "keys.backup_blob.export" => {
            let r = w.on_behalf(cap, &[Scope::Admin], vec![(method, json!({}))]).await;
            r.into_iter().next().unwrap()
        }
        "keys.backup_blob.import" => {
            let r = w.on_behalf(cap, &[Scope::Admin], vec![("keys.backup_blob.export", json!({}))]).await;
            let blob = r[0].as_ref().map(|v| v["blob_b64"].clone()).unwrap_or(json!(""));
            let r = w.on_behalf(cap, &[Scope::Admin], vec![(method, json!({"blob_b64": blob}))]).await;
            r.into_iter().next().unwrap()
        }
        "nodes.get" => w.call(cap, method, json!({"node_id": "n1"})).await,
        "nodes.list" => w.call(cap, method, json!({})).await,
        "nodes.http" => {
            let r = w.call(cap, method, json!({"node_id": "n1", "method": "POST", "path": "/c7/echo?x=1",
                "headers": [["content-type", "application/json"]], "body_b64": B64.encode("{\"a\":1}")})).await;
            if let Ok(v) = &r {
                assert_eq!(v["status"], 200);
                let body: Value = serde_json::from_slice(&B64.decode(v["body_b64"].as_str().unwrap()).unwrap()).unwrap();
                assert_eq!(body["target"], "/c7/echo?x=1");
            }
            r
        }
        "nodes.credential.open" => w.call(cap, method, json!({"node_id": "n1", "methods": ["GET"], "path_prefix": "/display", "ttl_ms": 30_000, "purpose": "c7"})).await,
        "nodes.credential.revoke" => {
            let h = w.call(cap, "nodes.credential.open", json!({"node_id": "n1", "methods": ["GET"], "path_prefix": "/display", "ttl_ms": 30_000, "purpose": "c7"})).await;
            let r = w.call(cap, method, json!({"handle": handle(&h)})).await;
            assert_eq!(r.as_ref().ok().map(|v| v["revoked"].clone()), Some(json!(true)), "{cap} revokes its own handle");
            r
        }
        "nodes.update_display_outputs" => w.call(cap, method, json!({"node_id": "n1", "display_outputs": [{"width": 1920, "height": 1080, "name": "HDMI-1"}]})).await,
        "nodes.update_audio_ports" => w.call(cap, method, json!({"node_id": "n1", "audio_vban_port": 6980, "mic_vban_port": null})).await,
        "nodes.upsert" => w.call(cap, method, json!({"node": {"id": "m1._ozma._udp.local.", "host": "127.0.0.2", "port": 7331, "role": "compute",
            "hw": "c7", "fw_version": "1", "proto_version": 1}, "source": "mdns"})).await,
        "nodes.remove" => {
            w.call(cap, "nodes.upsert", json!({"node": {"id": "m2", "host": "127.0.0.3", "port": 7331, "role": "compute",
                "hw": "c7", "fw_version": "1", "proto_version": 1}, "source": "mdns"})).await.unwrap();
            let r = w.call(cap, method, json!({"node_id": "m2"})).await;
            assert_eq!(r.as_ref().ok().map(|v| v["removed"].clone()), Some(json!(true)));
            r
        }
        "focus.activate" => w.call(cap, method, json!({"node_id": "n1", "scenario_id": "s-c7"})).await,
        "focus.active" => w.call(cap, method, json!({})).await,
        "focus.set_scenario" => w.call(cap, method, json!({"scenario_id": "s-unbound"})).await,
        "focus.route_current" => w.call(cap, method, json!({})).await,
        "controller.info" => w.call(cap, method, json!({})).await,
        "extensions.register" => {
            let (point, m) = match cap {
                "automation" => ("status.section", "scenarios.status_section"),
                "mesh-connect" => ("node.registration.response", "pairing.registration_response"),
                _ => ("edge.host_route", "proxy.host_routes"),
            };
            w.call(cap, method, json!({"point": point, "method": m, "timeout_ms": 1000})).await
        }
        "resources.set_owner" => w.call(cap, method, json!({"resource": {"type": "service", "id": "svc-c7"},
            "owner": {"kind": "user", "ref": {"mesh": "local", "id": w.user_id}}})).await,
        "resources.clear_owner" => {
            w.call(cap, "resources.set_owner", json!({"resource": {"type": "service", "id": "svc-clear"},
                "owner": {"kind": "user", "ref": {"mesh": "local", "id": w.user_id}}})).await.unwrap();
            w.call(cap, method, json!({"resource": {"type": "service", "id": "svc-clear"}})).await
        }
        "sessions.create" => w.call(cap, method, json!({"user_id": w.user_id, "auth_method": "oidc:google"})).await,
        "sessions.get" => w.call(cap, method, json!({"node_id": "n1"})).await,
        "users.authenticate" => w.call(cap, method, json!({"username": "olga", "password": "pw-c7"})).await,
        "users.find" => w.call(cap, method, json!({"mesh": "local", "username": "olga"})).await,
        "users.get" => w.call(cap, method, json!({"user": {"mesh": "local", "id": w.user_id}})).await,
        "audit.append" => w.call(cap, method, json!({"action": "c7.check", "target": "n1", "outcome": "success", "detail": {"k": 1}})).await,
        "capabilities.list" => w.call(cap, method, json!({})).await,
        "capabilities.get" => w.call(cap, method, json!({"id": "grid"})).await,
        "resources.get_owner" => w.call(cap, method, json!({"resource": {"type": "service", "id": "svc-c7"}})).await,
        "extensions.unregister" => {
            let r = w.call(cap, "extensions.register", json!({"point": "status.section", "method": "x.y"})).await.unwrap();
            w.call(cap, method, json!({"registration_id": r["registration_id"]})).await
        }
        other => panic!("no valid path for {other}"),
    }
}

/// Arguments that violate the request schema.
fn invalid_args(method: &str) -> Value {
    match method {
        "nodes.get" | "sessions.get" => json!({"node_id": ".."}),
        "settings.get" => json!({"key": "Not A Key"}),
        "focus.activate" => json!({"node_id": "n1", "scenario_id": ""}),
        _ => json!({"c7_unknown_member": true}),
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn c7_core_contract_conformance() {
    let _ = tracing_subscriber::fmt().with_env_filter(std::env::var("RUST_LOG").unwrap_or_else(|_| "warn".into())).with_test_writer().try_init();
    let w = world().await;
    let mut report = Map::new();
    let mut failures: Vec<String> = Vec::new();

    // ── 1. Every required method, every lister ────────────────────────────
    let required: BTreeSet<String> = w.requires.values().flatten().cloned().collect();
    assert_eq!(required.len(), 36, "the 25 manifests require 36 core methods: {required:?}");
    let mut matrix = Map::new();
    for method in &required {
        let op = contract::operation(method).unwrap_or_else(|| panic!("{method} is not a contract operation"));
        let mut rows = Map::new();
        for cap in w.listers(method) {
            let r = valid_path(&w, method, &cap).await;
            let allowed = op.callers.allows(&cap);
            let verdict = match (&r, allowed) {
                (Ok(v), true) => match valid(method, v) {
                    Ok(()) => "ok".to_string(),
                    Err(e) => {
                        failures.push(format!("{cap} {method}: answer not schema-valid: {e}: {v}"));
                        "schema-invalid".into()
                    }
                },
                (Err(Fault::Denied), false) => "denied (outside the allow-list)".into(),
                (Err(f), true) => match tolerated(method, &cap, &w) {
                    Some((t, why)) if t == *f => format!("{} ({why})", ozma_capability::fault::fault_name(*f)),
                    _ => {
                        failures.push(format!("{cap} {method}: {f:?}"));
                        format!("unexpected {}", ozma_capability::fault::fault_name(*f))
                    }
                },
                (other, false) => {
                    failures.push(format!("{cap} {method}: outside the allow-list but {other:?}"));
                    "not denied".into()
                }
            };
            rows.insert(cap.clone(), json!(verdict));
        }
        // A capability that does not list the method: denied by the host.
        if let Some(non) = w.requires.iter().find(|(c, m)| !m.contains(method) && !c.starts_with("c7")).map(|(c, _)| c.clone()) {
            let r = w.call(&non, method, json!({})).await;
            if r != Err(Fault::Denied) {
                failures.push(format!("{non} (does not require it) {method}: {r:?}"));
            }
            rows.insert(format!("{non} (not in requires)"), json!(if r == Err(Fault::Denied) { "denied by the host" } else { "NOT denied" }));
        }
        // The intruder requires every method: the core's allow-list decides.
        let r = w.call(INTRUDER, method, invalid_args(method)).await;
        let want_denied = !matches!(op.callers, Callers::Any);
        let ok = if want_denied { r == Err(Fault::Denied) } else { r == Err(Fault::InvalidRequest) };
        if !ok {
            failures.push(format!("{INTRUDER} {method}: {r:?} (allow-list: {want_denied})"));
        }
        rows.insert(INTRUDER.into(), json!(if want_denied { "denied by the core (A4-GRANT)" } else { "admitted; schema-invalid args are invalid_request" }));
        // Schema-invalid arguments from an allowed lister.
        if let Some(cap) = w.listers(method).into_iter().find(|c| op.callers.allows(c)) {
            let r = w.call(&cap, method, invalid_args(method)).await;
            let ok = r == Err(Fault::InvalidRequest) || (matches!(op.callers, Callers::AdminOnBehalf(_)) && r == Err(Fault::Denied));
            if !ok {
                failures.push(format!("{cap} {method} with invalid args: {r:?}"));
            }
        }
        matrix.insert(method.clone(), Value::Object(rows));
    }
    report.insert("matrix".into(), Value::Object(matrix));

    // Methods no manifest lists, through the intruder (callers: any).
    for method in ["audit.append", "capabilities.list", "capabilities.get", "resources.get_owner", "extensions.unregister"] {
        if method == "extensions.unregister" {
            // The intruder provides a contract; its registration is its own.
        }
        let r = valid_path(&w, method, INTRUDER).await;
        match &r {
            Ok(v) => {
                if let Err(e) = valid(method, v) {
                    failures.push(format!("{INTRUDER} {method}: {e}: {v}"));
                }
            }
            Err(f) => failures.push(format!("{INTRUDER} {method}: {f:?}")),
        }
    }
    let caps = w.call(INTRUDER, "capabilities.list", json!({})).await.unwrap();
    assert_eq!(caps["capabilities"].as_array().unwrap().len(), 26, "25 stubs and the intruder");

    // ── 2. Documented faults ──────────────────────────────────────────────
    let mut faults = Vec::new();
    let mut extra: Vec<String> = Vec::new();
    let mut expect = |label: &str, r: Result<Value, Fault>, want: Fault| {
        let ok = r.as_ref().err() == Some(&want);
        faults.push(json!({"case": label, "fault": ozma_capability::fault::fault_name(want), "ok": ok, "got": format!("{r:?}")}));
    };
    expect("nodes.get by a capability that does not require it", w.call("grid", "nodes.get", json!({"node_id": "n1"})).await, Fault::Denied);
    expect("nodes.get unknown node", w.call("audio", "nodes.get", json!({"node_id": "nope"})).await, Fault::NotFound);
    expect("users.get other mesh", w.call("media", "users.get", json!({"user": {"mesh": "other", "id": w.user_id}})).await, Fault::NotFound);
    expect("users.authenticate wrong password", w.call("media", "users.authenticate", json!({"username": "olga", "password": "x"})).await, Fault::Denied);
    expect("users.authenticate identity-services (minor 5)", w.call("identity-services", "users.authenticate", json!({"username": "olga", "password": "pw-c7"})).await, Fault::Denied);
    expect("settings.get outside the namespace", w.call("audio", "settings.get", json!({"key": "grid.c7"})).await, Fault::Denied);
    expect("settings.get unset", w.call("audio", "settings.get", json!({"key": "audio.unset"})).await, Fault::NotFound);
    expect("settings.set outside the namespace", w.call(INTRUDER, "settings.set", json!({"key": "audio.c7", "value": 1})).await, Fault::Denied);
    w.call("screens", "settings.set", json!({"key": "screens.cas", "value": 1, "expected_revision": 0})).await.unwrap();
    expect("settings.set stale revision", w.call("screens", "settings.set", json!({"key": "screens.cas", "value": 2, "expected_revision": 0})).await, Fault::Conflict);
    let r = w.on_behalf("screens", &[Scope::Read], vec![("settings.set", json!({"key": "screens.cas", "value": 3}))]).await;
    expect("settings.set on behalf of a read-scoped user", r.into_iter().next().unwrap(), Fault::Denied);
    let r = w.on_behalf("screens", &[Scope::Write], vec![("settings.set", json!({"key": "screens.cas", "value": 3}))]).await;
    if r[0].is_err() {
        extra.push(format!("settings.set on behalf of write: {:?}", r[0]));
    }
    expect("focus.activate unknown node", w.call("automation", "focus.activate", json!({"node_id": "nope"})).await, Fault::NotFound);
    expect("sessions.get unknown node", w.call("input", "sessions.get", json!({"node_id": "nope"})).await, Fault::NotFound);
    expect("sessions.create unknown user", w.call("identity-services", "sessions.create", json!({"user_id": "nobody", "auth_method": "oidc:x"})).await, Fault::NotFound);
    expect("sessions.create auth_method password", w.call("identity-services", "sessions.create", json!({"user_id": w.user_id, "auth_method": "password"})).await, Fault::Denied);
    expect("nodes.http unknown node", w.call("audio", "nodes.http", json!({"node_id": "nope", "method": "GET", "path": "/"})).await, Fault::NotFound);
    expect("nodes.http undeclared stream port", w.call("audio", "nodes.http", json!({"node_id": "n1", "method": "GET", "path": "/", "port": "stream"})).await, Fault::Unavailable);
    expect("nodes.http credential header", w.call("audio", "nodes.http", json!({"node_id": "n1", "method": "GET", "path": "/", "headers": [["Authorization", "x"]]})).await, Fault::InvalidRequest);
    expect("nodes.http body over 32 KiB", w.call("audio", "nodes.http", json!({"node_id": "n1", "method": "GET", "path": "/big"})).await, Fault::ResourceExhausted);
    expect("nodes.update_audio_ports no member", w.call("audio", "nodes.update_audio_ports", json!({"node_id": "n1"})).await, Fault::InvalidRequest);
    expect("nodes.update_display_outputs unknown node", w.call("nodes-proxy", "nodes.update_display_outputs", json!({"node_id": "nope", "display_outputs": []})).await, Fault::NotFound);
    expect("nodes.credential.open unknown node", w.call("video-streams", "nodes.credential.open", json!({"node_id": "nope", "methods": ["GET"], "path_prefix": "/", "ttl_ms": 1000, "purpose": "x"})).await, Fault::NotFound);
    expect("nodes.credential.open ttl out of bounds", w.call("video-streams", "nodes.credential.open", json!({"node_id": "n1", "methods": ["GET"], "path_prefix": "/", "ttl_ms": 10, "purpose": "x"})).await, Fault::InvalidRequest);
    expect("nodes.credential.open for a request not in flight", w.call("video-streams", "nodes.credential.open", json!({"node_id": "n1", "methods": ["GET"], "path_prefix": "/", "ttl_ms": 1000, "purpose": "x", "for_request": "r-not-in-flight"})).await, Fault::Denied);
    let foreign = w.call("video-streams", "nodes.credential.open", json!({"node_id": "n1", "methods": ["GET"], "path_prefix": "/", "ttl_ms": 5000, "purpose": "x"})).await.unwrap();
    let r = w.call("remote-access", "nodes.credential.revoke", json!({"handle": foreign["handle"]})).await.unwrap();
    if r["revoked"] != false {
        extra.push("a foreign handle was revoked".to_string());
    }
    expect("resources.set_owner of another provider", w.call(INTRUDER, "resources.set_owner", json!({"resource": {"type": "service", "id": "svc-c7"},
        "owner": {"kind": "user", "ref": {"mesh": "local", "id": "x"}}})).await, Fault::Conflict);
    expect("extensions.register auth.browser_session (removed at minor 5)", w.call("automation", "extensions.register", json!({"point": "auth.browser_session", "method": "idp.validate_session"})).await, Fault::InvalidRequest);
    expect("extensions.register a second single contributor", w.call(INTRUDER, "extensions.register", json!({"point": "edge.host_route", "method": "x.y"})).await, Fault::Conflict);
    expect("identity.sign oidc claims with scopes", {
        let h = w.call("identity-services", "secrets.open", json!({"key": "jwt", "operations": ["sign"]})).await.unwrap();
        let claims = json!({"iss": ISSUER, "sub": "s", "aud": "a", "iat": 1, "exp": 2, "scopes": ["admin"]});
        w.call("identity-services", "identity.sign", json!({"handle": h["handle"], "domain": "oidc-id-token-v1", "claims_b64": B64.encode(claims.to_string())})).await
    }, Fault::Denied);
    expect("identity.sign oidc with a foreign issuer", {
        let h = w.call("identity-services", "secrets.open", json!({"key": "jwt", "operations": ["sign"]})).await.unwrap();
        let claims = json!({"iss": "https://evil", "sub": "s", "aud": "a", "iat": 1, "exp": 2});
        w.call("identity-services", "identity.sign", json!({"handle": h["handle"], "domain": "oidc-id-token-v1", "claims_b64": B64.encode(claims.to_string())})).await
    }, Fault::Denied);
    expect("secrets.open jwt outside its allow-list", w.call("mesh-connect", "secrets.open", json!({"key": "jwt", "operations": ["sign"]})).await, Fault::Denied);
    expect("keys.backup_blob.export without on_behalf_of", w.call("mesh-connect", "keys.backup_blob.export", json!({})).await, Fault::Denied);
    let r = w.on_behalf("mesh-connect", &[Scope::Write], vec![("keys.backup_blob.export", json!({}))]).await;
    expect("keys.backup_blob.export on behalf of write", r.into_iter().next().unwrap(), Fault::Denied);
    let r = w.on_behalf("mesh-connect", &[Scope::Admin], vec![("keys.backup_blob.import", json!({"blob_b64": B64.encode("{\"controller_id\": \"other\"}")}))]).await;
    expect("keys.backup_blob.import of a foreign blob", r.into_iter().next().unwrap(), Fault::InvalidRequest);
    for f in &faults {
        if f["ok"] != true {
            failures.push(format!("{}: want {}, got {}", f["case"], f["fault"], f["got"]));
        }
    }
    failures.extend(extra);
    report.insert("faults".into(), json!(faults));

    // ── 3. Deadlines (A4.5): nodes.http ends with the caller's timeout ────
    let t0 = Instant::now();
    let r = w.call_timeout("audio", "nodes.http", json!({"node_id": "n1", "method": "GET", "path": "/stall"}), 400).await;
    let took = t0.elapsed();
    if r.is_ok() || took > Duration::from_millis(1500) {
        failures.push(format!("nodes.http past its deadline: {r:?} after {took:?}"));
    }
    report.insert("deadline".into(), json!({"timeout_ms": 400, "answered_after_ms": took.as_millis() as u64, "outcome": format!("{:?}", r.err())}));

    // ── 4. Streamed nodes.http (service level: the Rust SDK client has no streamed-call API) ──
    let call = |args: Value| CoreCall {
        caller: ozma_capability::context::Caller { capability: "audio".into(), generation: w.host.active_generation("audio").unwrap() },
        contract: CORE.into(),
        major: 1,
        method: "nodes.http".into(),
        args: args.as_object().unwrap().clone(),
        delegated: None,
        timeout_ms: 5000,
    };
    match w.core.call_streamed(call(json!({"node_id": "n1", "method": "GET", "path": "/big"})), None, true).await {
        Ok(CoreReply::Streamed { result, mut body }) => {
            assert!(valid("nodes.http", &result).is_ok(), "{result}");
            let mut n = 0;
            while let Some(c) = body.recv().await {
                match c {
                    Chunk::Data(b) => n += b.len(),
                    Chunk::Close(None) => break,
                    other => panic!("{other:?}"),
                }
            }
            assert_eq!(n, 100_000, "the whole node body streamed");
            report.insert("streamed_response_bytes".into(), json!(n));
        }
        other => failures.push(format!("streamed nodes.http: {:?}", other.err())),
    }
    let (tx, body) = ozma_capability::session::ChunkStream::channel(8);
    tokio::spawn(async move {
        for _ in 0..4 {
            let _ = tx.send((Chunk::Data(Bytes::from(vec![b'y'; 20_000])), ozma_capability::session::Ack::new(|| {}))).await;
        }
        let _ = tx.send((Chunk::Close(None), ozma_capability::session::Ack::new(|| {}))).await;
    });
    match w.core.call_streamed(call(json!({"node_id": "n1", "method": "PUT", "path": "/upload", "content_length": 80_000})), Some(body), false).await {
        Ok(CoreReply::Value(v)) => {
            let echo: Value = serde_json::from_slice(&B64.decode(v["body_b64"].as_str().unwrap()).unwrap()).unwrap();
            assert_eq!(echo["body_len"], 80_000, "streamed request body reached the node");
        }
        other => failures.push(format!("streamed request body: {:?}", other.err())),
    }

    // ── 5. Node gateway and edge forward ─────────────────────────────────
    w.node_log.lock().unwrap().seen.clear();
    let h = w.call("video-streams", "nodes.credential.open", json!({"node_id": "n1", "methods": ["GET"], "path_prefix": "/display", "ttl_ms": 30_000, "purpose": "snapshot"})).await.unwrap();
    let url = format!("{}/display/snapshot?q=1", h["gateway_url"].as_str().unwrap());
    let http = reqwest::Client::new();
    let resp = http.get(&url).send().await.unwrap();
    assert_eq!(resp.status(), 200);
    let seen = w.node_log.lock().unwrap().seen.clone();
    assert_eq!(seen.last().map(|s| (s.1.as_str(), s.2.as_deref())), Some(("/display/snapshot?q=1", Some(&*format!("Bearer {NODE_TOKEN}")))));
    let outside = http.get(format!("{}/other", h["gateway_url"].as_str().unwrap())).send().await.unwrap();
    let post = http.post(&url).send().await.unwrap();
    w.call("video-streams", "nodes.credential.revoke", json!({"handle": h["handle"]})).await.unwrap();
    let after = http.get(&url).send().await.unwrap();
    assert_eq!((outside.status().as_u16(), post.status().as_u16(), after.status().as_u16()), (403, 403, 403));
    // Edge forward: remote-access answers with ozma-node-forward.
    *w.stubs["remote-access"].plan.lock().unwrap() = Some(HttpPlan::Forward { node_id: "n1".into(), path: "/display/frame".into() });
    let out = w.host.http(get("/c7/remote-access", user(&[Scope::Read]))).await;
    let forwarded = match out {
        HttpOutcome::Response { status, body: ReplyBody::Stream(mut s), .. } => {
            let mut buf = Vec::new();
            while let Some(Chunk::Data(b)) = s.recv().await {
                buf.extend_from_slice(&b);
            }
            (status, serde_json::from_slice::<Value>(&buf).unwrap_or(Value::Null))
        }
        other => panic!("edge forward: {other:?}"),
    };
    assert_eq!(forwarded.0, 200);
    assert_eq!(forwarded.1["target"], "/display/frame", "the node's answer reached the client");
    *w.stubs["remote-access"].plan.lock().unwrap() = Some(HttpPlan::Forward { node_id: "n1".into(), path: "/display/forbidden".into() });
    let out = w.host.http(get("/c7/remote-access", user(&[Scope::Read]))).await;
    // A4.5 through B1.2's NodeForwarder (INT-2): a node 403 is 502
    // `node_credential_rejected`, never relayed.
    match &out {
        HttpOutcome::Response { status: 502, body: ReplyBody::Bytes(b), .. } => {
            let v: Value = serde_json::from_slice(b).unwrap();
            assert_eq!(v["detail"]["code"], "node_credential_rejected", "{v}");
        }
        other => panic!("node 403: never relayed: {other:?}"),
    }
    // Outside the handle's prefix: the core refuses the handle, the edge
    // answers 502 `Node unreachable` and the node sees nothing.
    let before = w.node_log.lock().unwrap().seen.len();
    *w.stubs["remote-access"].plan.lock().unwrap() = Some(HttpPlan::Forward { node_id: "n1".into(), path: "/other".into() });
    let out = w.host.http(get("/c7/remote-access", user(&[Scope::Read]))).await;
    assert!(matches!(out, HttpOutcome::Response { status: 502, .. }), "outside the prefix: {out:?}");
    assert_eq!(w.node_log.lock().unwrap().seen.len(), before, "a refused handle reaches no node");
    *w.stubs["remote-access"].plan.lock().unwrap() = None;
    report.insert("gateway".into(), json!({"bearer_injected": true, "outside_prefix": 403, "wrong_method": 403, "after_revoke": 403, "edge_forward_status": forwarded.0}));

    // ── 6. Extension callbacks through the host ───────────────────────────
    let contributor = ozma_controller::core_ext::ExtensionContributor(w.core.extensions.clone());
    use ozma_controller_core::nodes::RegistrationContributor;
    let ctx = ozma_controller_core::nodes::RegistrationContext {
        node_id: "n1".into(),
        mesh_node_id: "n1".into(),
        mesh_ca_csr: None,
        mesh_enrollment_token: None,
    };
    let merged = contributor.contribute(&ctx).await.unwrap();
    assert_eq!(merged["turn_credentials"]["username"], "u");
    let sections = w.core.extensions.status_sections().await;
    assert_eq!(sections["automation"]["workflows"], json!(["w1"]));
    let claims = w.core.extensions.host_claims();
    assert_eq!(claims.len(), 1, "only the claim local policy allows: {claims:?}");
    assert_eq!(w.core.extensions.claim_for("APP.svc.example:443").map(|c| c.mode), Some("redirect".into()));
    w.call("mesh-connect", "extensions.register", json!({"point": "session.node_trust", "method": "pairing.node_trust"})).await.unwrap();
    w.call("mesh-connect", "extensions.register", json!({"point": "sharing.peers", "method": "peers.list"})).await.unwrap();
    assert!(w.core.extensions.node_trust("n1").await.is_some());
    assert_eq!(w.core.extensions.peers().await.len(), 1);
    // A slow section is `{"available": false}` and does not hold the others.
    w.call(INTRUDER, "extensions.register", json!({"point": "status.section", "method": "slow.section", "timeout_ms": 200})).await.unwrap();
    let t0 = Instant::now();
    let sections = w.core.extensions.status_sections().await;
    assert!(t0.elapsed() < Duration::from_millis(1500));
    assert_eq!(sections[INTRUDER], json!({"available": false}));
    let cb = w.stubs["mesh-connect"].callbacks.lock().unwrap().clone();
    report.insert("extensions".into(), json!({"registration_response_keys": merged.keys().collect::<Vec<_>>(),
        "status_sections": sections.keys().collect::<Vec<_>>(), "host_claims": claims.len(), "mesh_connect_callbacks": cb.len()}));

    // ── 7. Fan-out of core topics ─────────────────────────────────────────
    let api = ozma_controller_auth::api::router(ozma_controller_auth::api::ApiState {
        auth: w.setup.auth.clone(),
        events: Arc::new(ozma_controller::core_auth::HostEvents(w.host.clone())),
    });
    use tower::ServiceExt;
    let req = axum::http::Request::post("/api/v1/users")
        .header("content-type", "application/json")
        .body(axum::body::Body::from(json!({"username": "c7-new", "password": "p", "email": "n@c7.example"}).to_string()))
        .unwrap();
    let resp = api.oneshot(req).await.unwrap();
    assert!(resp.status().is_success(), "{}", resp.status());
    let created: Value = {
        let bytes = axum::body::to_bytes(resp.into_body(), 1 << 20).await.unwrap();
        serde_json::from_slice(&bytes).unwrap()
    };
    let user_id = created["id"].as_str().expect("created user id").to_string();
    let created_topic = "org.ozma.controller.core.user.created";
    tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            let delivered = w.stubs.values().all(|stub| {
                stub.events
                    .lock()
                    .unwrap()
                    .iter()
                    .any(|(topic, _)| topic == created_topic)
            });
            if delivered {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("user-created event reaches every capability subscriber");
    let created_subscribers: Vec<&String> = w
        .stubs
        .iter()
        .filter(|(_, stub)| {
            stub.events
                .lock()
                .unwrap()
                .iter()
                .any(|(topic, _)| topic == created_topic)
        })
        .map(|(capability, _)| capability)
        .collect();
    assert_eq!(created_subscribers.len(), w.stubs.len());
    let created_events: Vec<Value> = w.stubs["grid"]
        .events
        .lock()
        .unwrap()
        .iter()
        .filter(|(topic, _)| topic == created_topic)
        .map(|(_, data)| data.clone())
        .collect();
    assert_eq!(created_events.len(), 1);
    assert_eq!(
        contract::schema().check(&format!("event.{created_topic}"), &created_events[0]),
        Some(Ok(())),
        "{created_topic}: {}",
        created_events[0]
    );
    assert_eq!(created_events[0]["user"]["id"], user_id);

    let api = ozma_controller_auth::api::router(ozma_controller_auth::api::ApiState {
        auth: w.setup.auth.clone(),
        events: Arc::new(ozma_controller::core_auth::HostEvents(w.host.clone())),
        ice_servers: Vec::new(),
        supervisor_status_url: String::new(),
        supervisor_status_token: String::new(),
        audit_dir: std::path::PathBuf::new(),
    });
    let admin = w.setup.auth.issue(
        &w.user_id,
        ozma_controller_auth::scopes::Role::Owner.scopes(),
    );
    let absent_user_delete = api
        .clone()
        .oneshot(
            axum::http::Request::delete("/api/v1/users/no-such-user")
                .body(axum::body::Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(absent_user_delete.status(), axum::http::StatusCode::NOT_FOUND);
    assert!(w
        .setup
        .auth
        .users
        .get(&user_id)
        .is_some(), "absent-target delete leaves the existing user intact");
    assert!(w.stubs.values().all(|stub| {
        !stub.events
            .lock()
            .unwrap()
            .iter()
            .any(|(topic, _)| topic == "org.ozma.controller.core.user.deleted")
    }), "absent-target delete publishes no user-deleted event");
    let req = axum::http::Request::delete(format!("/api/v1/users/{user_id}"))
        .header("authorization", format!("Bearer {admin}"))
        .body(axum::body::Body::empty())
        .unwrap();
    let resp = api.oneshot(req).await.unwrap();
    assert!(resp.status().is_success(), "{}", resp.status());
    let deleted_topic = "org.ozma.controller.core.user.deleted";
    tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            let delivered = w.stubs.values().all(|stub| {
                stub.events
                    .lock()
                    .unwrap()
                    .iter()
                    .any(|(topic, _)| topic == deleted_topic)
            });
            if delivered {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("user-deleted event reaches every capability subscriber");
    let mut fanout = Map::new();
    for topic in [
        "settings.changed",
        "resource.owner_changed",
        "node.updated",
        "node.registered",
        "node.removed",
        "focus.changed",
        "user.created",
    ] {
        let full = format!("org.ozma.controller.core.{topic}");
        let got: Vec<&String> = w.stubs.iter().filter(|(_, s)| s.events.lock().unwrap().iter().any(|(t, _)| *t == full)).map(|(c, _)| c).collect();
        if got.len() != w.stubs.len() {
            failures.push(format!("{full}: delivered to {} of {} subscribers", got.len(), w.stubs.len()));
        }
        // Each event body matches its schema.
        for (t, d) in w.stubs["grid"].events.lock().unwrap().iter().filter(|(t, _)| *t == full) {
            if let Some(Err(e)) = contract::schema().check(&format!("event.{t}"), d) {
                failures.push(format!("{t} body: {e}: {d}"));
            }
        }
        fanout.insert(full, json!(got.len()));
    }
    let deleted_topic = "org.ozma.controller.core.user.deleted";
    let deleted_subscribers: Vec<&String> = w
        .stubs
        .iter()
        .filter(|(_, stub)| {
            stub.events
                .lock()
                .unwrap()
                .iter()
                .any(|(topic, _)| topic == deleted_topic)
        })
        .map(|(capability, _)| capability)
        .collect();
    assert_eq!(deleted_subscribers.len(), w.stubs.len());
    assert_eq!(
        w.stubs["grid"]
            .events
            .lock()
            .unwrap()
            .iter()
            .filter(|(topic, _)| topic == deleted_topic)
            .count(),
        1,
        "the deleted-user event is delivered once per subscriber"
    );
    for (topic, data) in w.stubs["grid"]
        .events
        .lock()
        .unwrap()
        .iter()
        .filter(|(topic, _)| topic == deleted_topic)
    {
        assert_eq!(
            contract::schema().check(&format!("event.{topic}"), data),
            Some(Ok(())),
            "{topic}: {data}"
        );
        assert_eq!(data["user_id"], user_id);
    }
    let changed: Vec<Value> = w.stubs["grid"]
        .events
        .lock()
        .unwrap()
        .iter()
        .filter(|(t, _)| t.ends_with("settings.changed"))
        .map(|(_, d)| d.clone())
        .collect();
    assert!(
        changed.iter().all(|d| d.get("value").is_none()),
        "settings.changed never carries the value"
    );
    report.insert("fanout_subscribers".into(), Value::Object(fanout));

    // ── 8. Generation end drops what the caller held ──────────────────────
    let h = w.call("rpa-vision", "nodes.credential.open", json!({"node_id": "n1", "methods": ["GET"], "path_prefix": "/", "ttl_ms": 60_000, "purpose": "x"})).await.unwrap();
    w.host.unload("rpa-vision").await.unwrap();
    w.core.sweep();
    let resp = http.get(format!("{}/x", h["gateway_url"].as_str().unwrap())).send().await.unwrap();
    assert_eq!(resp.status(), 403, "an unloaded generation's handle is revoked");

    // ── Report ────────────────────────────────────────────────────────────
    report.insert("failures".into(), json!(failures));
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("c7");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("conformance.json"), serde_json::to_vec_pretty(&Value::Object(report)).unwrap()).unwrap();
    eprintln!("C7 conformance report: {}", dir.join("conformance.json").display());
    assert!(failures.is_empty(), "{failures:#?}");
}
