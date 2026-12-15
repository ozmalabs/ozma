// SPDX-License-Identifier: AGPL-3.0-only
//! Focus tests (C3): Python parity of `/nodes/{id}/activate`, the D5 and D9
//! fixes, persistence, the input-routing hook (a focus switch is a routing
//! change only; USB never moves) and switch latency.
//!
//! Fixtures: `tests/fixtures/core.json` (copy of `capabilities/core/core.json`),
//! `tests/fixtures/focus_contract.json` (the focus `$defs` of
//! `capabilities/core/contract.schema.json`), `tests/fixtures/node_wire.json`.

use std::net::SocketAddr;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use ozma_capability::fault::fault_name;
use ozma_controller_core::focus::{self, FocusError, FocusOwner, InputRouting, InputTarget, RecordingRouting};
use ozma_controller_core::nodes::events::FOCUS_CHANGED;
use ozma_controller_core::nodes::*;
use serde_json::{json, Value};
use tower::ServiceExt;

const HW: &str = "hw-1._ozma._udp.local.";
const VM: &str = "vm-1._ozma._udp.local.";
const GHOST: &str = "ghost-9._ozma._udp.local.";
const WRITER: &str = "writer-token";
const READER: &str = "reader-token";

fn wire(name: &str) -> Value {
    let v: Value = serde_json::from_str(include_str!("fixtures/node_wire.json")).unwrap();
    v["bodies"][name].clone()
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
    focus: Arc<FocusOwner>,
    events: Arc<RecordingSink>,
    routing: Arc<RecordingRouting>,
    app: axum::Router,
}

fn fixture_at(auth: bool, file: Option<StateFile>, routing: Arc<dyn InputRouting>, recording: Arc<RecordingRouting>) -> Fixture {
    let events = Arc::new(RecordingSink::default());
    let registry = Arc::new(
        NodeRegistry::open(
            RegistryConfig {
                auth_enabled: auth,
                fallback: FallbackToken::Disabled,
            },
            events.clone(),
            file,
        )
        .unwrap(),
    );
    let authn: Arc<dyn Authenticator> = if auth {
        Arc::new(
            StaticTokens::new()
                .with(WRITER, "u-writer", vec![Scope::Read, Scope::Write])
                .with(READER, "u-reader", vec![Scope::Read]),
        )
    } else {
        Arc::new(AuthDisabled)
    };
    let nodes = NodesHttp::new(registry.clone(), authn, Arc::new(NoNode));
    let focus = Arc::new(FocusOwner::new(registry.clone(), routing));
    let app = router(nodes.clone()).merge(focus::http::router(focus::http::FocusHttp {
        focus: focus.clone(),
        nodes,
    }));
    Fixture {
        registry,
        focus,
        events,
        routing: recording,
        app,
    }
}

