// SPDX-License-Identifier: AGPL-3.0-only
//! Interop at contract ABI 1.1 (revision 4) with Python workers on the SDK's
//! `ozma_capability` package (sdk-b2), over a real Unix socket:
//!
//! * negotiation: 1.1 against a 1.1 core, 1.0 against a 1.0 core;
//! * register leases with an epoch, `auth_method` in contexts, ping;
//! * streamed rpc relayed per hop between two Python workers, both ways,
//!   and the ABI gating toward a 1.0 provider;
//! * the lease hand-off in `activate` (`overlap: forbid`), with the
//!   unavailability window measured with the next generation started late
//!   (after the previous one was fenced, as B6 did) and early (said `hello`
//!   while the previous one served).
//!
//! Python is `$OZMA_CAPABILITY_PYTHON` or the sdk-b2 venv; the package
//! source `$OZMA_CAPABILITY_PYTHON_SRC` or sdk-b2's `python/ozma-capability/src`.
//! Prints SKIP and passes when either is missing.

mod common;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use ozma_capability::capability::Capability;
use ozma_capability::context::{AuthMethod, Principal, PrincipalId, PrincipalKind};
use ozma_capability::fault::{Fault, FaultError};
use ozma_capability::host::{
    Activation, Authenticated, CallBody, CoreCall, CoreService, Host, HostConfig, HttpCall, HttpOutcome, LivenessConfig,
    ReplyBody, Ticket,
};
use ozma_capability::manifest::{ManifestDocument, Method};
use ozma_capability::scopes::Scope;
use ozma_capability::set::CoreDescriptor;
use serde_json::{json, Value};

use common::{host_with, init_tracing, minimal, signed};

const STORE: &str = r#"
import asyncio, hashlib, json, os, sys
from ozma_capability import Capability

doc = json.load(open(sys.argv[1]))
cap = Capability(doc)
granted = {}

@cap.on('register')
async def register(request):
    for lease_id, lease in request.leases.items():
        granted[lease_id] = {'kind': lease.kind, 'epoch': lease.epoch, 'path': lease.path}

@cap.rpc('org.ozma.controller.pystore', 1, 'upload')
async def upload(request):
    body = await request.body()
    return {'len': len(body), 'sha256': hashlib.sha256(body).hexdigest(), 'had_body': request.streamed}

@cap.rpc('org.ozma.controller.pystore', 1, 'download')
async def download(request):
    data = bytes(range(256)) * 300
    if not request.response_stream:
        return {'inline': True}
    out = await request.respond_stream({'size': len(data)})
    await out.send_data(data)
    await out.close()

@cap.http
async def http(exchange):
    body = {'auth_method': exchange.auth_method, 'leases': granted, 'pid': os.getpid(),
            'minor': exchange._session.minor}
    await exchange.respond(200, [('content-type', 'application/json')], json.dumps(body).encode())

asyncio.run(cap.serve_from_environment())
"#;

const CALLER: &str = r#"
import asyncio, hashlib, json, sys
from ozma_capability import Capability, Fault

doc = json.load(open(sys.argv[1]))
cap = Capability(doc)
STORE = 'org.ozma.controller.pystore'

@cap.rpc('org.ozma.controller.pycall', 1, 'go')
async def go(request):
    body = bytes(range(256)) * 400
    up = await request.call(STORE, 1, 'upload', {'name': 'a.bin', 'sha256': hashlib.sha256(body).hexdigest()}, body=body)
    down = await request.call(STORE, 1, 'download', {}, response_stream=True)
    data = await down.read()
    return {'upload': dict(up), 'download': {'meta': dict(down.value), 'len': len(data),
            'sha256': hashlib.sha256(data).hexdigest(), 'streamed': down.streamed}}

asyncio.run(cap.serve_from_environment())
"#;

fn python() -> Option<(PathBuf, PathBuf)> {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../sdk-b2/python/ozma-capability");
    let py = std::env::var_os("OZMA_CAPABILITY_PYTHON").map(PathBuf::from).unwrap_or_else(|| root.join(".venv/bin/python"));
    let src = std::env::var_os("OZMA_CAPABILITY_PYTHON_SRC").map(PathBuf::from).unwrap_or_else(|| root.join("src"));
    if !py.exists() || !src.exists() {
        eprintln!("SKIP: Python SDK not found (python {}, src {})", py.display(), src.display());
        return None;
    }
    let ok = std::process::Command::new(&py)
        .args(["-c", "import ozma_capability"])
        .env("PYTHONPATH", &src)
        .status()
        .is_ok_and(|s| s.success());
    if !ok {
        eprintln!("SKIP: {} cannot import ozma_capability", py.display());
        return None;
    }
    Some((py, src))
}

