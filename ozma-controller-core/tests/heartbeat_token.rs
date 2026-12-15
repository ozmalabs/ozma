// SPDX-License-Identifier: AGPL-3.0-only
//! N3: the heartbeat carries the node bearer and the core answers a revoked
//! or superseded token with 401 and `ozma-node-action: drop-token`.
//!
//! Fixture: `tests/fixtures/node_wire.json` is the C0 node wire (see `nodes.rs`).

use std::net::SocketAddr;
use std::sync::Arc;

use async_trait::async_trait;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use ozma_controller_core::nodes::events::NODE_HEARTBEAT;
use ozma_controller_core::nodes::*;
use serde_json::{json, Value};
use tower::ServiceExt;

const ADMIN: &str = "admin-token";
const HW_ID: &str = "hw-1._ozma._udp.local.";
const VM_ID: &str = "vm-1._ozma._udp.local.";

fn wire(name: &str) -> Value {
    let v: Value = serde_json::from_str(include_str!("fixtures/node_wire.json")).unwrap();
    let mut body = v["bodies"][name].clone();
    body.as_object_mut().unwrap().remove("api_token");
    body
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

fn fixture(auth: bool) -> Fixture {
    let events = Arc::new(RecordingSink::default());
    let registry = Arc::new(NodeRegistry::in_memory(
        RegistryConfig { auth_enabled: auth, fallback: FallbackToken::Disabled },
        events.clone(),
    ));
    let authn: Arc<dyn Authenticator> = if auth {
        Arc::new(StaticTokens::new().with(ADMIN, "", vec![Scope::Read, Scope::Write, Scope::Admin]))
    } else {
        Arc::new(AuthDisabled)
    };
    let app = router(NodesHttp::new(registry.clone(), authn, Arc::new(NoNode)));
    Fixture { registry, events, app }
}

struct Reply {
    status: StatusCode,
    action: Option<String>,
    body: Value,
}

async fn call(app: &axum::Router, method: &str, path: &str, bearer: Option<&str>, body: Option<Value>) -> Reply {
    let mut req = Request::builder().method(method).uri(path).header("content-type", "application/json");
    if let Some(b) = bearer {
        req = req.header("authorization", format!("Bearer {b}"));
    }
    let body = body.map(|b| Body::from(b.to_string())).unwrap_or_else(Body::empty);
    let mut req = req.body(body).unwrap();
    req.extensions_mut().insert(axum::extract::ConnectInfo(SocketAddr::from(([127, 0, 0, 1], 5000))));
    let resp = app.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let action = resp.headers().get("ozma-node-action").map(|v| v.to_str().unwrap().to_string());
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    Reply { status, action, body: serde_json::from_slice(&bytes).unwrap_or(Value::Null) }
}

async fn heartbeat(f: &Fixture, node_id: &str, bearer: Option<&str>) -> Reply {
    call(&f.app, "POST", "/api/v1/nodes/heartbeat", bearer, Some(json!({"node_id": node_id}))).await
}

async fn register(f: &Fixture, name: &str) -> Option<String> {
    let r = call(&f.app, "POST", "/api/v1/nodes/register", None, Some(wire(name))).await;
    assert_eq!(r.status, StatusCode::OK);
    r.body["node_enrollment_token"].as_str().map(str::to_string)
}

/// `node.heartbeat` events since the last call.
fn heartbeats(f: &Fixture) -> usize {
    f.events.take().iter().filter(|e| e.topic == NODE_HEARTBEAT).count()
}

fn assert_accepted(r: &Reply) {
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(r.body, json!({"ok": true}), "the same body whether or not a token was checked");
    assert_eq!(r.action, None);
}

#[tokio::test]
async fn heartbeat_with_the_nodes_token_is_accepted() {
    let f = fixture(true);
    let token = register(&f, "hardware").await.unwrap();
    assert_accepted(&heartbeat(&f, HW_ID, Some(&token)).await);
    assert_eq!(f.registry.heartbeat_with_bearer(HW_ID, Some(&token)).unwrap(), HeartbeatToken::Valid);
}

#[tokio::test]
async fn heartbeat_without_a_bearer_is_accepted_and_confirms_nothing() {
    let f = fixture(true);
    register(&f, "hardware").await.unwrap();
    let before = f.registry.get(HW_ID).unwrap().last_seen;
    assert_accepted(&heartbeat(&f, HW_ID, None).await);
    assert!(f.registry.get(HW_ID).unwrap().last_seen >= before);
    assert_eq!(f.registry.heartbeat_with_bearer(HW_ID, None).unwrap(), HeartbeatToken::NotChecked);
    // A revoked node without a bearer (Python-era nodes) keeps its liveness.
    call(&f.app, "DELETE", &format!("/api/v1/nodes/{HW_ID}/token"), Some(ADMIN), None).await;
    assert_accepted(&heartbeat(&f, HW_ID, None).await);
    // An empty or blank bearer counts as none.
    assert_accepted(&heartbeat(&f, HW_ID, Some("  ")).await);
}

#[tokio::test]
async fn revoked_token_gets_401_drop_token_and_still_counts_for_liveness() {
    let f = fixture(true);
    let token = register(&f, "hardware").await.unwrap();
    let r = call(&f.app, "DELETE", &format!("/api/v1/nodes/{HW_ID}/token"), Some(ADMIN), None).await;
    assert_eq!(r.status, StatusCode::OK);
    heartbeats(&f);
    let r = heartbeat(&f, HW_ID, Some(&token)).await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);
    assert_eq!(r.action.as_deref(), Some("drop-token"));
    assert_eq!(r.body["detail"]["code"], "node_token_revoked");
    assert!(!r.body.to_string().contains(&token), "no token in the body");
    assert_eq!(heartbeats(&f), 1, "a revoked bearer counts for liveness like none");
    // Any bearer gets the verdict: the tombstone is about the node.
    let r = heartbeat(&f, HW_ID, Some("operator-api-token")).await;
    assert_eq!((r.status, r.body["detail"]["code"].clone()), (StatusCode::UNAUTHORIZED, json!("node_token_revoked")));
}

