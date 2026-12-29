// SPDX-License-Identifier: AGPL-3.0-only
//! Node registry and route tests: Python parity on the ozma-node wire and the
//! D1, D2, D4, D7, D8, D9 and D10 fixes.
//!
//! Fixtures: `tests/fixtures/core.json` is a copy of
//! `capabilities/core/core.json` (K-core.2, sha256 444f352b…69d4) and
//! `tests/fixtures/node_wire.json` of the C0 `scenarios/_node_wire.json`.

use std::net::SocketAddr;
use std::sync::Arc;

use async_trait::async_trait;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use ozma_capability::manifest::TopicRef;
use ozma_capability::set::CoreDescriptor;
use ozma_controller_core::focus::{FocusOwner, NoRouting};
use ozma_controller_core::nodes::events::{self, PUBLISHED_TOPICS};
use ozma_controller_core::nodes::http::ROUTES;
use ozma_controller_core::nodes::*;
use serde_json::{json, Value};
use tower::ServiceExt;

fn wire(name: &str) -> Value {
    let v: Value = serde_json::from_str(include_str!("fixtures/node_wire.json")).unwrap();
    v["bodies"][name].clone()
}

fn core_json() -> Value {
    serde_json::from_str(include_str!("fixtures/core.json")).unwrap()
}

struct NoNode;

#[async_trait]
impl NodeHttp for NoNode {
    async fn send(&self, _req: NodeHttpRequest) -> Result<NodeHttpResponse, NodeHttpError> {
        Err(NodeHttpError("no node in tests".into()))
    }
}

struct Fixture {
    registry: Arc<NodeRegistry>,
    events: Arc<RecordingSink>,
    app: axum::Router,
}

const ADMIN: &str = "admin-token";
const WRITER: &str = "writer-token";
const READER: &str = "reader-token";

fn fixture_with(auth: bool, file: Option<StateFile>, fallback: FallbackToken) -> Fixture {
    let events = Arc::new(RecordingSink::default());
    let registry = Arc::new(
        NodeRegistry::open(RegistryConfig { auth_enabled: auth, fallback }, events.clone(), file).unwrap(),
    );
    let authn: Arc<dyn Authenticator> = if auth {
        Arc::new(
            StaticTokens::new()
                .with(ADMIN, "", vec![Scope::Read, Scope::Write, Scope::Admin])
                .with(WRITER, "u-writer", vec![Scope::Read, Scope::Write])
                .with(READER, "u-reader", vec![Scope::Read]),
        )
    } else {
        Arc::new(AuthDisabled)
    };
    let app = router(NodesHttp::new(registry.clone(), authn, Arc::new(NoNode)));
    Fixture { registry, events, app }
}

fn fixture(auth: bool) -> Fixture {
    fixture_with(auth, None, FallbackToken::Disabled)
}

async fn call(app: &axum::Router, method: &str, path: &str, bearer: Option<&str>, body: Option<Value>) -> (StatusCode, Value) {
    let mut req = Request::builder().method(method).uri(path);
    if let Some(b) = bearer {
        req = req.header("authorization", format!("Bearer {b}"));
    }
    let body = body.map(|b| Body::from(b.to_string())).unwrap_or_else(Body::empty);
    let mut req = req.header("content-type", "application/json").body(body).unwrap();
    req.extensions_mut().insert(axum::extract::ConnectInfo(SocketAddr::from(([127, 0, 0, 1], 5000))));
    let resp = app.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
}

const HW: &str = "/api/v1/nodes/hw-1._ozma._udp.local.";

fn without(mut v: Value, key: &str) -> Value {
    v.as_object_mut().unwrap().remove(key);
    v
}

#[test]
fn router_serves_exactly_the_core_nodes_and_tokens_routes() {
    let core = core_json();
    let mut want: Vec<(String, String)> = Vec::new();
    for r in core["reserved_routes"].as_array().unwrap() {
        let id = r["id"].as_str().unwrap();
        // C0 route_category: nodes.* and nodes.node_id.token*, minus focus.
        if (id == "nodes" || id.starts_with("nodes.")) && id != "nodes.node_id.activate" {
            for m in r["methods"].as_array().unwrap() {
                want.push((m.as_str().unwrap().into(), r["path"].as_str().unwrap().into()));
            }
        }
    }
    let mut have: Vec<(String, String)> = ROUTES.iter().map(|(m, p, _)| (m.to_string(), p.to_string())).collect();
    want.sort();
    have.sort();
    assert_eq!(have, want);
    // Scopes match the core route table.
    for (m, p, scope) in ROUTES {
        let r = core["routes"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["path"] == *p && r["methods"].as_array().unwrap().iter().any(|x| x == m))
            .unwrap_or_else(|| panic!("{m} {p} missing from core routes"));
        match scope {
            None => assert_eq!(r["auth"], "none", "{m} {p}"),
            Some(s) => assert_eq!(r["scope"], s.as_str(), "{m} {p}"),
        }
    }
}

