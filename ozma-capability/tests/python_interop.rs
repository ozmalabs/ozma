// SPDX-License-Identifier: AGPL-3.0-only
//! Interop: a Python worker on the SDK's `ozma_capability` package (sdk-b2)
//! connects to the Rust host over a real Unix socket.
//!
//! Python is `$OZMA_CAPABILITY_PYTHON`, or the sdk-b2 package venv next to
//! this worktree; the package source is `$OZMA_CAPABILITY_PYTHON_SRC` or
//! `../../sdk-b2/python/ozma-capability/src`. The test prints SKIP and
//! passes when either is missing or the package does not import.

mod common;

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use bytes::Bytes;
use ozma_capability::capability::Capability;
use ozma_capability::context::{Principal, PrincipalId, PrincipalKind, SessionId};
use ozma_capability::fault::{Fault, FaultError};
use ozma_capability::host::{Authenticated, CallBody, CoreCall, CoreService, HostConfig, HttpCall, HttpOutcome, ReplyBody};
use ozma_capability::manifest::{Method, TopicRef};
use ozma_capability::scopes::Scope;
use serde_json::{json, Map, Value};

use common::{core, host_with, init_tracing, minimal, signed};

const WORKER: &str = r#"
import asyncio, json, sys
from ozma_capability import Capability, Fault

doc = json.load(open(sys.argv[1]))
cap = Capability(doc)

@cap.rpc('org.ozma.controller.pyecho', 1, 'echo')
async def echo(request):
    core = await request.call('org.ozma.controller.core', 1, 'secret_handle', {})
    return {'args': dict(request.args), 'core': dict(core), 'caller': request.caller['capability']}

@cap.rpc('org.ozma.controller.pyecho', 1, 'fail')
async def fail(request):
    raise RuntimeError('boom')

@cap.subscribe('org.ozma.controller.core.node.online', 1)
async def online(event):
    await event.publish('org.ozma.controller.pyecho.seen', 1, {'node': event.data['node'], 'seq': event.seq})

@cap.http
async def http(exchange):
    body = await exchange.body()
    payload = {'route': exchange.route, 'path': exchange.path, 'len': len(body),
               'principal': dict(exchange.principal) if exchange.principal else None}
    await exchange.respond(200, [('content-type', 'application/json')], json.dumps(payload).encode())

asyncio.run(cap.serve_from_environment())
"#;

fn python() -> Option<(PathBuf, PathBuf)> {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../sdk-b2/python/ozma-capability");
    let py = std::env::var_os("OZMA_CAPABILITY_PYTHON")
        .map(PathBuf::from)
        .unwrap_or_else(|| root.join(".venv/bin/python"));
    let src = std::env::var_os("OZMA_CAPABILITY_PYTHON_SRC")
        .map(PathBuf::from)
        .unwrap_or_else(|| root.join("src"));
    if !py.exists() || !src.exists() {
        eprintln!("SKIP: Python SDK not found (python {}, src {})", py.display(), src.display());
        return None;
    }
    let ok = std::process::Command::new(&py)
        .args(["-c", "import ozma_capability"])
        .env("PYTHONPATH", &src)
        .status()
        .map(|s| s.success())
        .unwrap_or(false);
    if !ok {
        eprintln!("SKIP: {} cannot import ozma_capability from {}", py.display(), src.display());
        return None;
    }
    Some((py, src))
}

struct Core;

#[async_trait]
impl CoreService for Core {
    async fn call(&self, call: CoreCall) -> Result<Value, FaultError> {
        match call.method.as_str() {
            "secret_handle" => Ok(json!({"handle": format!("sh-{}", call.caller.capability)})),
            _ => Err(FaultError::new(Fault::Unsupported, "no such method")),
        }
    }
}

struct Nothing;
impl Capability for Nothing {}

