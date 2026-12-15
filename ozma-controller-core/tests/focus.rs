// SPDX-License-Identifier: AGPL-3.0-only
//! Focus tests (C3): Python parity of `/nodes/{id}/activate`, the D5 and D9
//! fixes, persistence, the input-routing hook (a focus switch is a routing
//! change only; USB never moves) and switch latency.
//!
//! Fixtures: `tests/fixtures/core.json` (copy of `capabilities/core/core.json`),
//! `tests/fixtures/focus_contract.json` (the focus `$defs` of
//! `capabilities/core/contract.schema.json`), `tests/fixtures/node_wire.json`.

use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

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
async fn persisted_switch_latency_is_within_1ms_of_in_memory() {
    const N: usize = 4000;
    let mem = measure(&fixture(false), N).await;
    let dir = tempfile::tempdir().unwrap();
    let r = Arc::new(RecordingRouting::default());
    let f = fixture_at(false, Some(StateFile::in_state_dir(dir.path())), r.clone(), r);
    let disk = measure(&f, N).await;
    f.registry.flush().unwrap();
    let stats = f.registry.persist_stats();
    println!(
        "C3.1 switch latency (focus.activate -> focus.changed published, route delivered; persisted asynchronously):\n  \
         | state | switches | p50 us | p99 us | max us |\n  \
         |---|---|---|---|---|\n  \
         | in-memory registry | {} | {:.1} | {:.1} | {:.1} |\n  \
         | fsync'd state file | {} | {:.1} | {:.1} | {:.1} |\n  \
         state-file writes for the {} persisted switches: {}",
        mem.count, mem.p50_us, mem.p99_us, mem.max_us, disk.count, disk.p50_us, disk.p99_us, disk.max_us, N, stats.writes
    );
    assert_eq!((mem.count, disk.count), (N as u64, N as u64));
    assert!(mem.p50_us > 0.0 && disk.p50_us > 0.0);
    assert!(
        disk.p99_us <= mem.p99_us + 1000.0,
        "persisted p99 {} us is more than 1 ms above in-memory p99 {} us",
        disk.p99_us,
        mem.p99_us
    );
    assert_eq!(stats.durable_generation, stats.generation);
}

// ── Asynchronous focus persistence (C3.1) ───────────────────────────────────

fn persisted_file(dir: &std::path::Path) -> ozma_controller_core::nodes::store::PersistedState {
    StateFile::in_state_dir(dir).load().expect("state file parses").expect("state file exists")
}

fn wait_durable(registry: &NodeRegistry) {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let s = registry.persist_stats();
        if s.durable_generation == s.generation {
            return;
        }
        assert!(Instant::now() < deadline, "the writer did not catch up: {s:?}");
        std::thread::sleep(Duration::from_millis(1));
    }
}

#[tokio::test]
async fn a_burst_of_1000_switches_coalesces_into_few_writes() {
    let dir = tempfile::tempdir().unwrap();
    let r = Arc::new(RecordingRouting::default());
    let f = fixture_at(false, Some(StateFile::in_state_dir(dir.path())), r.clone(), r);
    register(&f, "hardware").await;
    register(&f, "vm").await;
    let before = f.registry.persist_stats().writes;
    let mut last = None;
    for i in 0..1000 {
        let node = if i % 2 == 0 { HW } else { VM };
        let scenario = format!("s{i}");
        f.focus.activate(node, Some(&scenario)).unwrap();
        last = Some((node, scenario));
    }
    // No flush: the writer reaches the last switch on its own.
    wait_durable(&f.registry);
    let writes = f.registry.persist_stats().writes - before;
    println!("C3.1 burst: 1000 switches -> {writes} state-file writes");
    assert!((1..=50).contains(&writes), "{writes} writes for 1000 switches");
    let (node, scenario) = last.unwrap();
    let file = persisted_file(dir.path());
    assert_eq!(file.focus.active_node_id.as_deref(), Some(node));
    assert_eq!(file.focus.scenario_id.as_deref(), Some(scenario.as_str()));
    assert_eq!(file.generation, f.registry.persist_stats().generation);
}

#[tokio::test]
async fn shutdown_flushes_pending_focus() {
    let dir = tempfile::tempdir().unwrap();
    // Explicit flush (what the server does on shutdown).
    {
        let r = Arc::new(RecordingRouting::default());
        let f = fixture_at(false, Some(StateFile::in_state_dir(dir.path())), r.clone(), r);
        register(&f, "hardware").await;
        register(&f, "vm").await;
        for _ in 0..50 {
            f.focus.activate(HW, Some("x")).unwrap();
            f.focus.activate(VM, Some("flushed")).unwrap();
        }
        f.registry.flush().unwrap();
        let s = f.registry.persist_stats();
        assert_eq!(s.durable_generation, s.generation, "flush returns with everything on disk");
        assert_eq!(persisted_file(dir.path()).focus.scenario_id.as_deref(), Some("flushed"));
    }
    // Dropping the registry without a flush writes the pending switch too.
    {
        let r = Arc::new(RecordingRouting::default());
        let f = fixture_at(false, Some(StateFile::in_state_dir(dir.path())), r.clone(), r);
        for _ in 0..50 {
            f.focus.activate(VM, Some("x")).unwrap();
            f.focus.activate(HW, Some("dropped")).unwrap();
        }
    }
    let r = Arc::new(RecordingRouting::default());
    let f = fixture_at(false, Some(StateFile::in_state_dir(dir.path())), r.clone(), r);
    let a = f.focus.active();
    assert_eq!((a.active_node_id.as_deref(), a.scenario_id.as_deref()), (Some(HW), Some("dropped")));
    assert_eq!(f.routing.current().1.unwrap().node_id, HW, "the route recovers with focus");
}