#[test]
fn published_topics_are_core_topics() {
    let core = core_json();
    let topics: Vec<&str> = core["topics"].as_array().unwrap().iter().map(|t| t["topic"].as_str().unwrap()).collect();
    for t in PUBLISHED_TOPICS {
        assert!(topics.contains(t), "{t} not in core.json topics");
    }
}

#[tokio::test]
async fn events_reach_host_bus_subscribers() {
    // CoreDescriptor takes only the A4 `core` object keys; core.json also
    // carries `$comment`, the inventory hash, `routes` and extension points.
    let full = core_json();
    let a4: serde_json::Map<String, Value> = ["contract", "contracts", "topics", "reserved_routes"]
        .iter()
        .map(|k| (k.to_string(), full[*k].clone()))
        .collect();
    let core = CoreDescriptor::from_value(&Value::Object(a4)).unwrap();
    let host = ozma_capability::Host::new(
        ozma_capability::HostConfig::new(core),
        ozma_capability::signing::ManifestVerifier::default_policy(&[]).unwrap(),
        Arc::new(ozma_capability::host::NoCoreService),
    );
    let mut a = host.subscribe_local(TopicRef { topic: events::NODE_REGISTERED.into(), major: 1 }, 8);
    let mut b = host.subscribe_local(TopicRef { topic: events::NODE_REGISTERED.into(), major: 1 }, 8);
    let registry = NodeRegistry::in_memory(RegistryConfig::default(), Arc::new(host.clone()));
    let reg = RegisterRequest::from_json(&wire("hardware")).unwrap().to_registration().unwrap();
    registry.register(reg, None).unwrap();
    for rx in [&mut a, &mut b] {
        let ev = rx.recv().await.unwrap();
        assert_eq!(ev.topic, events::NODE_REGISTERED);
        assert_eq!(ev.data["new"], true);
        assert_eq!(ev.data["node"]["stream_port"], 7382);
        assert!(!ev.data.contains_key("api_token"));
    }
}

#[tokio::test]
async fn open_registration_matches_python_and_adopts_the_node_token() {
    let f = fixture(false);
    let (s, body) = call(&f.app, "POST", "/api/v1/nodes/register", None, Some(wire("hardware"))).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(body["ok"], true);
    assert!(body.get("node_enrollment_token_required").is_none());
    let node = &body["node"];
    assert_eq!(node["stream_url"], "http://192.0.2.10:7382/stream/stream.m3u8");
    assert!(node.get("stream_port").is_none(), "legacy body folds stream_port into stream_url");
    assert!(!body.to_string().contains("replay-hw-node-token-1"), "tokens never appear in responses");
    let (_, meta) = call(&f.app, "GET", &format!("{HW}/token"), None, None).await;
    assert_eq!(meta["source"], "registration");
    let (_, list) = call(&f.app, "GET", "/api/v1/nodes", None, None).await;
    assert_eq!(list["nodes"][0]["hid_active"], false);
    assert_eq!(list["nodes"][0]["displays"], json!([]));
    assert_eq!(list["nodes"][0]["stream_url"], "/api/v1/streams/hw-1._ozma._udp.local./hls/stream.m3u8");
    let (_, detail) = call(&f.app, "GET", HW, None, None).await;
    assert_eq!(detail["stream_url"], list["nodes"][0]["stream_url"]);
    assert!(!list.to_string().contains("http://192.0.2.10:7382/stream"));
    assert_eq!(f.events.topics(), vec![events::NODE_TOKEN_CHANGED, events::NODE_REGISTERED]);
}

#[tokio::test]
async fn auth_registration_issues_enrollment_token_once() {
    let f = fixture(true);
    let (_, body) = call(&f.app, "POST", "/api/v1/nodes/register", None, Some(without(wire("hardware"), "api_token"))).await;
    let token = body["node_enrollment_token"].as_str().unwrap().to_string();
    assert_eq!(body["node_enrollment_token_returned_once"], true);
    assert_eq!(f.registry.node_bearer_identity(&token), Some(NodeBearer::Node("hw-1._ozma._udp.local.".into())));
    let (_, again) = call(&f.app, "POST", "/api/v1/nodes/register", None, Some(without(wire("hardware"), "api_token"))).await;
    assert!(again.get("node_enrollment_token").is_none());
    assert_eq!(again["node_enrollment_token_required"], true);
}