#[tokio::test]
async fn python_worker_against_rust_host() {
    init_tracing();
    let Some((py, src)) = python() else { return };
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("capabilities.sock");
    let host = host_with(HostConfig::new(core()), Arc::new(Core));
    host.serve_unix(&socket).unwrap();

    let mut m = minimal("pyecho");
    m["implementation"] = json!("python-process");
    m["entrypoint"] = json!("worker:serve");
    m["provides"] = json!([{"contract": "org.ozma.controller.pyecho", "major": 1, "minor": 0}]);
    m["requires"] = json!([{"contract": "org.ozma.controller.core", "major": 1, "min_minor": 0, "methods": ["secret_handle"]}]);
    m["routes"] = json!([
        {"id": "item", "path": "/api/v1/py/items/{item}", "methods": ["GET", "PUT"], "scope": "read", "kind": "http", "max_body_bytes": 200000}
    ]);
    m["events"] = json!({
        "publish": [{"topic": "org.ozma.controller.pyecho.seen", "major": 1}],
        "subscribe": [{"topic": "org.ozma.controller.core.node.online", "major": 1}]
    });
    let doc = signed(m);
    let manifest_path = dir.path().join("pyecho.capability.json");
    std::fs::write(&manifest_path, serde_json::to_vec(&doc.to_value()).unwrap()).unwrap();
    let worker = dir.path().join("worker.py");
    std::fs::write(&worker, WORKER).unwrap();

    let ticket = host.admit(&doc).unwrap();
    let mut child = tokio::process::Command::new(&py);
    child.arg(&worker).arg(&manifest_path).env("PYTHONPATH", &src).kill_on_drop(true);
    for (k, v) in host.launch_environment(&ticket) {
        child.env(k, v);
    }
    let mut child = child.spawn().unwrap();
    host.activate(&ticket).await.expect("python worker activates");

    // http through the host, including a streamed (> 32 KiB) body.
    let auth = Some(Authenticated {
        principal: Principal { kind: PrincipalKind::User, id: PrincipalId::new("alice").unwrap() },
        scopes: vec![Scope::Admin],
        session: SessionId::new("s-1"),
        auth_method: None,
    });
    let (tx, rx) = tokio::sync::mpsc::channel(2);
    tokio::spawn(async move {
        tx.send(Ok(Bytes::from(vec![b'p'; 40_000]))).await.unwrap();
    });
    let outcome = host
        .http(HttpCall {
            method: Method::Put,
            path: "/api/v1/py/items/a%2Fb".into(),
            query: String::new(),
            headers: vec![("content-length".into(), "40000".into())],
            body: CallBody::Stream(rx),
            content_length: Some(40_000),
            auth,
            request_id: None,
            upgrade: false,
            client_cert: None,
        })
        .await;
    let HttpOutcome::Response { status, body: ReplyBody::Bytes(body), .. } = outcome else {
        panic!("unexpected {outcome:?}")
    };
    let v: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(status, 200);
    assert_eq!((v["path"].clone(), v["len"].clone()), (json!("/api/v1/py/items/a%2Fb"), json!(40_000)));
    assert_eq!(v["principal"]["id"], "alice");

    // rpc Rust capability → host → Python provider → host → core.
    let mut caller = minimal("rcaller");
    caller["requires"] = json!([{"contract": "org.ozma.controller.pyecho", "major": 1, "min_minor": 0}]);
    let tc = host.admit(&signed(caller)).unwrap();
    let conn = host.connect_in_process(&tc, Arc::new(Nothing)).await.unwrap();
    host.activate(&tc).await.unwrap();
    let r = conn.core.call("org.ozma.controller.pyecho", 1, "echo", json!({"n": 7})).await.unwrap();
    assert_eq!(r, json!({"args": {"n": 7}, "core": {"handle": "sh-pyecho"}, "caller": "rcaller"}));
    let e = conn.core.call("org.ozma.controller.pyecho", 1, "fail", json!({})).await.unwrap_err();
    assert_eq!(e.fault, Fault::BackendUnavailable);

    // Core event → Python subscriber → Python publish → Rust local subscriber.
    let mut seen = host.subscribe_local(TopicRef { topic: "org.ozma.controller.pyecho.seen".into(), major: 1 }, 8);
    let mut data = Map::new();
    data.insert("node".into(), json!("n1"));
    host.publish_core("org.ozma.controller.core.node.online", 1, data).unwrap();
    let ev = tokio::time::timeout(Duration::from_secs(5), seen.recv()).await.unwrap().unwrap();
    assert_eq!(ev.data["node"], "n1");

    // Unregister ends the worker.
    host.unload("rcaller").await.unwrap();
    host.unload("pyecho").await.unwrap();
    let status = tokio::time::timeout(Duration::from_secs(10), child.wait()).await.expect("worker exits").unwrap();
    eprintln!("python worker exited with {status}");
    assert!(!host.handle_valid(&ticket.launch_handle));
}
