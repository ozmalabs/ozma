// SPDX-License-Identifier: AGPL-3.0-only
//! C8: the integrated core's mDNS (DISC-MDNS-CORE), live inside a private
//! network namespace (`unshare -rn`, loopback with multicast): nothing binds
//! 5353 or sends multicast on a host interface, nothing binds 7380.
//!
//! * Python zeroconf announces fake nodes; the core registers them
//!   (`registration_source: mdns`), a goodbye removes one (`reason:
//!   removed`), and a node that vanishes without one (SRV and A with a
//!   2 s TTL, process killed) is evicted by the registry's NODE-LIVENESS sweep (`reason:
//!   evicted`).
//! * The core announces this controller with the legacy ID of its
//!   controller identity key and a signature from the C4 key store, which
//!   the key store's own verifier and Python (PyNaCl) both accept.
//! * A capability calls `mdns.browse` (one-shot and `watch`) through the
//!   host and receives `mdns.service_changed`; both are valid against the
//!   proposed delta schema; its watch goes when it unloads; without the core
//!   mDNS the method is `unavailable`.

use std::collections::BTreeMap;
use std::net::{IpAddr, Ipv4Addr};
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use async_trait::async_trait;
use base64::Engine as _;
use ozma_capability::capability::{Capability, Cx, EventDelivery, HandlerError};
use ozma_capability::client::{CapabilityRuntime, CoreClient};
use ozma_capability::wire::Phase;
use ozma_capability::host::{Host, HostConfig};
use ozma_capability::manifest::ManifestDocument;
use ozma_capability::signing::{sign_with_seed, ManifestKey, ManifestVerifier};
use ozma_capability::Fault;
use ozma_controller::core_mdns::{CoreMdns, KeySigner, MdnsSettings, TOPIC_MDNS_SERVICE_CHANGED};
use ozma_controller::core_service::{ControllerCore, CoreParts};
use ozma_controller_keystore::signing::CoreKey;
use ozma_controller_mdns::announce;
use ozma_controller_mdns::{AnnounceConfig, BindOptions, MdnsConfig};
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

const SEED: [u8; 32] = [13; 32];
const KEY_ID: &str = "c8-test";
const CORE: &str = "org.ozma.controller.core";
const NETNS_ENV: &str = "OZMA_C8_NETNS";
const CTRL: &str = "_ozma-ctrl._tcp.local.";

fn netns(test: &str) -> bool {
    if std::env::var(NETNS_ENV).as_deref() == Ok("1") {
        return true;
    }
    let exe = std::env::current_exe().unwrap();
    let script = "set -e; ip link set lo up; ip link set lo multicast on; ip route add 224.0.0.0/4 dev lo; exec \"$0\" \"$@\"";
    let status = std::process::Command::new("unshare")
        .args(["-rn", "sh", "-c", script])
        .arg(&exe)
        .args([test, "--exact", "--nocapture", "--test-threads=1"])
        .env(NETNS_ENV, "1")
        .status()
        .expect("unshare -rn is required for the C8 mDNS tests");
    assert!(status.success(), "{test} failed inside the private network namespace");
    false
}

fn helper() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../ozma-controller-mdns/tests/support/zc_helper.py")
}

fn python() -> String {
    std::env::var("OZMA_MDNS_TEST_PYTHON").unwrap_or_else(|_| "python3".into())
}

struct PyAdvertiser {
    child: tokio::process::Child,
    stdin: Option<tokio::process::ChildStdin>,
    stdout: tokio::io::Lines<BufReader<tokio::process::ChildStdout>>,
}

impl PyAdvertiser {
    async fn start(services: &Value) -> Self {
        let mut child = tokio::process::Command::new(python())
            .arg(helper())
            .arg("advertise")
            .arg(services.to_string())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .expect("python3 with zeroconf");
        let stdin = child.stdin.take();
        let mut stdout = BufReader::new(child.stdout.take().unwrap()).lines();
        let line = tokio::time::timeout(Duration::from_secs(30), stdout.next_line()).await.unwrap().unwrap();
        assert_eq!(line.as_deref(), Some("ready"));
        Self { child, stdin, stdout }
    }