#[tokio::test]
async fn d1_tombstone_holds_until_an_admin_rotates() {
    let f = fixture(true);
    call(&f.app, "POST", "/api/v1/nodes/register", None, Some(without(wire("hardware"), "api_token"))).await;
    let (s, _) = call(&f.app, "DELETE", &format!("{HW}/token"), Some(ADMIN), None).await;
    assert_eq!(s, StatusCode::OK);
    let (_, body) = call(&f.app, "POST", "/api/v1/nodes/register", None, Some(without(wire("hardware"), "api_token"))).await;
    assert!(body.get("node_enrollment_token").is_none(), "D1: no token minted after revoke");
    let (_, meta) = call(&f.app, "GET", &format!("{HW}/token"), Some(READER), None).await;
    assert_eq!(meta["revoked"], true);
    let (s, e) = call(&f.app, "PUT", &format!("{HW}/token"), Some(WRITER), Some(json!({}))).await;
    assert_eq!((s, e["detail"]["code"].clone()), (StatusCode::FORBIDDEN, json!("admin_required")));
    let (s, r) = call(&f.app, "PUT", &format!("{HW}/token"), Some(ADMIN), Some(json!({}))).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(r["revoked"], false);
    assert!(f.registry.node_bearer_identity(r["token"].as_str().unwrap()).is_some());
}

#[tokio::test]
async fn d2_tokens_are_core_issued_and_host_moves_need_the_token() {
    let f = fixture(true);
    let (_, body) = call(&f.app, "POST", "/api/v1/nodes/register", None, Some(wire("vm"))).await;
    let mut chosen = wire("vm");
    chosen["api_token"] = json!("self-chosen");
    let (_, body2) = call(&f.app, "POST", "/api/v1/nodes/register", None, Some(chosen)).await;
    assert!(body2.get("node_enrollment_token").is_none());
    let token = body["node_enrollment_token"].as_str().unwrap().to_string();
    assert_eq!(f.registry.node_bearer_identity("self-chosen"), None, "caller-chosen token is not stored");

    let mut moved = wire("vm");
    moved["host"] = json!("192.0.2.99");
    moved["api_token"] = json!("wrong");
    let (s, e) = call(&f.app, "POST", "/api/v1/nodes/register", None, Some(moved.clone())).await;
    assert_eq!((s, e["detail"]["code"].clone()), (StatusCode::FORBIDDEN, json!("node_credential_required")));
    assert_eq!(f.registry.get("vm-1._ozma._udp.local.").unwrap().host, "192.0.2.20");
    moved["api_token"] = json!(token);
    let (s, _) = call(&f.app, "POST", "/api/v1/nodes/register", None, Some(moved)).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(f.registry.get("vm-1._ozma._udp.local.").unwrap().host, "192.0.2.99");
}

#[tokio::test]
async fn d4_registry_focus_and_tokens_survive_reopen() {
    let dir = tempfile::tempdir().unwrap();
    let (last_seen, token) = {
        let f = fixture_with(true, Some(StateFile::in_state_dir(dir.path())), FallbackToken::Disabled);
        let (_, body) = call(&f.app, "POST", "/api/v1/nodes/register", None, Some(without(wire("hardware"), "api_token"))).await;
        FocusOwner::new(f.registry.clone(), Arc::new(NoRouting))
            .activate("hw-1._ozma._udp.local.", Some("work"))
            .unwrap();
        f.registry.heartbeat("hw-1._ozma._udp.local.").unwrap();
        f.registry.flush().unwrap();
        (
            f.registry.get("hw-1._ozma._udp.local.").unwrap().last_seen,
            body["node_enrollment_token"].as_str().unwrap().to_string(),
        )
    };
    let f = fixture_with(true, Some(StateFile::in_state_dir(dir.path())), FallbackToken::Disabled);
    let n = f.registry.get("hw-1._ozma._udp.local.").expect("D4: node persisted");
    assert_eq!(n.last_seen, last_seen, "floats round-trip exactly");
    assert_eq!(f.registry.focus().active_node_id.as_deref(), Some("hw-1._ozma._udp.local."));
    assert_eq!(f.registry.focus().scenario_id.as_deref(), Some("work"));
    assert!(f.registry.node_bearer_identity(&token).is_some());
    let (s, _) = call(&f.app, "POST", "/api/v1/nodes/heartbeat", None, Some(json!({"node_id": "hw-1._ozma._udp.local."}))).await;
    assert_eq!(s, StatusCode::OK);
}

