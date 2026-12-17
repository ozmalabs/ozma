// SPDX-License-Identifier: AGPL-3.0-only
//! Interop at contract ABI 1.3 (revisions 5 and 6) with Python workers on
//! the SDK's `ozma_capability` package (sdk-b2, ABI 1.3), over a real Unix
//! socket, against this host at 1.4:
//!
//! * a 1.3 worker negotiates 1.3 with a 1.4 core;
//! * a credential route's token reaches the Python handler only as
//!   `context.credential`;
//! * a Python fault code reaches a Rust caller at 1.3 and the edge, and is
//!   removed for a caller below 1.3;
//! * downgrades: against a core serving 1.1 or 1.2 the Python worker offers
//!   lower minors on the same connection, and its codes are not sent.
//!
//! Prints SKIP and passes when Python or the package is missing.

mod common;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use ozma_capability::capability::Capability;
use ozma_capability::context::{AuthMethod, Principal, PrincipalId, PrincipalKind};
use ozma_capability::fault::{Fault, FaultError};
use ozma_capability::host::{
    Authenticated, CallBody, CoreCall, CoreService, Host, HostConfig, HttpCall, HttpOutcome, ReplyBody, Ticket,
};
use ozma_capability::manifest::{ManifestDocument, Method};
use ozma_capability::scopes::Scope;
use ozma_capability::set::{CoreDescriptor, RoutePolicy};
use serde_json::{json, Value};

use common::{host_with, init_tracing, minimal, signed};

const WORKER: &str = r#"
import asyncio, json, sys
from ozma_capability import Capability, Fault

doc = json.load(open(sys.argv[1]))
# Pinned to 1.3 so a 1.4 SDK (B2.8) still exercises the 1.3 case.
cap = Capability(doc, abi={'major': 1, 'minor': 3})

@cap.rpc('org.ozma.controller.pyscene', 1, 'activate')
async def activate(request):
    raise Fault('conflict', 'node desk-1 is offline', code='scenario_node_offline')

@cap.http
async def http(exchange):
    rid = exchange.route['id'] if isinstance(exchange.route, dict) else exchange.route
    if rid == 'scene':
        raise Fault('conflict', 'node desk-1 is offline', code='scenario_node_offline')
    c = exchange.credential
    body = {'minor': exchange._session.minor, 'route': exchange.route,
            'credential': None if c is None else {'kind': c.kind, 'in': c.source, 'name': c.name, 'value': c.value},
            'headers': [list(h) for h in exchange.headers], 'repr': repr(c)}
    await exchange.respond(200, [('content-type', 'application/json')], json.dumps(body).encode())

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
        .args(["-c", "import ozma_capability.wire as w; assert w.ABI['minor'] >= 3"])
        .env("PYTHONPATH", &src)
        .status()
        .is_ok_and(|s| s.success());
    if !ok {
        eprintln!("SKIP: {} has no ABI 1.3 ozma_capability", py.display());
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
        if minor >= 2 {
            config.route_policy = RoutePolicy::from_value(&json!({
                "unauthenticated": {"pyscene": {"write_routes": ["enroll"]}},
                "credential_routes": {"pyscene": ["enroll"]}
            }))
            .unwrap();
        }
        let host = host_with(config, Arc::new(Core));
        host.serve_unix(dir.path().join("capabilities.sock")).unwrap();
        Self { py, src, dir, host }
    }

    fn spawn(&self, ticket: &Ticket, script: &Path, doc: &ManifestDocument) -> tokio::process::Child {
        let manifest = self.dir.path().join(format!("{}-{}.json", ticket.capability, ticket.generation));
        std::fs::write(&manifest, doc.to_value().to_string()).unwrap();
        let mut c = tokio::process::Command::new(&self.py);
        c.arg(script).arg(manifest).env("PYTHONPATH", &self.src).kill_on_drop(true);
        for (k, v) in self.host.launch_environment(ticket) {
            c.env(k, v);
        }
        c.spawn().unwrap()
    }

    fn script(&self) -> PathBuf {
        let p = self.dir.path().join("worker.py");
        std::fs::write(&p, WORKER).unwrap();
        p
    }
}

fn worker_manifest(minor: u32) -> Value {
    let mut m = minimal("pyscene");
    m["contract"] = json!({"major": 1, "minor": minor});
    m["implementation"] = json!("python-process");
    m["entrypoint"] = json!("worker:serve");
    m["provides"] = json!([{"contract": "org.ozma.controller.pyscene", "major": 1, "minor": 0}]);
    let mut routes = vec![json!({"id": "scene", "path": "/api/v1/scene", "methods": ["GET"], "scope": "read", "kind": "http"})];
    if minor >= 2 {
        routes.push(json!({"id": "enroll", "path": "/api/v1/scene/enroll", "methods": ["POST"], "auth": "none", "kind": "http",
            "credential": {"kind": "mesh_enrollment", "sources": [{"in": "header", "name": "authorization", "scheme": "bearer"}]}}));
    }
    m["routes"] = json!(routes);
    m["lifecycle"] = json!({"health_timeout_ms": 5000, "drain_timeout_ms": 200});
    m
}

fn caller_manifest() -> Value {
    let mut m = minimal("rcaller");
    m["contract"] = json!({"major": 1, "minor": 1});
    m["requires"] = json!([{"contract": "org.ozma.controller.pyscene", "major": 1, "min_minor": 0}]);
    m
}