#[test]
fn registry_commits_and_focus_writes_interleave_without_loss_or_resurrection() {
    const SWITCHES: usize = 3000;
    const ADDS: usize = 150;
    let dir = tempfile::tempdir().unwrap();
    let r = Arc::new(RecordingRouting::default());
    let registry = Arc::new(
        NodeRegistry::open(RegistryConfig::default(), Arc::new(NullSink), Some(StateFile::in_state_dir(dir.path()))).unwrap(),
    );
    let focus = Arc::new(FocusOwner::new(registry.clone(), r));
    for id in [HW, VM] {
        registry.upsert(NodeRegistration { node: NodeInfo::new(id, "192.0.2.1"), api_token: String::new() }).unwrap();
    }
    let acked = Arc::new(AtomicUsize::new(0));
    let done = Arc::new(AtomicBool::new(false));

    let switcher = {
        let focus = focus.clone();
        std::thread::spawn(move || {
            for i in 0..SWITCHES {
                let node = if i % 2 == 0 { HW } else { VM };
                focus.activate(node, Some(&format!("s{i}"))).unwrap();
            }
        })
    };
    let committer = {
        let (registry, acked) = (registry.clone(), acked.clone());
        std::thread::spawn(move || {
            for k in 0..ADDS {
                registry
                    .upsert(NodeRegistration { node: NodeInfo::new(format!("extra-{k}"), "192.0.2.2"), api_token: String::new() })
                    .unwrap();
                if k % 10 == 0 {
                    registry.rotate_token(HW, Some(&format!("tok-{k}")), &Principal::unauthenticated_all("127.0.0.1")).unwrap();
                }
                acked.store(k + 1, Ordering::SeqCst);
                std::thread::yield_now();
            }
        })
    };
    // Reads the file while both write: every acknowledged registry change is
    // there, the generation never goes back, and focus never goes back to an
    // earlier switch.
    let verifier = {
        let (dir, acked, done) = (dir.path().to_path_buf(), acked.clone(), done.clone());
        std::thread::spawn(move || {
            let (mut last_gen, mut last_switch, mut reads) = (0u64, None::<usize>, 0u32);
            while !done.load(Ordering::SeqCst) {
                let a = acked.load(Ordering::SeqCst);
                let file = persisted_file(&dir);
                reads += 1;
                for k in 0..a {
                    let id = format!("extra-{k}");
                    assert!(file.nodes.iter().any(|n| n.id == id), "acknowledged {id} missing at generation {}", file.generation);
                }
                assert!(file.generation >= last_gen, "generation went back: {} -> {}", last_gen, file.generation);
                last_gen = file.generation;
                if let Some(s) = file.focus.scenario_id.as_deref() {
                    let i: usize = s[1..].parse().unwrap();
                    let node = if i.is_multiple_of(2) { HW } else { VM };
                    assert_eq!(file.focus.active_node_id.as_deref(), Some(node), "focus and scenario from the same switch");
                    assert!(last_switch.is_none_or(|l| i >= l), "old focus resurrected: s{i} after s{}", last_switch.unwrap());
                    last_switch = Some(i);
                }
            }
            reads
        })
    };
    switcher.join().unwrap();
    committer.join().unwrap();
    done.store(true, Ordering::SeqCst);
    let reads = verifier.join().unwrap();
    assert!(reads > 0);

    registry.flush().unwrap();
    let file = persisted_file(dir.path());
    assert_eq!(file.nodes.len(), 2 + ADDS, "no registry change lost");
    assert_eq!(file.tokens.get(HW), Some(format!("tok-{}", (ADDS - 1) / 10 * 10).as_str()));
    let last = SWITCHES - 1;
    assert_eq!(file.focus.active_node_id.as_deref(), Some(if last.is_multiple_of(2) { HW } else { VM }));
    assert_eq!(file.focus.scenario_id, Some(format!("s{last}")));
    assert_eq!(file, registry.persisted(), "disk equals memory after the flush");
}

// ── Crash: SIGKILL the process while the writer is writing ──────────────────

const CRASH_DIR_ENV: &str = "OZMA_C31_CRASH_DIR";
const CRASH_NODES: [&str; 2] = [HW, VM];