fn fixture(auth: bool) -> Fixture {
    let r = Arc::new(RecordingRouting::default());
    fixture_at(auth, None, r.clone(), r)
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

async fn register(f: &Fixture, name: &str) {
    let mut body = wire(name);
    body.as_object_mut().unwrap().remove("api_token");
    let (s, _) = call(&f.app, "POST", "/api/v1/nodes/register", Some(WRITER), Some(body)).await;
    assert_eq!(s, StatusCode::OK);
}

fn focus_events(f: &Fixture) -> Vec<Value> {
    f.events
        .take()
        .into_iter()
        .filter(|e| e.topic == FOCUS_CHANGED)
        .map(|e| Value::Object(e.data))
        .collect()
}

fn core_json() -> Value {
    serde_json::from_str(include_str!("fixtures/core.json")).unwrap()
}

fn contract() -> Value {
    serde_json::from_str(include_str!("fixtures/focus_contract.json")).unwrap()
}

/// Keys of `v` are within the schema's properties and include its required.
fn conforms(v: &Value, def: &str) {
    let schema = &contract()["$defs"][def];
    let obj = v.as_object().unwrap_or_else(|| panic!("{def}: not an object: {v}"));
    let props = schema["properties"].as_object().unwrap();
    for k in obj.keys() {
        assert!(props.contains_key(k), "{def}: unexpected key {k}");
    }
    for r in schema["required"].as_array().into_iter().flatten() {
        assert!(obj.contains_key(r.as_str().unwrap()), "{def}: missing {r}");
    }
}

// ── Routes ──────────────────────────────────────────────────────────────────

#[test]
fn router_serves_exactly_the_core_focus_routes() {
    let core = core_json();
    let mut want = Vec::new();
    for r in core["reserved_routes"].as_array().unwrap() {
        if r["id"] == "nodes.node_id.activate" {
            for m in r["methods"].as_array().unwrap() {
                want.push((m.as_str().unwrap().to_string(), r["path"].as_str().unwrap().to_string()));
            }
        }
    }
    let have: Vec<(String, String)> = focus::http::ROUTES.iter().map(|(m, p, _)| (m.to_string(), p.to_string())).collect();
    assert_eq!(have, want);
    for (m, p, scope) in focus::http::ROUTES {
        let r = core["routes"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["path"] == *p && r["methods"].as_array().unwrap().iter().any(|x| x == m))
            .unwrap();
        assert_eq!(r["scope"], *scope);
    }
}

#[tokio::test]
async fn activate_route_matches_python() {
    let f = fixture(true);
    register(&f, "hardware").await;
    register(&f, "vm").await;
    f.events.take();
    let (s, b) = call(&f.app, "POST", &format!("/api/v1/nodes/{HW}/activate"), Some(WRITER), None).await;
    assert_eq!((s, b), (StatusCode::OK, json!({"ok": true, "active_node_id": HW})));
    let (s, b) = call(&f.app, "POST", &format!("/api/v1/nodes/{GHOST}/activate"), Some(WRITER), None).await;
    assert_eq!((s, b), (StatusCode::NOT_FOUND, json!({"detail": "Node not found"})));
    let (s, _) = call(&f.app, "POST", &format!("/api/v1/nodes/{VM}/activate"), Some(READER), None).await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    let (s, _) = call(&f.app, "POST", &format!("/api/v1/nodes/{VM}/activate"), None, None).await;
    assert_eq!(s, StatusCode::UNAUTHORIZED);
    // Re-activating the active node publishes again (Python: node.switched).
    call(&f.app, "POST", &format!("/api/v1/nodes/{HW}/activate"), Some(WRITER), None).await;
    let evs = focus_events(&f);
    assert_eq!(evs.len(), 2, "one per successful activation: {evs:?}");
    assert_eq!(evs[0], json!({"active_node_id": HW, "previous_node_id": null, "scenario_id": null}));
    assert_eq!(evs[1], json!({"active_node_id": HW, "previous_node_id": HW, "scenario_id": null}));
    for e in &evs {
        conforms(e, "event.org.ozma.controller.core.focus.changed");
    }
    let (_, nodes) = call(&f.app, "GET", "/api/v1/nodes", Some(READER), None).await;
    assert_eq!(nodes["active_node_id"], HW);
}

// ── focus.activate / focus.active ───────────────────────────────────────────

#[tokio::test]
async fn activate_and_active_follow_the_contract() {
    let f = fixture(false);
    register(&f, "hardware").await;
    register(&f, "vm").await;
    let a = f.focus.activate(HW, Some("work")).unwrap();
    conforms(&a.to_json(), "rpc.focus.activate.response");
    assert_eq!(a.to_json(), json!({"active_node_id": HW, "previous_node_id": null, "scenario_id": "work"}));
    let b = f.focus.activate(VM, Some("play")).unwrap();
    assert_eq!(b.previous_node_id.as_deref(), Some(HW));
    let active = f.focus.active();
    conforms(&active.to_json(), "rpc.focus.active.response");
    assert_eq!(active.active_node_id.as_deref(), Some(VM));
    assert_eq!(active.scenario_id.as_deref(), Some("play"));
    assert_eq!(active.node.unwrap().id, VM);
    let empty = fixture(false).focus.active();
    conforms(&empty.to_json(), "rpc.focus.active.response");
    assert_eq!(empty.to_json(), json!({"active_node_id": null, "scenario_id": null}));
    let long = "x".repeat(129);
    let e = f.focus.activate(HW, Some(&long)).unwrap_err();
    assert_eq!(fault_name(e.fault()), "invalid_request");
    assert_eq!(f.focus.active().active_node_id.as_deref(), Some(VM), "invalid request changes nothing");
}

#[tokio::test]
async fn d5_scenario_bound_to_offline_node_is_a_typed_failure_and_changes_nothing() {
    let f = fixture(false);
    register(&f, "hardware").await;
    register(&f, "vm").await;
    f.focus.activate(VM, Some("play")).unwrap();
    let before = f.registry.persisted();
    let deliveries = f.routing.deliveries().len();
    f.events.take();
    let e = f.focus.activate(GHOST, Some("ghost")).unwrap_err();
    assert_eq!(e, FocusError::NotFound(GHOST.into()));
    assert_eq!(fault_name(e.fault()), "not_found");
    assert_eq!(f.registry.persisted(), before, "focus and scenario unchanged");
    assert!(f.events.take().is_empty(), "nothing published");
    assert_eq!(f.routing.deliveries().len(), deliveries, "input route untouched");
    assert_eq!(f.focus.active().scenario_id.as_deref(), Some("play"));
}

#[tokio::test]
async fn d5_direct_activation_clears_the_scenario_and_unbound_scenarios_keep_focus() {
    let f = fixture(false);
    register(&f, "hardware").await;
    register(&f, "vm").await;
    f.focus.activate(HW, Some("work")).unwrap();
    // Unbound scenario: focus stays on hw, the scenario becomes active.
    f.events.take();
    let a = f.focus.set_unbound_scenario("idle").unwrap();
    assert_eq!((a.active_node_id.as_deref(), a.scenario_id.as_deref()), (Some(HW), Some("idle")));
    assert_eq!(focus_events(&f), vec![json!({"active_node_id": HW, "previous_node_id": HW, "scenario_id": "idle"})]);
    // Direct activation (HTTP route) clears the scenario.
    let (s, _) = call(&f.app, "POST", &format!("/api/v1/nodes/{VM}/activate"), None, None).await;
    assert_eq!(s, StatusCode::OK);
    let active = f.focus.active();
    assert_eq!((active.active_node_id.as_deref(), active.scenario_id), (Some(VM), None));
    assert_eq!(focus_events(&f), vec![json!({"active_node_id": VM, "previous_node_id": HW, "scenario_id": null})]);
}

#[tokio::test]
async fn d9_removing_the_active_node_clears_focus_route_and_bound_scenario() {
    let f = fixture(false);
    register(&f, "hardware").await;
    register(&f, "vm").await;
    f.focus.activate(HW, Some("work")).unwrap();
    f.events.take();
    assert!(f.registry.remove(HW, false).unwrap());
    assert_eq!(focus_events(&f), vec![json!({"active_node_id": null, "previous_node_id": HW, "scenario_id": null})]);
    assert_eq!(f.focus.active().scenario_id, None, "the scenario bound to the removed node is cleared");
    assert_eq!(f.routing.current().1, None, "input route cleared");
    // An unbound scenario does not depend on the node and stays.
    f.focus.activate(VM, None).unwrap();
    f.focus.set_unbound_scenario("idle").unwrap();
    f.events.take();
    f.registry.remove(VM, false).unwrap();
    assert_eq!(focus_events(&f), vec![json!({"active_node_id": null, "previous_node_id": VM, "scenario_id": "idle"})]);
    // Removing a node that is not active publishes no focus event.
    register(&f, "hardware").await;
    register(&f, "vm").await;
    f.focus.activate(HW, None).unwrap();
    f.events.take();
    f.registry.remove(VM, false).unwrap();
    assert!(focus_events(&f).is_empty());
}

#[tokio::test]
async fn d4_focus_scenario_and_route_survive_reopen() {
    let dir = tempfile::tempdir().unwrap();
    {
        let r = Arc::new(RecordingRouting::default());
        let f = fixture_at(false, Some(StateFile::in_state_dir(dir.path())), r.clone(), r);
        register(&f, "hardware").await;
        register(&f, "vm").await;
        f.focus.activate(VM, Some("play")).unwrap();
    }
    let r = Arc::new(RecordingRouting::default());
    let f = fixture_at(false, Some(StateFile::in_state_dir(dir.path())), r.clone(), r);
    let a = f.focus.active();
    assert_eq!((a.active_node_id.as_deref(), a.scenario_id.as_deref()), (Some(VM), Some("play")));
    // The input path gets the persisted route when it attaches.
    let (epoch, target) = f.routing.current();
    assert_eq!(epoch, 1);
    assert_eq!(target.unwrap().node_id, VM);
    // The bound flag persisted too: removing vm clears the scenario.
    f.registry.remove(VM, false).unwrap();
    assert_eq!(f.focus.active().scenario_id, None);
}

// ── Input routing: a focus switch is a routing change only ──────────────────

#[tokio::test]
async fn route_is_delivered_on_every_route_change_and_only_then() {
    let f = fixture(false);
    assert_eq!(f.routing.deliveries(), vec![(1, None)], "initial route on attach");
    register(&f, "hardware").await;
    register(&f, "vm").await;
    assert_eq!(f.routing.deliveries().len(), 1, "registering inactive nodes does not change the route");
    f.focus.activate(HW, None).unwrap();
    f.focus.activate(HW, Some("work")).unwrap(); // same node: no route change
    f.focus.activate(VM, None).unwrap();
    let d = f.routing.deliveries();
    assert_eq!(d.len(), 3);
    assert_eq!(
        d[1],
        (2, Some(InputTarget { node_id: HW.into(), host: "192.0.2.10".into(), port: 7331, vnc: None }))
    );
    assert_eq!(
        d[2],
        (3, Some(InputTarget { node_id: VM.into(), host: "192.0.2.20".into(), port: 7331, vnc: Some(("127.0.0.1".into(), 5901)) }))
    );
    // The active node re-registering at a new address moves the route with it
    // (Python's HID path reads node.host/port per packet).
    let mut moved = wire("vm");
    moved["host"] = json!("192.0.2.21");
    call(&f.app, "POST", "/api/v1/nodes/register", None, Some(moved)).await;
    let (epoch, target) = f.routing.current();
    assert_eq!((epoch, target.unwrap().host), (4, "192.0.2.21".to_string()));
}

/// Stands in for the controller's USB gadget (configfs functions, UDC bind).
#[derive(Debug, Clone, PartialEq)]
struct GadgetState {
    udc: Option<String>,
    functions: Vec<String>,
    report_descriptors: Vec<Vec<u8>>,
}

/// An input path shaped like `HIDForwarder`: a gadget it owns and the UDP
/// destination it sends sealed reports to. Gadget operations are counted.
struct FakeInputPath {
    gadget: Mutex<GadgetState>,
    gadget_ops: Mutex<u64>,
    destination: Mutex<Option<(String, i64)>>,
}

impl FakeInputPath {
    #[allow(dead_code)] // what a gadget-touching hook would have to call
    fn touch_gadget(&self) {
        *self.gadget_ops.lock().unwrap() += 1;
    }
}

impl InputRouting for FakeInputPath {
    fn route_changed(&self, _epoch: u64, target: Option<&InputTarget>) {
        *self.destination.lock().unwrap() = target.map(|t| (t.host.clone(), t.port));
    }
}

#[tokio::test]
async fn usb_never_moves_on_a_focus_switch() {
    let gadget = GadgetState {
        udc: Some("dummy_udc.0".into()),
        functions: vec!["hid.usb0".into(), "hid.usb1".into()],
        report_descriptors: vec![vec![0x05, 0x01, 0x09, 0x06], vec![0x05, 0x01, 0x09, 0x02]],
    };
    let path = Arc::new(FakeInputPath {
        gadget: Mutex::new(gadget.clone()),
        gadget_ops: Mutex::new(0),
        destination: Mutex::new(None),
    });
    let rec = Arc::new(RecordingRouting::default());
    let f = fixture_at(false, None, path.clone(), rec);
    register(&f, "hardware").await;
    register(&f, "vm").await;
    for i in 0..200 {
        let (node, host) = if i % 2 == 0 { (HW, "192.0.2.10") } else { (VM, "192.0.2.20") };
        f.focus.activate(node, (i % 3 == 0).then_some("work")).unwrap();
        assert_eq!(*path.destination.lock().unwrap(), Some((host.to_string(), 7331)));
    }
    f.registry.remove(VM, false).unwrap();
    f.focus.activate(HW, None).unwrap();
    f.registry.remove(HW, false).unwrap();
    assert_eq!(*path.destination.lock().unwrap(), None);
    assert_eq!(*path.gadget.lock().unwrap(), gadget, "gadget state is byte-identical");
    assert_eq!(*path.gadget_ops.lock().unwrap(), 0, "no gadget operation during switches");
}

#[test]
fn the_core_has_no_usb_or_gadget_dependency() {
    let manifest = include_str!("../Cargo.toml");
    for forbidden in ["ozma-usb", "ozma-hid", "ozma-input", "ozma-firmware-core", "ozma-drivers", "ozma-multiseat", "rusb", "nusb", "usb-gadget"] {
        assert!(
            !manifest.lines().any(|l| l.trim_start().starts_with(&format!("{forbidden} ")) || l.trim_start().starts_with(&format!("{forbidden}="))),
            "ozma-controller-core must not depend on {forbidden}"
        );
    }
    // No code line in the focus module or the registry names gadget or USB
    // state (doc comments may describe the invariant).
    let sources = [
        include_str!("../src/focus/mod.rs"),
        include_str!("../src/focus/state.rs"),
        include_str!("../src/focus/routing.rs"),
        include_str!("../src/focus/http.rs"),
        include_str!("../src/focus/latency.rs"),
        include_str!("../src/nodes/registry.rs"),
        include_str!("../src/nodes/store.rs"),
    ];
    for src in sources {
        for line in src.lines().map(str::trim_start).filter(|l| !l.starts_with("//")) {
            let l = line.to_ascii_lowercase();
            for needle in ["configfs", "/sys/kernel/config", "gadget", "udc", "usb"] {
                assert!(!l.contains(needle), "code line mentions {needle}: {line}");
            }
        }
    }
}

// ── Latency ─────────────────────────────────────────────────────────────────

async fn measure(f: &Fixture, n: usize) -> focus::LatencySummary {
    register(f, "hardware").await;
    register(f, "vm").await;
    for i in 0..n {
        let node = if i % 2 == 0 { HW } else { VM };
        f.focus.activate(node, None).unwrap();
    }
    f.focus.latency()
}

#[tokio::test]
async fn switch_latency_is_recorded() {
    let mem = measure(&fixture(false), 4000).await;
    let dir = tempfile::tempdir().unwrap();
    let r = Arc::new(RecordingRouting::default());
    let disk = measure(&fixture_at(false, Some(StateFile::in_state_dir(dir.path())), r.clone(), r), 300).await;
    println!(
        "C3 switch latency (focus.activate -> persisted, focus.changed published, route delivered):\n  \
         in-memory registry, {} switches: p50 {:.1} us, p99 {:.1} us, max {:.1} us\n  \
         fsync'd state file, {} switches: p50 {:.1} us, p99 {:.1} us, max {:.1} us",
        mem.count, mem.p50_us, mem.p99_us, mem.max_us, disk.count, disk.p50_us, disk.p99_us, disk.max_us
    );
    assert_eq!(mem.count, 4000);
    assert_eq!(disk.count, 300);
    assert!(mem.p50_us > 0.0 && disk.p50_us > 0.0);
    // Loose bounds that hold on a loaded CI machine; the printed numbers are
    // the measurement.
    assert!(mem.p99_us < 5_000.0, "in-memory p99 {} us", mem.p99_us);
    assert!(disk.p99_us < 500_000.0, "fsync p99 {} us", disk.p99_us);
}

#[tokio::test]
async fn failed_switches_are_not_latency_samples() {
    let f = fixture(false);
    let _ = f.focus.activate(GHOST, None);
    assert_eq!(f.focus.latency().count, 0);
}