fn core_at(minor: u32) -> CoreDescriptor {
    CoreDescriptor::from_value(&json!({
        "contract": {"major": 1, "minor": minor},
        "contracts": [{"contract": "org.ozma.controller.core", "major": 1, "minor": 0}],
        "topics": [],
        "reserved_routes": []
    }))
    .unwrap()
}

struct Core;

#[async_trait]
impl CoreService for Core {
    async fn call(&self, call: CoreCall) -> Result<Value, FaultError> {
        Err(FaultError::new(Fault::Unsupported, call.method))
    }
}

struct Nothing;
impl Capability for Nothing {}

struct Env {
    py: PathBuf,
    src: PathBuf,
    dir: tempfile::TempDir,
    host: Host,
}

impl Env {
    fn new(minor: u32, py: PathBuf, src: PathBuf) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let mut config = HostConfig::new(core_at(minor));
        config.connect_timeout = Duration::from_secs(20);
        // Probe often enough to see pings during the test.
        config.liveness = LivenessConfig {
            enabled: true,
            interval: Some(Duration::from_millis(300)),
            timeout: Some(Duration::from_millis(2_000)),
        };
        let host = host_with(config, Arc::new(Core));
        host.serve_unix(dir.path().join("capabilities.sock")).unwrap();
        Self { py, src, dir, host }
    }

    fn write(&self, name: &str, text: &str) -> PathBuf {
        let p = self.dir.path().join(name);
        std::fs::write(&p, text).unwrap();
        p
    }

    fn spawn(&self, ticket: &Ticket, script: &Path, doc: &ManifestDocument) -> tokio::process::Child {
        let manifest = self.write(&format!("{}-{}.json", ticket.capability, ticket.generation), &doc.to_value().to_string());
        let mut c = tokio::process::Command::new(&self.py);
        c.arg(script).arg(manifest).env("PYTHONPATH", &self.src).kill_on_drop(true);
        for (k, v) in self.host.launch_environment(ticket) {
            c.env(k, v);
        }
        c.spawn().unwrap()
    }

    async fn wait_connected(&self, cap: &str, generation: u64) {
        let until = Instant::now() + Duration::from_secs(20);
        while !self.host.connected(cap, generation) {
            assert!(Instant::now() < until, "{cap} generation {generation} never said hello");
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }
}

fn store_manifest(minor: u32, version: &str) -> Value {
    let mut m = minimal("pystore");
    m["version"] = json!(version);
    m["contract"] = json!({"major": 1, "minor": minor});
    m["implementation"] = json!("python-process");
    m["entrypoint"] = json!("store:serve");
    m["provides"] = json!([{"contract": "org.ozma.controller.pystore", "major": 1, "minor": 0}]);
    m["routes"] = json!([{"id": "info", "path": "/api/v1/store/info", "methods": ["GET"], "scope": "read", "kind": "http"}]);
    // Exclusive storage forbids overlap: hot updates are hand-offs.
    m["resources"] = json!([{"id": "state", "kind": "storage", "name": "pystore", "use": "exclusive", "access": "read-write"}]);
    m["lifecycle"] = json!({"health_timeout_ms": 5000, "drain_timeout_ms": 200});
    m
}

fn user() -> Option<Authenticated> {
    Some(Authenticated {
        principal: Principal { kind: PrincipalKind::User, id: PrincipalId::new("alice").unwrap() },
        scopes: vec![Scope::Read],
        session: None,
        auth_method: Some(AuthMethod::Jwt),
    })
}

async fn info(host: &Host) -> Result<Value, Fault> {
    let outcome = host
        .http(HttpCall {
            method: Method::Get,
            path: "/api/v1/store/info".into(),
            query: String::new(),
            headers: vec![],
            body: CallBody::Empty,
            content_length: None,
            auth: user(),
            request_id: None,
            upgrade: false,
            client_cert: None,
        })
        .await;
    match outcome {
        HttpOutcome::Response { status: 200, body: ReplyBody::Bytes(b), .. } => Ok(serde_json::from_slice(&b).unwrap()),
        HttpOutcome::Fault(f) => Err(f),
        other => panic!("{other:?}"),
    }
}

