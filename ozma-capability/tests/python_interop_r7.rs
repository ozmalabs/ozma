// SPDX-License-Identifier: AGPL-3.0-only
//! Interop at contract ABI 1.4 with Python workers on the B2.8
//! `ozma_capability` (sdk-b28, ABI 1.4), over a real Unix socket, against
//! this host (added in INT-2). The SDK is `../../sdk-b28/python/ozma-capability`
//! unless `OZMA_CAPABILITY_PYTHON_R7` and `OZMA_CAPABILITY_PYTHON_SRC_R7`
//! name another; without one the tests skip. `python_interop_r6.rs` keeps
//! the 1.3 case against sdk-b2.
//!
//! * a 1.4 worker negotiates 1.4 with a 1.4 core, and its `browser_session:
//!   optional` routes get the session reference, `auth_failed` or nothing;
//! * a 1.3 manifest on the 1.4 SDK negotiates 1.4 on a 1.4 core (the SDK
//!   offers its own ABI first) and 1.3, 1.2, 1.1 on older cores;
//! * fault codes pass at 1.4 and are removed below 1.3.

mod common;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use ozma_capability::capability::Capability;
use ozma_capability::edge_rules::{SessionRecord, SessionStore};
use ozma_capability::fault::{Fault, FaultError};
use ozma_capability::host::{CallBody, CoreCall, CoreService, Host, HostConfig, HttpCall, HttpOutcome, ReplyBody, Ticket};
use ozma_capability::manifest::{ManifestDocument, Method};
use ozma_capability::scopes::Scope;
use ozma_capability::set::{CoreDescriptor, RoutePolicy};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use common::{host_with, init_tracing, minimal, signed};

const WORKER: &str = r#"
import asyncio, json, sys
from ozma_capability import Capability, Fault

doc = json.load(open(sys.argv[1]))
cap = Capability(doc)

def plain(v):
    return json.loads(json.dumps(v, default=dict))

@cap.rpc('org.ozma.controller.pyscene', 1, 'activate')
async def activate(request):
    raise Fault('conflict', 'node desk-1 is offline', code='scenario_node_offline')

@cap.http
async def http(exchange):
    rid = exchange.route['id']
    if rid == 'scene':
        raise Fault('conflict', 'node desk-1 is offline', code='scenario_node_offline')
    c = exchange.credential
    body = {'minor': exchange._session.minor, 'route': rid,
            'principal': plain(exchange.principal), 'scopes': list(exchange.scopes),
            'session': exchange.auth_session, 'auth_method': exchange.auth_method,
            'auth_failed': exchange.auth_failed,
            'credential': None if c is None else c.value, 'repr': repr(c),
            'headers': [list(h) for h in exchange.headers]}
    await exchange.respond(200, [('content-type', 'application/json')], json.dumps(body).encode())

asyncio.run(cap.serve_from_environment())
"#;

fn python() -> Option<(PathBuf, PathBuf)> {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../sdk-b28/python/ozma-capability");
    let py = std::env::var_os("OZMA_CAPABILITY_PYTHON_R7").map(PathBuf::from).unwrap_or_else(|| root.join(".venv/bin/python"));
    let src = std::env::var_os("OZMA_CAPABILITY_PYTHON_SRC_R7").map(PathBuf::from).unwrap_or_else(|| root.join("src"));
    if !py.exists() || !src.exists() {
        eprintln!("SKIP: B2.8 Python SDK not found (python {}, src {})", py.display(), src.display());
        return None;
    }
    let ok = std::process::Command::new(&py)
        .args(["-c", "import ozma_capability.wire as w; assert w.ABI['minor'] >= 4"])
        .env("PYTHONPATH", &src)
        .status()
        .is_ok_and(|s| s.success());
    assert!(ok, "{} has no ABI 1.4 ozma_capability", py.display());
    Some((py, src))
}

/// As ozma-controller's browser_session::session_reference: `sess-` and the
/// first 16 bytes of SHA-256 of the cookie value, hex.
fn reference(cookie: &str) -> String {
    let d = Sha256::digest(cookie.as_bytes());
    format!("sess-{}", d[..16].iter().map(|b| format!("{b:02x}")).collect::<String>())
}