fn http(method: Method, path: &str, headers: &[(&str, &str)], auth: bool) -> HttpCall {
    HttpCall {
        method,
        path: path.into(),
        query: String::new(),
        headers: headers.iter().map(|(n, v)| (n.to_string(), v.to_string())).collect(),
        body: CallBody::Empty,
        content_length: None,
        auth: auth.then(|| Authenticated {
            principal: Principal { kind: PrincipalKind::User, id: PrincipalId::new("alice").unwrap() },
            scopes: vec![Scope::Read],
            session: None,
            auth_method: Some(AuthMethod::Jwt),
        }),
        request_id: None,
        upgrade: false,
        client_cert: None,
    }
}

async fn wait_connected(host: &Host, cap: &str, generation: u64) {
    let until = Instant::now() + Duration::from_secs(20);
    while !host.connected(cap, generation) {
        assert!(Instant::now() < until, "{cap} generation {generation} never said hello");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

/// A 1.3 Python worker on a 1.4 host: negotiated 1.3, credential route,
/// fault codes relayed at 1.3 and removed below.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn python_worker_at_abi_1_3() {
    init_tracing();
    let Some((py, src)) = python() else { return };
    let env = Env::new(4, py, src);
    let script = env.script();
    let doc = signed(worker_manifest(3));
    let t = env.host.admit(&doc).unwrap();
    let _child = env.spawn(&t, &script, &doc);
    wait_connected(&env.host, "pyscene", t.generation).await;
    env.host.activate(&t).await.expect("worker activates");
    assert_eq!(env.host.negotiated_minor("pyscene", t.generation), Some(3));

    // Credential route: only context.credential, redacted in repr.
    let o = env.host.http(http(Method::Post, "/api/v1/scene/enroll", &[("authorization", "Bearer otp-9"), ("accept", "*/*")], false)).await;
    let HttpOutcome::Response { status: 200, body: ReplyBody::Bytes(b), .. } = o else { panic!("{o:?}") };
    let v: Value = serde_json::from_slice(&b).unwrap();
    assert_eq!(v["minor"], 3);
    assert_eq!(v["credential"], json!({"kind": "mesh_enrollment", "in": "header", "name": "authorization", "value": "otp-9"}));
    assert!(!v["headers"].to_string().contains("otp-9"), "{v}");
    assert!(!v["repr"].as_str().unwrap().contains("otp-9"), "{v}");

    // A Python fault code reaches the edge.
    match env.host.http(http(Method::Get, "/api/v1/scene", &[], true)).await {
        HttpOutcome::Coded(Fault::Conflict, code) => assert_eq!(code, "scenario_node_offline"),
        other => panic!("{other:?}"),
    }

    // ... and a Rust caller at 1.3 or 1.4, not one below 1.3.
    let tc = env.host.admit(&signed(caller_manifest())).unwrap();
    let caller = env.host.connect_in_process(&tc, Arc::new(Nothing)).await.unwrap();
    env.host.activate(&tc).await.unwrap();
    let e = caller.core.call("org.ozma.controller.pyscene", 1, "activate", json!({})).await.unwrap_err();
    assert_eq!((e.fault, e.code.as_deref()), (Fault::Conflict, Some("scenario_node_offline")));
    let mut old = caller_manifest();
    old["id"] = json!("rold");
    let to = env.host.admit(&signed(old)).unwrap();
    let older = env.host.connect_in_process_at(&to, Arc::new(Nothing), 2).await.unwrap();
    env.host.activate(&to).await.unwrap();
    assert_eq!(older.core.minor(), 2);
    let e = older.core.call("org.ozma.controller.pyscene", 1, "activate", json!({})).await.unwrap_err();
    assert_eq!((e.fault, e.code), (Fault::Conflict, None));
}

/// Downgrades: the 1.3 SDK against a core serving 1.1 and 1.2 negotiates
/// down on one connection (four hellos at most), and sends no code below
/// 1.3.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn python_worker_downgrades() {
    init_tracing();
    let Some((py, src)) = python() else { return };
    for core_minor in [1u32, 2] {
        let env = Env::new(core_minor, py.clone(), src.clone());
        let script = env.script();
        let doc = signed(worker_manifest(core_minor));
        let t = env.host.admit(&doc).unwrap();
        let _child = env.spawn(&t, &script, &doc);
        wait_connected(&env.host, "pyscene", t.generation).await;
        env.host.activate(&t).await.expect("worker activates");
        assert_eq!(env.host.negotiated_minor("pyscene", t.generation), Some(core_minor), "core at 1.{core_minor}");
        match env.host.http(http(Method::Get, "/api/v1/scene", &[], true)).await {
            HttpOutcome::Fault(Fault::Conflict) => {}
            other => panic!("core 1.{core_minor}: {other:?}"),
        }
        let tc = env.host.admit(&signed(caller_manifest())).unwrap();
        let caller = env.host.connect_in_process(&tc, Arc::new(Nothing)).await.unwrap();
        env.host.activate(&tc).await.unwrap();
        let e = caller.core.call("org.ozma.controller.pyscene", 1, "activate", json!({})).await.unwrap_err();
        assert_eq!((e.fault, e.code), (Fault::Conflict, None), "core 1.{core_minor}");
    }
}