    async fn withdraw(&mut self, instance: &str) {
        let s = self.stdin.as_mut().unwrap();
        s.write_all(format!("withdraw {instance}\n").as_bytes()).await.unwrap();
        s.flush().await.unwrap();
        assert_eq!(self.stdout.next_line().await.unwrap(), Some(format!("withdrawn {instance}")));
    }

    /// SIGKILL: no goodbye.
    async fn kill(mut self) {
        self.child.kill().await.unwrap();
    }
}

async fn py_browse(types: &[&str], seconds: f64) -> serde_json::Map<String, Value> {
    let out = tokio::process::Command::new(python())
        .arg(helper())
        .arg("browse")
        .arg(serde_json::to_string(types).unwrap())
        .arg(seconds.to_string())
        .output()
        .await
        .unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    serde_json::from_slice::<Value>(&out.stdout).unwrap().as_object().cloned().unwrap()
}

fn node(id: &str, ttl: Option<u32>) -> Value {
    let mut v = json!({"type": "_ozma._udp.local.", "instance": format!("{id}._ozma._udp.local."), "address": "127.0.0.1", "port": 7331,
        "txt": {"proto_major": "1", "proto_minor": "0", "role": "compute", "hw": "c8-fake", "fw": "1.0", "cap": "hid,video",
                "api_port": "7382", "machine_class": "server"}});
    if let Some(t) = ttl {
        // SRV and A only: the PTR (4500 s) outlives the stale window, so the
        // browser reports no removal and only the registry's sweep acts.
        v["host_ttl"] = json!(t);
    }
    v
}

fn peer(id: &str, port: u16) -> Value {
    json!({"type": CTRL, "instance": format!("{id}.{CTRL}"), "address": "127.0.0.1", "port": port,
           "txt": {"api_port": port.to_string(), "controller_id": id, "version": "1", "mesh_transports": "wg,quic"}})
}

/// A capability that browses peers and records what the core publishes.
#[derive(Default)]
struct Watcher {
    core: Mutex<Option<CoreClient>>,
    events: Mutex<Vec<(String, Value)>>,
}

#[async_trait]
impl Capability for Watcher {
    async fn lifecycle(&self, _phase: Phase, cx: &Cx) -> Result<Option<String>, HandlerError> {
        self.core.lock().unwrap().get_or_insert_with(|| cx.core.clone());
        Ok(None)
    }