struct Sessions;
impl SessionStore for Sessions {
    fn lookup(&self, v: &str) -> Option<SessionRecord> {
        match v {
            "c-alice-7f2e" => Some(SessionRecord { user: "alice".into(), scopes: vec![Scope::Read], session: reference(v), authenticated_at_ms: None }),
            "c-bob-noscope" => Some(SessionRecord { user: "bob".into(), scopes: vec![], session: reference(v), authenticated_at_ms: None }),
            _ => None,
        }
    }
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
        config.session_store = Some(Arc::new(Sessions));
        if minor >= 2 {
            let mut policy = json!({
                "unauthenticated": {"pyscene": {}},
                "credential_routes": {"pyscene": ["userinfo"]}
            });
            if minor >= 4 {
                policy["browser_session_optional"] = json!({"pyscene": ["authorize", "userinfo"]});
            }
            config.route_policy = RoutePolicy::from_value(&policy).unwrap();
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

/// minor 4: the browser_session routes; minor 2 and 3: a credential route
/// on the same path; minor 1: the scene route only.
fn worker_manifest(minor: u32) -> Value {
    let mut m = minimal("pyscene");
    m["contract"] = json!({"major": 1, "minor": minor});
    m["implementation"] = json!("python-process");
    m["entrypoint"] = json!("worker:serve");
    m["provides"] = json!([{"contract": "org.ozma.controller.pyscene", "major": 1, "minor": 0}]);
    let mut routes = vec![json!({"id": "scene", "path": "/api/v1/scene", "methods": ["GET"], "scope": "read", "kind": "http"})];
    let cred = json!({"kind": "oidc_access_token", "sources": [{"in": "header", "name": "authorization", "scheme": "bearer"}]});
    if minor >= 4 {
        routes.push(json!({"id": "authorize", "path": "/api/v1/scene/authorize", "methods": ["GET"], "auth": "none",
            "kind": "http", "browser_session": "optional"}));
        routes.push(json!({"id": "userinfo", "path": "/api/v1/scene/userinfo", "methods": ["GET", "HEAD"], "auth": "none",
            "kind": "http", "browser_session": "optional", "credential": cred}));
    } else if minor >= 2 {
        routes.push(json!({"id": "userinfo", "path": "/api/v1/scene/userinfo", "methods": ["GET", "HEAD"], "auth": "none",
            "kind": "http", "credential": cred}));
    }
    m["routes"] = json!(routes);
    m["lifecycle"] = json!({"health_timeout_ms": 5000, "drain_timeout_ms": 200});
    m
}

fn caller_manifest(id: &str) -> Value {
    let mut m = minimal(id);
    m["contract"] = json!({"major": 1, "minor": 1});
    m["requires"] = json!([{"contract": "org.ozma.controller.pyscene", "major": 1, "min_minor": 0}]);
    m
}

fn get(path: &str, headers: &[(&str, &str)]) -> HttpCall {
    HttpCall {
        method: Method::Get,
        path: path.into(),
        query: String::new(),
        headers: headers.iter().map(|(n, v)| (n.to_string(), v.to_string())).collect(),
        body: CallBody::Empty,
        content_length: None,
        auth: None,
        request_id: None,
        upgrade: false,
        client_cert: None,
    }
}

fn scene() -> HttpCall {
    use ozma_capability::context::{AuthMethod, Principal, PrincipalId, PrincipalKind};
    use ozma_capability::host::Authenticated;
    let mut c = get("/api/v1/scene", &[]);
    c.auth = Some(Authenticated {
        principal: Principal { kind: PrincipalKind::User, id: PrincipalId::new("alice").unwrap() },
        scopes: vec![Scope::Read],
        session: None,
        auth_method: Some(AuthMethod::Jwt),
    });
    c
}

async fn body(host: &Host, call: HttpCall) -> Value {
    let o = host.http(call).await;
    let HttpOutcome::Response { status: 200, body: ReplyBody::Bytes(b), .. } = o else { panic!("{o:?}") };
    serde_json::from_slice(&b).unwrap()
}

async fn wait_connected(host: &Host, cap: &str, generation: u64) {
    let until = Instant::now() + Duration::from_secs(20);
    while !host.connected(cap, generation) {
        assert!(Instant::now() < until, "{cap} generation {generation} never said hello");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

async fn start(env: &Env, manifest_minor: u32) -> (Ticket, tokio::process::Child) {
    let script = env.script();
    let doc = signed(worker_manifest(manifest_minor));
    let t = env.host.admit(&doc).unwrap();
    let child = env.spawn(&t, &script, &doc);
    wait_connected(&env.host, "pyscene", t.generation).await;
    env.host.activate(&t).await.expect("worker activates");
    (t, child)
}

/// A 1.4 Python worker on a 1.4 host: negotiated 1.4; optional browser
/// session outcomes; codes at 1.4.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn python_worker_at_abi_1_4() {
    init_tracing();
    let Some((py, src)) = python() else { return };
    let env = Env::new(4, py, src);
    let (t, _child) = start(&env, 4).await;
    assert_eq!(env.host.negotiated_minor("pyscene", t.generation), Some(4));

    // A valid session: the user, the current grant and the reference, never the cookie.
    let v = body(&env.host, get("/api/v1/scene/authorize", &[("cookie", "theme=dark; ozma_session=c-alice-7f2e"), ("accept", "text/html")])).await;
    assert_eq!(v["minor"], 4);
    assert_eq!(v["principal"], json!({"kind": "user", "id": "alice"}));
    assert_eq!(v["scopes"], json!(["read"]));
    assert_eq!(v["auth_method"], "browser_session");
    assert_eq!(v["session"], json!(reference("c-alice-7f2e")));
    assert_eq!(v["auth_failed"], false);
    assert!(!v.to_string().contains("c-alice-7f2e"), "{v}");
    assert_eq!(v["headers"], json!([["accept", "text/html"]]));
    println!("RESULT valid session: {v}");

    // Unknown, scopeless and conflicting cookies: auth_failed, no principal, still forwarded.
    for cookie in ["ozma_session=c-gone", "ozma_session=c-bob-noscope", "ozma_session=c-alice-7f2e; ozma_session=c-gone"] {
        let v = body(&env.host, get("/api/v1/scene/authorize", &[("cookie", cookie)])).await;
        assert_eq!((v["auth_failed"].clone(), v["principal"].clone(), v["session"].clone()), (json!(true), Value::Null, Value::Null), "{cookie}: {v}");
        assert!(!v.to_string().contains("c-"), "{v}");
    }
    // No cookie: neither.
    let v = body(&env.host, get("/api/v1/scene/authorize", &[])).await;
    assert_eq!((v["auth_failed"].clone(), v["principal"].clone()), (json!(false), Value::Null), "{v}");

    // Credential and session together on userinfo.
    let v = body(&env.host, get("/api/v1/scene/userinfo", &[("authorization", "Bearer at-5e1f"), ("cookie", "ozma_session=c-alice-7f2e")])).await;
    assert_eq!(v["credential"], "at-5e1f");
    assert!(!v["repr"].as_str().unwrap().contains("at-5e1f"), "{v}");
    assert_eq!(v["principal"], json!({"kind": "user", "id": "alice"}));
    assert_eq!(v["headers"], json!([]));
    println!("RESULT userinfo: {v}");

    // Codes at 1.4: the edge and a Rust caller get them.
    match env.host.http(scene()).await {
        HttpOutcome::Coded(Fault::Conflict, code) => assert_eq!(code, "scenario_node_offline"),
        other => panic!("{other:?}"),
    }
    let tc = env.host.admit(&signed(caller_manifest("rcaller"))).unwrap();
    let caller = env.host.connect_in_process(&tc, Arc::new(Nothing)).await.unwrap();
    env.host.activate(&tc).await.unwrap();
    let e = caller.core.call("org.ozma.controller.pyscene", 1, "activate", json!({})).await.unwrap_err();
    assert_eq!((e.fault, e.code.as_deref()), (Fault::Conflict, Some("scenario_node_offline")));
}

/// A 1.3 manifest on the 1.4 SDK and a 1.4 host: the SDK offers 1.4 first
/// and the host takes it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn python_13_manifest_on_14_host() {
    init_tracing();
    let Some((py, src)) = python() else { return };
    let env = Env::new(4, py, src);
    let (t, _child) = start(&env, 3).await;
    assert_eq!(env.host.negotiated_minor("pyscene", t.generation), Some(4));
    // A cookie on a route without browser_session is removed and adds nothing.
    let v = body(&env.host, get("/api/v1/scene/userinfo", &[("authorization", "Bearer at-1"), ("cookie", "ozma_session=c-alice-7f2e")])).await;
    assert_eq!((v["minor"].clone(), v["principal"].clone(), v["auth_failed"].clone()), (json!(4), Value::Null, json!(false)), "{v}");
    assert_eq!(v["headers"], json!([]));
}

/// Downgrades: against cores serving 1.3, 1.2 and 1.1 the 1.4 SDK
/// negotiates down on one connection; no code below 1.3.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn python_worker_downgrades() {
    init_tracing();
    let Some((py, src)) = python() else { return };
    for core_minor in [3u32, 2, 1] {
        let env = Env::new(core_minor, py.clone(), src.clone());
        let (t, _child) = start(&env, core_minor).await;
        assert_eq!(env.host.negotiated_minor("pyscene", t.generation), Some(core_minor), "core at 1.{core_minor}");
        let tc = env.host.admit(&signed(caller_manifest("rcaller"))).unwrap();
        let caller = env.host.connect_in_process(&tc, Arc::new(Nothing)).await.unwrap();
        env.host.activate(&tc).await.unwrap();
        let e = caller.core.call("org.ozma.controller.pyscene", 1, "activate", json!({})).await.unwrap_err();
        let o = env.host.http(scene()).await;
        if core_minor >= 3 {
            assert_eq!((e.fault, e.code.as_deref()), (Fault::Conflict, Some("scenario_node_offline")));
            assert!(matches!(o, HttpOutcome::Coded(Fault::Conflict, _)), "{o:?}");
        } else {
            assert_eq!((e.fault, e.code), (Fault::Conflict, None), "core 1.{core_minor}");
            assert!(matches!(o, HttpOutcome::Fault(Fault::Conflict)), "{o:?}");
        }
        println!("RESULT core 1.{core_minor}: negotiated 1.{core_minor}");
    }
}

/// A 1.4 manifest is not admitted by a 1.3 core.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn python_14_manifest_not_admitted_by_13_core() {
    init_tracing();
    let Some((py, src)) = python() else { return };
    let env = Env::new(3, py, src);
    let err = env.host.admit(&signed(worker_manifest(4))).unwrap_err();
    println!("RESULT 1.4 manifest on 1.3 core: {err}");
}