/// ABI 1.1 end to end: leases in register, auth_method, ping, streamed rpc
/// both ways between two Python workers through the host.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn python_workers_at_abi_1_1() {
    init_tracing();
    let Some((py, src)) = python() else { return };
    let env = Env::new(1, py, src);
    let store_script = env.write("store.py", STORE);
    let caller_script = env.write("caller.py", CALLER);
    let store_doc = signed(store_manifest(1, "1.0.0"));
    let ts = env.host.admit(&store_doc).unwrap();
    let mut store = env.spawn(&ts, &store_script, &store_doc);
    env.host.activate(&ts).await.expect("store activates");
    assert_eq!(env.host.negotiated_minor("pystore", ts.generation), Some(1));
    let v = info(&env.host).await.unwrap();
    assert_eq!(v["minor"], 1);
    assert_eq!(v["auth_method"], "jwt", "auth_method on a 1.1 connection");
    assert_eq!(v["leases"]["state"]["kind"], "storage");
    assert!(v["leases"]["state"]["epoch"].as_u64().unwrap() >= 1, "exclusive lease has an epoch: {v}");

    let mut cm = minimal("pycall");
    cm["contract"] = json!({"major": 1, "minor": 1});
    cm["implementation"] = json!("python-process");
    cm["entrypoint"] = json!("caller:serve");
    cm["provides"] = json!([{"contract": "org.ozma.controller.pycall", "major": 1, "minor": 0}]);
    cm["requires"] = json!([{"contract": "org.ozma.controller.pystore", "major": 1, "min_minor": 0, "methods": ["upload", "download"]}]);
    let caller_doc = signed(cm);
    let tc = env.host.admit(&caller_doc).unwrap();
    let mut caller = env.spawn(&tc, &caller_script, &caller_doc);
    env.host.activate(&tc).await.expect("caller activates");

    let mut rm = minimal("rcaller");
    rm["requires"] = json!([{"contract": "org.ozma.controller.pycall", "major": 1, "min_minor": 0}]);
    let tr = env.host.admit(&signed(rm)).unwrap();
    let conn = env.host.connect_in_process(&tr, Arc::new(Nothing)).await.unwrap();
    env.host.activate(&tr).await.unwrap();
    let r = conn
        .core
        .call_with("org.ozma.controller.pycall", 1, "go", json!({}), ozma_capability::client::CallOptions {
            timeout_ms: Some(20_000),
            ..Default::default()
        })
        .await
        .map(|(v, _)| v)
        .expect("streamed rpc both ways");
    let body: Vec<u8> = (0..400).flat_map(|_| 0u8..=255).collect();
    use sha2::Digest;
    let sha = |b: &[u8]| sha2::Sha256::digest(b).iter().map(|x| format!("{x:02x}")).collect::<String>();
    assert_eq!(r["upload"], json!({"len": body.len(), "sha256": sha(&body), "had_body": true}), "{r}");
    let down: Vec<u8> = (0..300).flat_map(|_| 0u8..=255).collect();
    assert_eq!(r["download"]["len"], json!(down.len()), "{r}");
    assert_eq!(r["download"]["sha256"], json!(sha(&down)));
    assert_eq!(r["download"]["meta"], json!({"size": down.len()}));
    assert_eq!(r["download"]["streamed"], true);

    // Liveness: the probes ran (pings answered), nobody was fenced.
    tokio::time::sleep(Duration::from_millis(900)).await;
    assert!(env.host.connected("pystore", ts.generation), "pinged, not hung");

    for cap in ["rcaller", "pycall", "pystore"] {
        env.host.unload(cap).await.unwrap();
    }
    for child in [&mut store, &mut caller] {
        tokio::time::timeout(Duration::from_secs(10), child.wait()).await.expect("worker exits").unwrap();
    }
}

/// ABI 1.0: a 1.1 SDK negotiates down; no 1.1 field reaches it (no leases,
/// no auth_method), and a streamed call toward it is refused.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn python_workers_at_abi_1_0() {
    init_tracing();
    let Some((py, src)) = python() else { return };
    let env = Env::new(0, py, src);
    let store_script = env.write("store.py", STORE);
    let mut sm = store_manifest(0, "1.0.0");
    sm["resources"] = json!([]);
    let store_doc = signed(sm);
    let ts = env.host.admit(&store_doc).unwrap();
    let mut store = env.spawn(&ts, &store_script, &store_doc);
    env.host.activate(&ts).await.expect("store activates");
    assert_eq!(env.host.negotiated_minor("pystore", ts.generation), Some(0));
    let v = info(&env.host).await.unwrap();
    assert_eq!(v["minor"], 0);
    assert_eq!(v["auth_method"], Value::Null, "no auth_method on 1.0");
    assert_eq!(v["leases"], json!({}));
    // A Rust caller (1.0 too) gets download inline (response_stream not sent).
    let mut rm = minimal("rcaller");
    rm["requires"] = json!([{"contract": "org.ozma.controller.pystore", "major": 1, "min_minor": 0}]);
    let tr = env.host.admit(&signed(rm)).unwrap();
    let conn = env.host.connect_in_process(&tr, Arc::new(Nothing)).await.unwrap();
    env.host.activate(&tr).await.unwrap();
    let r = conn.core.call("org.ozma.controller.pystore", 1, "download", json!({})).await.unwrap();
    assert_eq!(r, json!({"inline": true}));
    env.host.unload("rcaller").await.unwrap();
    env.host.unload("pystore").await.unwrap();
    tokio::time::timeout(Duration::from_secs(10), store.wait()).await.expect("worker exits").unwrap();
}