#[tokio::test]
async fn revoked_then_rotated_token_is_still_rejected() {
    // Revoke and rotate before the node's next heartbeat: the node still
    // holds the revoked token and must learn it.
    let f = fixture(true);
    let old = register(&f, "hardware").await.unwrap();
    call(&f.app, "DELETE", &format!("/api/v1/nodes/{HW_ID}/token"), Some(ADMIN), None).await;
    let r = call(&f.app, "PUT", &format!("/api/v1/nodes/{HW_ID}/token"), Some(ADMIN), Some(json!({}))).await;
    let new = r.body["token"].as_str().unwrap().to_string();
    let r = heartbeat(&f, HW_ID, Some(&old)).await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);
    assert_eq!(r.action.as_deref(), Some("drop-token"));
    assert_eq!(r.body["detail"]["code"], "node_credential_required");
    assert_accepted(&heartbeat(&f, HW_ID, Some(&new)).await);
}

#[tokio::test]
async fn another_nodes_token_is_a_mismatch_not_an_identity() {
    let f = fixture(true);
    let hw = register(&f, "hardware").await.unwrap();
    let vm = register(&f, "vm").await.unwrap();
    // vm's valid token on hw's heartbeat: compared with hw's token only.
    let r = heartbeat(&f, HW_ID, Some(&vm)).await;
    assert_eq!((r.status, r.body["detail"]["code"].clone()), (StatusCode::UNAUTHORIZED, json!("node_credential_required")));
    let garbage = heartbeat(&f, HW_ID, Some("not-a-token")).await;
    assert_eq!((garbage.status, garbage.body.clone()), (r.status, r.body.clone()), "indistinguishable from garbage");
    assert_accepted(&heartbeat(&f, VM_ID, Some(&vm)).await);
    assert_accepted(&heartbeat(&f, HW_ID, Some(&hw)).await);
}

#[tokio::test]
async fn unknown_node_gets_404_register_whatever_the_bearer() {
    let f = fixture(true);
    let hw = register(&f, "hardware").await.unwrap();
    call(&f.app, "DELETE", &format!("/api/v1/nodes/{HW_ID}/token"), Some(ADMIN), None).await;
    for bearer in [None, Some(hw.as_str()), Some("garbage")] {
        let r = heartbeat(&f, "ghost-9._ozma._udp.local.", bearer).await;
        assert_eq!(r.status, StatusCode::NOT_FOUND);
        assert_eq!(r.action.as_deref(), Some("register"));
        assert_eq!(r.body, json!({"detail": "Node not found"}));
    }
    // A removed node whose tombstone is kept: 404 before the revocation.
    f.registry.remove(HW_ID, false).unwrap();
    let r = heartbeat(&f, HW_ID, Some(&hw)).await;
    assert_eq!((r.status, r.action.as_deref()), (StatusCode::NOT_FOUND, Some("register")));
}

#[tokio::test]
async fn auth_off_ignores_the_bearer() {
    let f = fixture(false);
    let mut body = wire("hardware");
    body["api_token"] = json!("adopted-token");
    call(&f.app, "POST", "/api/v1/nodes/register", None, Some(body)).await;
    assert_accepted(&heartbeat(&f, HW_ID, Some("adopted-token")).await);
    assert_accepted(&heartbeat(&f, HW_ID, Some("something-else")).await);
    call(&f.app, "DELETE", &format!("/api/v1/nodes/{HW_ID}/token"), None, None).await;
    assert_accepted(&heartbeat(&f, HW_ID, Some("adopted-token")).await);
}

#[tokio::test]
async fn node_without_a_token_is_not_checked() {
    // Auth on, node known by discovery only: no token to compare with.
    let f = fixture(true);
    let reg = RegisterRequest::from_json(&wire("hardware")).unwrap().to_registration().unwrap();
    f.registry.upsert(reg).unwrap();
    assert_accepted(&heartbeat(&f, HW_ID, Some("anything")).await);
}