/// The child half of `a_crash_mid_write_recovers_the_last_completed_write`.
/// Without the environment variable it does nothing. With it, it switches
/// focus in a tight loop (switch `i` goes to `CRASH_NODES[i % 2]` with
/// scenario `r{base}-s{i}`, so every switch is a change, even the first one
/// after a restart) and prints the generation before the first switch and
/// every durable generation it sees, until it is killed.
#[test]
fn crash_child_switch_loop() {
    let Ok(dir) = std::env::var(CRASH_DIR_ENV) else {
        return;
    };
    let registry = Arc::new(
        NodeRegistry::open(RegistryConfig::default(), Arc::new(NullSink), Some(StateFile::in_state_dir(std::path::Path::new(&dir))))
            .unwrap(),
    );
    let focus = FocusOwner::new(registry.clone(), Arc::new(focus::NoRouting));
    for id in CRASH_NODES {
        if registry.get(id).is_none() {
            registry.upsert(NodeRegistration { node: NodeInfo::new(id, "192.0.2.1"), api_token: String::new() }).unwrap();
        }
    }
    registry.flush().unwrap();
    let base = registry.persist_stats().generation;
    println!("start {base}");
    let mut durable = 0;
    let deadline = Instant::now() + Duration::from_secs(30);
    let mut i = 0usize;
    while Instant::now() < deadline {
        focus.activate(CRASH_NODES[i % 2], Some(&format!("r{base}-s{i}"))).unwrap();
        i += 1;
        let d = registry.persist_stats().durable_generation;
        if d != durable {
            durable = d;
            println!("durable {d}");
        }
    }
}

#[test]
fn a_crash_mid_write_recovers_the_last_completed_write() {
    use std::io::{BufRead, BufReader};
    use std::process::{Command, Stdio};

    let dir = tempfile::tempdir().unwrap();
    let state = StateFile::in_state_dir(dir.path());
    let mut recovered_generations = Vec::new();
    for round in 0..12u64 {
        let mut child = Command::new(std::env::current_exe().unwrap())
            .args(["crash_child_switch_loop", "--exact", "--nocapture", "--test-threads=1"])
            .env(CRASH_DIR_ENV, dir.path())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
        let base: u64 = loop {
            let line = lines.next().expect("child exited before starting").unwrap();
            // libtest prints "test crash_child_switch_loop ... " on the same line.
            if let Some((_, g)) = line.split_once("start ") {
                break g.trim().parse().unwrap();
            }
        };
        // Let it switch (and write) for a while, then kill it.
        let (tx, rx) = std::sync::mpsc::channel();
        let reader = std::thread::spawn(move || {
            for line in lines.map_while(Result::ok) {
                if let Some(g) = line.strip_prefix("durable ") {
                    let _ = tx.send(g.parse::<u64>().unwrap());
                }
            }
        });
        let mut seen_durable = 0;
        let until = Instant::now() + Duration::from_millis(20 + (round * 37) % 80);
        while Instant::now() < until {
            if let Ok(g) = rx.recv_timeout(Duration::from_millis(1)) {
                seen_durable = seen_durable.max(g);
            }
        }
        child.kill().unwrap(); // SIGKILL: no flush, the writer dies wherever it is
        child.wait().unwrap();
        reader.join().unwrap();
        while let Ok(g) = rx.try_recv() {
            seen_durable = seen_durable.max(g);
        }

        // Never torn: the file parses (atomic rename).
        let file = state.load().expect("valid state after a crash").expect("state file exists");
        assert!(file.generation >= seen_durable, "a completed write was lost: file {} < reported {}", file.generation, seen_durable);
        assert!(file.generation >= base);
        assert_eq!(file.nodes.iter().map(|n| n.id.as_str()).collect::<Vec<_>>(), CRASH_NODES, "registry intact");
        // The file is exactly the state of the switch it records.
        if file.generation > base {
            let i = file.generation - base - 1;
            assert_eq!(file.focus.active_node_id.as_deref(), Some(CRASH_NODES[(i % 2) as usize]));
            assert_eq!(file.focus.scenario_id, Some(format!("r{base}-s{i}")));
        }
        // Recovery: the registry opens with focus at the last saved node.
        let reg = NodeRegistry::open(RegistryConfig::default(), Arc::new(NullSink), Some(state.clone())).unwrap();
        assert_eq!(reg.focus(), file.focus);
        drop(reg);
        recovered_generations.push(file.generation);
    }
    let leftovers = std::fs::read_dir(state.path().parent().unwrap())
        .unwrap()
        .filter_map(Result::ok)
        .filter(|e| e.file_name().to_string_lossy().ends_with(".tmp"))
        .count();
    println!(
        "C3.1 crash: 12 SIGKILLs during switch bursts; recovered generations {recovered_generations:?}; \
         {leftovers} temporary files left by writes killed before their rename"
    );
}

#[tokio::test]
async fn failed_switches_are_not_latency_samples() {
    let f = fixture(false);
    let _ = f.focus.activate(GHOST, None);
    assert_eq!(f.focus.latency().count, 0);
}