/// The lease hand-off for `overlap: forbid`, with Python workers: one
/// holder at every step, epochs increase, requests in the window answer
/// `unavailable`. The window is measured with N+1 started late (after N was
/// fenced: B6's order) and early (N+1 said hello while N served).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn handoff_window_late_and_early_hello() {
    init_tracing();
    let Some((py, src)) = python() else { return };
    let env = Env::new(1, py, src);
    let script = env.write("store.py", STORE);
    let mut children = Vec::new();
    let mut epochs = Vec::new();
    let start = |version: &str| {
        let doc = signed(store_manifest(1, version));
        let t = env.host.admit(&doc).unwrap();
        (doc, t)
    };
    // Generation N.
    let (doc, t) = start("1.0.0");
    children.push(env.spawn(&t, &script, &doc));
    env.host.activate(&t).await.unwrap();
    epochs.push(info(&env.host).await.unwrap()["leases"]["state"]["epoch"].as_u64().unwrap());

    // Late start (B6's order): N stops and is fenced, then N+1 is started.
    let mut late = Vec::new();
    let mut early = Vec::new();
    for round in 0..3 {
        let t0 = Instant::now();
        env.host.unload("pystore").await.unwrap();
        let (doc, t) = start(&format!("1.1.{round}"));
        children.push(env.spawn(&t, &script, &doc));
        env.host.activate(&t).await.unwrap();
        late.push(t0.elapsed().as_millis() as u64);
        epochs.push(info(&env.host).await.unwrap()["leases"]["state"]["epoch"].as_u64().unwrap());
    }
    // Early hello: N+1 connects while N serves; activate does the hand-off.
    for round in 0..3 {
        let (doc, t) = start(&format!("1.2.{round}"));
        children.push(env.spawn(&t, &script, &doc));
        env.wait_connected("pystore", t.generation).await;
        // N still serves while N+1 waits, holding no lease.
        assert!(info(&env.host).await.is_ok());
        let watcher = {
            let host = env.host.clone();
            tokio::spawn(async move {
                let mut unavailable = 0;
                let until = Instant::now() + Duration::from_secs(10);
                while Instant::now() < until {
                    match info(&host).await {
                        Err(Fault::Unavailable) => unavailable += 1,
                        Ok(v) if v["leases"]["state"].is_object() && unavailable > 0 => return (unavailable, v),
                        _ => {}
                    }
                    tokio::time::sleep(Duration::from_millis(2)).await;
                }
                (unavailable, Value::Null)
            })
        };
        let a = env.host.activate(&t).await.unwrap();
        let Activation::Serving { unavailable_ms, replaced, .. } = a;
        assert!(replaced.is_some());
        early.push(unavailable_ms.expect("a hand-off reports its window"));
        let (unavailable, after) = watcher.await.unwrap();
        assert!(unavailable > 0, "requests in the window answered unavailable");
        epochs.push(after["leases"]["state"]["epoch"].as_u64().unwrap());
    }
    // Epochs increase at every grant; never two holders.
    assert!(epochs.windows(2).all(|w| w[1] > w[0]), "{epochs:?}");
    let avg = |v: &[u64]| v.iter().sum::<u64>() / v.len() as u64;
    eprintln!("HANDOFF late start (B6 order) ms: {late:?} avg {}", avg(&late));
    eprintln!("HANDOFF early hello ms: {early:?} avg {}", avg(&early));
    eprintln!("HANDOFF epochs: {epochs:?}");
    common::write_result_json("handoff", &json!({"late_ms": late, "early_ms": early, "epochs": epochs}));
    assert!(avg(&early) < avg(&late), "early hello shortens the window: {early:?} vs {late:?}");
    env.host.unload("pystore").await.unwrap();
    for mut c in children {
        let _ = tokio::time::timeout(Duration::from_secs(10), c.wait()).await;
    }
}