#[tokio::test]
async fn heartbeat_for_unknown_node_asks_for_registration() {
    let f = fixture(false);
    let req = Request::builder()
        .method("POST")
        .uri("/api/v1/nodes/heartbeat")
        .body(Body::from(r#"{"node_id":"ghost"}"#))
        .unwrap();
    let resp = f.app.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::NOT_FOUND);
    assert_eq!(resp.headers()["ozma-node-action"], "register");
}

#[tokio::test]
async fn d7_malformed_input_is_400_or_422() {
    let f = fixture(false);
    for (field, value) in [("display_outputs", "[not json"), ("camera_streams", "{}"), ("pci_devices", "[1]")] {
        let (s, e) = call(&f.app, "POST", "/api/v1/nodes/register", None, Some(json!({"id": "x", "host": "h", field: value}))).await;
        assert_eq!(s, StatusCode::BAD_REQUEST, "{field}");
        assert!(e["detail"]["code"].as_str().unwrap().starts_with("invalid_"));
    }
    let (s, _) = call(&f.app, "POST", "/api/v1/nodes/heartbeat", None, Some(json!({"node_id": ["x"]}))).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);
    let (s, _) = call(&f.app, "POST", "/api/v1/nodes/register", None, Some(json!({"id": "x"}))).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(f.registry.list().0.is_empty());
}