    async fn event(&self, event: EventDelivery, _cx: Cx) -> Result<(), HandlerError> {
        self.events.lock().unwrap().push((event.topic.clone(), Value::Object(event.data)));
        Ok(())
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

fn manifest() -> Value {
    json!({
        "id": "peerwatch", "version": "1.0.0", "contract": {"major": 1, "minor": 4},
        "implementation": "rust-inproc", "origin": {"kind": "in-tree"}, "entrypoint": "peerwatch",
        "provides": [{"contract": "org.ozma.controller.peerwatch", "major": 1, "minor": 0}],
        "requires": [{"contract": CORE, "major": 1, "min_minor": 0, "methods": ["mdns.browse", "nodes.get"]}],
        "routes": [],
        "events": {"publish": [], "subscribe": [
            {"topic": TOPIC_MDNS_SERVICE_CHANGED, "major": 1},
            {"topic": "org.ozma.controller.core.node.removed", "major": 1},
            {"topic": "org.ozma.controller.core.node.registered", "major": 1}
        ]},
        "resources": [],
        "dispatch": {"template": {"id": "controller.peerwatch", "revision": "1"}, "instance_key": "singleton"},
        "lifecycle": {"health_timeout_ms": 2000, "drain_timeout_ms": 500}
    })
}

fn verifier() -> ManifestVerifier {
    let mut doc = sign(manifest());
    doc.signatures.clear();
    let pk = sign_with_seed(&mut doc, "ml-dsa-65", KEY_ID, &SEED).unwrap();
    ManifestVerifier::default_policy(&[ManifestKey { algorithm: "ml-dsa-65".into(), key_id: KEY_ID.into(), public_key: pk }]).unwrap()
}

async fn wait_for<F: Fn() -> bool>(what: &str, secs: u64, f: F) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(secs);
    while !f() {
        assert!(tokio::time::Instant::now() < deadline, "timed out waiting for {what}");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

fn check(def: &str, v: &Value) {
    if let Some(Err(e)) = ozma_controller::contract::schema().check(def, v) {
        panic!("{def}: {e}: {v}");
    }
    assert!(ozma_controller::contract::schema().has(def), "{def}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn core_mdns_feeds_the_registry_announces_signed_and_serves_browse() {
    if !netns("core_mdns_feeds_the_registry_announces_signed_and_serves_browse") {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let ctl = dir.path().join("ctl");
    let state = dir.path().join("state");
    std::fs::create_dir_all(&ctl).unwrap();
    std::fs::create_dir_all(&state).unwrap();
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
    let nodes = ozma_controller::node_gateway::NodeAccess::new(setup.nodes.registry.clone(), host_cell.clone()).unwrap();
    let core = ControllerCore::build(CoreParts {
        setup: &setup,
        host: host_cell.clone(),
        state_dir: &state,
        controller_dir: &ctl,
        plan_settings: BTreeMap::new(),
        plan_leases: BTreeMap::new(),
        nodes,
        api_port: Some(7380),
        host_routes: BTreeMap::new(),
    })
    .unwrap();
    let host = Host::new(HostConfig::new(ozma_controller::legacy::core_descriptor()), verifier(), core.clone());
    let _ = host_cell.set(host.clone());
    core.attach(&host);
    let ticket = host.admit(&sign(manifest())).unwrap();
    let generation = ticket.generation;
    let watcher = Arc::new(Watcher::default());
    let runtime = CapabilityRuntime::with_rules(ticket.manifest.clone(), watcher.clone(), host.config().rules.clone());
    host.attach_runtime(&ticket, runtime);
    host.activate(&ticket).await.unwrap();
    let client = watcher.core.lock().unwrap().clone().expect("bound");
    let call = |method: &'static str, args: Value| {
        let c = client.clone();
        async move { c.call(CORE, 1, method, args).await }
    };

    // Without the core's mDNS: unavailable.
    let e = call("mdns.browse", json!({"service_type": CTRL})).await.unwrap_err();
    assert_eq!(e.fault, Fault::Unavailable, "{e:?}");

    let mut nodes_py = PyAdvertiser::start(&json!([node("c8-full", None)])).await;
    let doomed = PyAdvertiser::start(&json!([node("c8-doomed", Some(2))])).await;
    let mut peers_py = PyAdvertiser::start(&json!([peer("peer-a", 7381), peer("peer-b", 7382)])).await;

    let settings = MdnsSettings {
        config: MdnsConfig {
            bind: BindOptions { v4: Some(vec![Ipv4Addr::LOCALHOST]), v6: None, port: 5353 },
            requery_interval: Duration::from_secs(1),
            announce: Some(AnnounceConfig::new(7380, String::new(), vec![IpAddr::V4(Ipv4Addr::LOCALHOST)])),
            ..Default::default()
        },
    };
    let registry = setup.nodes.registry.clone();
    let mdns = CoreMdns::start(settings, registry.clone(), setup.keys.clone(), host_cell.clone()).await.unwrap();
    let _ = core.mdns.set(mdns.clone());

    // ── Node feed into the registry.
    let full = "c8-full._ozma._udp.local.";
    let doomed_id = "c8-doomed._ozma._udp.local.";
    wait_for("mDNS nodes registered", 15, || registry.get(full).is_some() && registry.get(doomed_id).is_some()).await;
    let view = call("nodes.get", json!({"node_id": full})).await.unwrap();
    assert_eq!(view["registration_source"], "mdns", "{view}");
    assert_eq!((view["host"].clone(), view["port"].clone(), view["api_port"].clone()), (json!("127.0.0.1"), json!(7331), json!(7382)));
    assert_eq!(view["machine_class"], "server");

    // Vanished without a goodbye (host records' TTL 2 s, killed): the feed
    // can no longer resolve it, so it stops refreshing it, and the registry
    // evicts it after two requery intervals.
    doomed.kill().await;
    let r = registry.clone();
    wait_for("NODE-LIVENESS eviction", 20, move || {
        let _ = r.evict_stale(1.0);
        r.get(doomed_id).is_none()
    })
    .await;
    // The live node was refreshed by the feed meanwhile.
    assert!(registry.get(full).is_some(), "the announced node stays");
    // Goodbye: removed.
    nodes_py.withdraw(full).await;
    wait_for("goodbye removal", 10, || registry.get(full).is_none()).await;
    let removed: Vec<Value> = watcher
        .events
        .lock()
        .unwrap()
        .iter()
        .filter(|(t, _)| t.ends_with(".node.removed"))
        .map(|(_, d)| d.clone())
        .collect();
    assert!(removed.contains(&json!({"node_id": doomed_id, "reason": "evicted"})), "{removed:?}");
    assert!(removed.contains(&json!({"node_id": full, "reason": "removed"})), "{removed:?}");

    // ── The signed announcement.
    let pk = setup.keys.public_key(CoreKey::ControllerIdentity).unwrap();
    let ann = mdns.service.announcement().unwrap();
    let id = announce::legacy_controller_id(&pk);
    assert_eq!(ann.instance, format!("{id}.{CTRL}"));
    let info = call("mdns.browse", json!({"service_type": "_ozma._udp.local.", "timeout_ms": 100})).await.unwrap();
    check("rpc.mdns.browse.response", &info);
    // The key store's verifier over the exact payload.
    let txt_sig = ann.txt.iter().find_map(|t| t.strip_prefix(b"id_sig=")).unwrap();
    let sig: [u8; 64] = base64::engine::general_purpose::STANDARD.decode(txt_sig).unwrap().try_into().unwrap();
    let payload = announce::payload(&ann.instance, &ann.host, ann.port, &ann.txt);
    assert!(ozma_controller_keystore::signing::verify(&pk, &KeySigner::domain(&payload), &sig));
    let v = announce::verify(&ann.instance, &ann.host, ann.port, &ann.txt).unwrap().unwrap();
    assert!(v.id_matches_key);
    assert_eq!(v.key_id, core.info.controller_id, "id_kid is controller.info.controller_id");
    // Python browses it and checks the signature itself.
    let seen = py_browse(&[CTRL], 3.0).await;
    let ours = seen.get(&ann.instance).unwrap_or_else(|| panic!("{} not in {seen:?}", ann.instance));
    assert_eq!(ours["signature"]["ok"], true, "{ours}");
    assert_eq!(ours["signature"]["id_matches_key"], true);
    assert_eq!(ours["properties"]["controller_id"], id);
    assert_eq!(ours["port"], 7380);

    // ── mdns.browse and mdns.service_changed for a capability.
    let r = call("mdns.browse", json!({"service_type": CTRL, "timeout_ms": 1500, "watch": true})).await.unwrap();
    check("rpc.mdns.browse.response", &r);
    let mut got: Vec<String> = r["services"].as_array().unwrap().iter().map(|s| s["instance"].as_str().unwrap().to_string()).collect();
    got.sort();
    assert_eq!(got, [format!("peer-a.{CTRL}"), format!("peer-b.{CTRL}")], "the core's own announcement is left out");
    assert_eq!(r["watching"], json!([CTRL]));
    let bad = call("mdns.browse", json!({"service_type": "_x._tcp.example."})).await.unwrap_err();
    assert_eq!(bad.fault, Fault::InvalidRequest);
    peers_py.withdraw(&format!("peer-b.{CTRL}")).await;
    let changes = || -> Vec<Value> {
        watcher.events.lock().unwrap().iter().filter(|(t, _)| t == TOPIC_MDNS_SERVICE_CHANGED).map(|(_, d)| d.clone()).collect()
    };
    wait_for("mdns.service_changed removed", 10, || changes().iter().any(|c| c["change"] == "removed")).await;
    for c in changes() {
        check("event.org.ozma.controller.core.mdns.service_changed", &c);
        assert_ne!(c["instance"], json!(ann.instance));
    }
    assert!(changes().contains(&json!({"service_type": CTRL, "instance": format!("peer-b.{CTRL}"), "change": "removed"})));
    assert!(changes().iter().any(|c| c["change"] == "added" && c["instance"] == format!("peer-a.{CTRL}") && c["service"]["port"] == 7381));

    // The watch belongs to the generation: gone once it unloads.
    assert_eq!(mdns.service.watched().into_iter().collect::<Vec<_>>(), [CTRL.to_string()]);
    host.unload("peerwatch").await.unwrap();
    core.sweep();
    assert!(mdns.service.watched().is_empty(), "generation {generation} unloaded");

    mdns.stop().await;
    let seen = py_browse(&[CTRL], 2.0).await;
    assert!(!seen.contains_key(&ann.instance), "withdrawn at stop: {seen:?}");
}