#[tokio::test]
async fn d8_token_routes_work_for_absent_nodes() {
    let f = fixture(false);
    call(&f.app, "POST", "/api/v1/nodes/register", None, Some(wire("hardware"))).await;
    f.registry.remove("hw-1._ozma._udp.local.", false).unwrap();
    let (s, meta) = call(&f.app, "GET", &format!("{HW}/token"), None, None).await;
    assert_eq!((s, meta["configured"].clone()), (StatusCode::OK, json!(true)));
    let (s, r) = call(&f.app, "DELETE", &format!("{HW}/token"), None, None).await;
    assert_eq!((s, r["cleared"].clone()), (StatusCode::OK, json!(true)));
    assert_eq!(f.registry.node_bearer_identity("replay-hw-node-token-1"), None);
    let (s, _) = call(&f.app, "GET", "/api/v1/nodes/ghost/token", None, None).await;
    assert_eq!(s, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn d9_removing_the_active_node_publishes_focus_changed() {
    let f = fixture(false);
    call(&f.app, "POST", "/api/v1/nodes/register", None, Some(wire("hardware"))).await;
    FocusOwner::new(f.registry.clone(), Arc::new(NoRouting))
        .activate("hw-1._ozma._udp.local.", None)
        .unwrap();
    f.events.take();
    assert!(f.registry.remove("hw-1._ozma._udp.local.", true).unwrap());
    let evs = f.events.take();
    let topics: Vec<&str> = evs.iter().map(|e| e.topic.as_str()).collect();
    assert_eq!(topics, vec![events::NODE_REMOVED, events::FOCUS_CHANGED, events::NODE_TOKEN_CHANGED]);
    assert_eq!(evs[1].data["active_node_id"], Value::Null);
    assert_eq!(evs[1].data["previous_node_id"], "hw-1._ozma._udp.local.");
    assert_eq!(f.registry.focus().active_node_id, None);
}

#[tokio::test]
async fn d10_capability_merge_order_is_stable() {
    let mut orders = Vec::new();
    for _ in 0..5 {
        let f = fixture(false);
        call(&f.app, "POST", "/api/v1/nodes/register", None, Some(wire("hardware"))).await;
        let mut b = wire("hardware");
        b["cap"] = json!("zeta,hid,alpha");
        call(&f.app, "POST", "/api/v1/nodes/register", None, Some(b)).await;
        orders.push(f.registry.get("hw-1._ozma._udp.local.").unwrap().capabilities);
    }
    assert!(orders.iter().all(|o| o == &orders[0]));
    assert_eq!(orders[0], vec!["zeta", "hid", "alpha", "video", "audio"]);
}

#[tokio::test]
async fn controller_owned_fields_survive_re_registration() {
    let f = fixture(false);
    call(&f.app, "POST", "/api/v1/nodes/register", None, Some(wire("hardware"))).await;
    call(&f.app, "PUT", &format!("{HW}/machine_class"), None, Some(json!({"machine_class": "kiosk"}))).await;
    call(&f.app, "PUT", &format!("{HW}/seats"), None, Some(json!({"seats": 2}))).await;
    call(&f.app, "PUT", &format!("{HW}/owner"), None, Some(json!({"user_id": "u1"}))).await;
    call(&f.app, "POST", &format!("{HW}/sharing"), None, Some(json!({"user_id": "u2", "permission": "manage"}))).await;
    call(&f.app, "POST", "/api/v1/nodes/register", None, Some(wire("hardware"))).await;
    let (_, n) = call(&f.app, "GET", HW, None, None).await;
    assert_eq!(n["machine_class"], "kiosk");
    assert_eq!(n["seat_count"], 2);
    assert_eq!(n["owner_id"], "u1");
    assert_eq!(n["share_permissions"], json!({"u2": "manage"}));
    let (s, w) = call(&f.app, "PUT", &format!("{HW}/seats"), None, Some(json!({"seats": 1}))).await;
    assert_eq!(s, StatusCode::CONFLICT);
    assert_eq!(w["confirm_required"], true);
}

#[tokio::test]
async fn scopes_and_fallback_token() {
    let f = fixture_with(true, None, FallbackToken::Enabled("global".into()));
    call(&f.app, "POST", "/api/v1/nodes/register", None, Some(without(wire("hardware"), "api_token"))).await;
    let (s, b) = call(&f.app, "GET", "/api/v1/nodes", None, None).await;
    assert_eq!((s, b["error"].clone()), (StatusCode::UNAUTHORIZED, json!("Authentication required")));
    let (s, _) = call(&f.app, "GET", "/api/v1/nodes", Some("global"), None).await;
    assert_eq!(s, StatusCode::UNAUTHORIZED, "fallback node token is not a dashboard credential");
    let (s, e) = call(&f.app, "PUT", &format!("{HW}/token"), Some(READER), Some(json!({}))).await;
    assert_eq!((s, e["detail"]["code"].clone()), (StatusCode::FORBIDDEN, json!("insufficient_scope")));
    let (_, meta) = call(&f.app, "GET", &format!("{HW}/token"), Some(READER), None).await;
    assert_eq!(meta["fallback_configured"], true);
    assert_eq!(f.registry.node_bearer_identity("global"), Some(NodeBearer::Controller));
    assert_eq!(f.registry.node_api_token("unknown").as_deref(), Some("global"));
    assert_eq!(f.registry.desktop_api_token("unknown"), None);
    for (value, expected) in [("global", None), ("local-fixture", Some("local-fixture"))] {
        let (s, _) = call(&f.app, "PUT", &format!("{HW}/token"), Some(ADMIN), Some(json!({"token": value}))).await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(f.registry.desktop_api_token("hw-1._ozma._udp.local.").as_deref(), expected);
    }
    let off = fixture(true);
    assert_eq!(off.registry.node_bearer_identity("global"), None, "fallback is off unless enabled");
}

#[tokio::test]
async fn session_routes_check_the_node_before_proxying() {
    let f = fixture(false);
    call(&f.app, "POST", "/api/v1/nodes/register", None, Some(wire("legacy"))).await;
    let (s, _) = call(&f.app, "GET", "/api/v1/nodes/ghost/session-availability", None, None).await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    let (s, b) = call(&f.app, "POST", "/api/v1/nodes/legacy-1._ozma._udp.local./sessions", None, Some(json!({}))).await;
    assert_eq!((s, b["detail"].clone()), (StatusCode::SERVICE_UNAVAILABLE, json!("Node has no HTTP API")));
    call(&f.app, "POST", "/api/v1/nodes/register", None, Some(wire("hardware"))).await;
    let (s, _) = call(&f.app, "GET", &format!("{HW}/session-availability"), None, None).await;
    assert_eq!(s, StatusCode::BAD_GATEWAY, "unreachable node");
    let (s, _) = call(&f.app, "POST", &format!("{HW}/sessions"), None, Some(json!({"principal": "x"}))).await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "identity is server-owned");
}

#[tokio::test]
async fn python_layout_export_matches_the_python_store_format() {
    let f = fixture(false);
    call(&f.app, "POST", "/api/v1/nodes/register", None, Some(wire("vm"))).await;
    let layout = f.registry.python_layout();
    assert!(layout.node_tokens.is_none(), "no token change yet, Python has not written node_tokens.json");
    assert_eq!(layout.nodes_meta.unwrap(), json!({"vm-1._ozma._udp.local.": {"vm_guest_ip": "10.0.0.42"}}));
    call(&f.app, "POST", "/api/v1/nodes/register", None, Some(wire("hardware"))).await;
    let t = f.registry.python_layout().node_tokens.unwrap();
    assert_eq!(t["version"], 1);
    assert_eq!(t["nodes"]["hw-1._ozma._udp.local."]["source"], "registration");
    assert_eq!(t["revoked"], json!([]));
    let dir = tempfile::tempdir().unwrap();
    f.registry.python_layout().write_to(dir.path()).unwrap();
    assert!(dir.path().join("node_tokens.json").exists());
}
