// SPDX-License-Identifier: AGPL-3.0-only
//! Host behaviour of contract revision 4 (ABI 1.1) not covered by the
//! vector and Python suites: liveness (hung connections are fenced),
//! WebSocket fragments up to `max_message_bytes`, content-length at the
//! edge, `dropped` counting failed deliveries, the hello refusal policy,
//! lease delivery and hand-off with in-process workers, and the ABI gating
//! of a 1.0 connection.

mod common;

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use bytes::Bytes;
use ozma_capability::capability::{Capability, Cx, EventDelivery, HandlerError, HttpRequest, HttpResponse, WsMessage};
use ozma_capability::context::{AuthMethod, Principal, PrincipalId, PrincipalKind};
use ozma_capability::fault::Fault;
use ozma_capability::host::{
    Activation, Authenticated, CallBody, Host, HostConfig, HttpCall, HttpOutcome, LivenessConfig, NoCoreService, ReplyBody,
};
use ozma_capability::manifest::{Method, TopicRef};
use ozma_capability::scopes::Scope;
use ozma_capability::session::Chunk;
use ozma_capability::set::CoreDescriptor;
use ozma_capability::wire::Phase;
use serde_json::{json, Map, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use common::{host_with, init_tracing, minimal, signed};

fn core_at(minor: u32) -> CoreDescriptor {
    CoreDescriptor::from_value(&json!({
        "contract": {"major": 1, "minor": minor},
        "contracts": [{"contract": "org.ozma.controller.core", "major": 1, "minor": 0}],
        "topics": [{"topic": "org.ozma.controller.core.node.online", "major": 1}],
        "reserved_routes": []
    }))
    .unwrap()
}

fn host(config: HostConfig) -> Host {
    host_with(config, Arc::new(NoCoreService))
}

fn user() -> Option<Authenticated> {
    Some(Authenticated {
        principal: Principal { kind: PrincipalKind::User, id: PrincipalId::new("alice").unwrap() },
        scopes: vec![Scope::Admin],
        session: None,
        auth_method: Some(AuthMethod::Jwt),
    })
}

fn call(method: Method, path: &str, headers: Vec<(String, String)>, body: CallBody, upgrade: bool) -> HttpCall {
    HttpCall {
        method,
        path: path.into(),
        query: String::new(),
        headers,
        body,
        content_length: None,
        auth: user(),
        request_id: None,
        upgrade,
        client_cert: None,
    }
}

/// Echoes contexts and WebSocket messages; records leases and events.
#[derive(Default)]
struct Probe {
    leases: Mutex<Vec<Value>>,
    seen: Mutex<Vec<(u64, Option<u64>)>>,
    fail_events: AtomicU64,
}

#[async_trait]
impl Capability for Probe {
    async fn lifecycle(&self, phase: Phase, cx: &Cx) -> Result<Option<String>, HandlerError> {
        if phase == Phase::Register {
            *self.leases.lock().unwrap() = cx.core.leases().iter().map(|g| serde_json::to_value(g).unwrap()).collect();
        }
        Ok(None)
    }

    async fn http(&self, req: HttpRequest, cx: Cx) -> Result<HttpResponse, HandlerError> {
        if req.route == "ws" {
            return Ok(HttpResponse::websocket(vec![], |mut ws| {
                Box::pin(async move {
                    while let Some(m) = ws.recv().await {
                        match m {
                            WsMessage::Close(_) => break,
                            other => {
                                if ws.send(other).await.is_err() {
                                    break;
                                }
                            }
                        }
                    }
                })
            }));
        }
        Ok(HttpResponse::json(200, &json!({"context": req.context, "minor": cx.core.minor(), "headers": req.headers})))
    }

    async fn event(&self, e: EventDelivery, _cx: Cx) -> Result<(), HandlerError> {
        self.seen.lock().unwrap().push((e.context.seq, e.context.dropped));
        if self.fail_events.load(Ordering::SeqCst) > 0 {
            self.fail_events.fetch_sub(1, Ordering::SeqCst);
            return Err(HandlerError::failed("refused"));
        }
        Ok(())
    }
}

fn probe_manifest(minor: u32) -> Value {
    let mut m = minimal("probe");
    m["contract"] = json!({"major": 1, "minor": minor});
    m["routes"] = json!([
        {"id": "info", "path": "/api/v1/probe/", "methods": ["GET", "POST"], "scope": "read", "kind": "http"},
        {"id": "ws", "path": "/api/v1/probe/", "methods": ["GET"], "scope": "read", "kind": "websocket", "max_message_bytes": 200000}
    ]);
    m["events"] = json!({"publish": [], "subscribe": [{"topic": "org.ozma.controller.core.node.online", "major": 1}]});
    m["resources"] = json!([
        {"id": "state", "kind": "storage", "name": "probe", "use": "exclusive", "access": "read-write"},
        {"id": "conf", "kind": "setting", "name": "probe", "use": "shared", "share_within": "mesh", "access": "read"}
    ]);
    if minor == 0 {
        // A 1.0 manifest cannot share a template between kinds.
        m["routes"][0]["path"] = json!("/api/v1/probe/info");
        m["routes"][1]["path"] = json!("/api/v1/probe/ws");
        m["routes"][1].as_object_mut().unwrap().remove("max_message_bytes");
    }
    m
}

async fn json_of(o: HttpOutcome) -> Value {
    match o {
        HttpOutcome::Response { status: 200, body: ReplyBody::Bytes(b), .. } => serde_json::from_slice(&b).unwrap(),
        other => panic!("{other:?}"),
    }
}

/// 1.1: register leases with epochs, auth_method, the upgrade-aware shared
/// template, fragments both ways; 1.0: none of the 1.1 fields.
#[tokio::test]
async fn abi_1_1_fields_and_fragments_and_1_0_gating() {
    init_tracing();
    let host = host(HostConfig::new(core_at(1)));
    let t = host.admit(&signed(probe_manifest(1))).unwrap();
    let probe = Arc::new(Probe::default());
    host.attach_in_process(&t, probe.clone());
    host.activate(&t).await.unwrap();
    let leases = probe.leases.lock().unwrap().clone();
    assert_eq!(leases.len(), 2, "{leases:?}");
    assert_eq!(leases[0]["kind"], "storage");
    assert!(leases[0]["epoch"].as_u64().unwrap() >= 1);
    assert!(leases[1].get("epoch").is_none(), "shared lease has no epoch");
    let v = json_of(host.http(call(Method::Get, "/api/v1/probe/", vec![], CallBody::Empty, false)).await).await;
    assert_eq!(v["minor"], 1);
    assert_eq!(v["context"]["auth_method"], "jwt");
    // Content-length rules at the edge (400 before dispatch).
    for headers in [
        vec![("content-length".to_string(), "3".to_string()), ("content-length".to_string(), "3".to_string())],
        vec![("content-length".to_string(), "1e3".to_string())],
        vec![("content-length".to_string(), "3".to_string()), ("transfer-encoding".to_string(), "chunked".to_string())],
    ] {
        let o = host.http(call(Method::Post, "/api/v1/probe/", headers.clone(), CallBody::Bytes(Bytes::from_static(b"abc")), false)).await;
        assert!(matches!(o, HttpOutcome::BadRequest), "{headers:?}: {o:?}");
    }
    let v = json_of(
        host.http(call(
            Method::Post,
            "/api/v1/probe/",
            vec![("content-length".into(), "3".into()), ("connection".into(), "x".into()), ("ozma-x".into(), "y".into())],
            CallBody::Bytes(Bytes::from_static(b"abc")),
            false,
        ))
        .await,
    )
    .await;
    let names: Vec<&str> = v["headers"].as_array().unwrap().iter().map(|h| h[0].as_str().unwrap()).collect();
    assert_eq!(names, ["content-length"], "hop-by-hop and ozma- removed");
    // The same template as a WebSocket upgrade; a 100 000-byte message goes
    // as fragments to the capability and back.
    let HttpOutcome::WebSocket(mut pipe) = host.http(call(Method::Get, "/api/v1/probe/", vec![], CallBody::Empty, true)).await else {
        panic!("upgrade")
    };
    assert_eq!(pipe.max_message_bytes, 200_000);
    let big = "x".repeat(100_000);
    pipe.to_capability.send(WsMessage::Text(big.clone())).await.unwrap();
    match tokio::time::timeout(Duration::from_secs(5), pipe.from_capability.recv()).await.unwrap() {
        Some(Chunk::Text(t)) => assert_eq!(t.len(), big.len()),
        other => panic!("{other:?}"),
    }
    // Over max_message_bytes: closed with 1009.
    pipe.to_capability.send(WsMessage::Binary(Bytes::from(vec![0u8; 250_000]))).await.unwrap();
    match tokio::time::timeout(Duration::from_secs(5), pipe.from_capability.recv()).await.unwrap() {
        Some(Chunk::Close(Some(1009))) | None => {}
        other => panic!("{other:?}"),
    }
    host.unload("probe").await.unwrap();

    // The same capability at 1.0: no auth_method, no register leases, one
    // 32 KiB chunk per message.
    let t = host.admit(&signed(probe_manifest(0))).unwrap();
    let probe = Arc::new(Probe::default());
    host.attach_in_process_at(&t, probe.clone(), 0);
    host.activate(&t).await.unwrap();
    assert!(probe.leases.lock().unwrap().is_empty());
    let v = json_of(host.http(call(Method::Get, "/api/v1/probe/info", vec![], CallBody::Empty, false)).await).await;
    assert_eq!(v["minor"], 0);
    assert!(v["context"].get("auth_method").is_none(), "{v}");
    let HttpOutcome::WebSocket(mut pipe) = host.http(call(Method::Get, "/api/v1/probe/ws", vec![], CallBody::Empty, true)).await else {
        panic!("upgrade")
    };
    assert_eq!(pipe.max_message_bytes, 32 * 1024);
    pipe.to_capability.send(WsMessage::Text("y".repeat(40_000))).await.unwrap();
    match tokio::time::timeout(Duration::from_secs(5), pipe.from_capability.recv()).await.unwrap() {
        Some(Chunk::Close(Some(1009))) | None => {}
        other => panic!("{other:?}"),
    }
}

/// A delivery that fails counts in the next delivery's `dropped`.
#[tokio::test]
async fn failed_delivery_counts_in_dropped() {
    init_tracing();
    let host = host(HostConfig::new(core_at(1)));
    let t = host.admit(&signed(probe_manifest(1))).unwrap();
    let probe = Arc::new(Probe::default());
    probe.fail_events.store(2, Ordering::SeqCst);
    host.attach_in_process(&t, probe.clone());
    host.activate(&t).await.unwrap();
    for i in 0..4 {
        let mut d = Map::new();
        d.insert("node".into(), json!(format!("n{i}")));
        host.publish_core("org.ozma.controller.core.node.online", 1, d).unwrap();
    }
    let until = std::time::Instant::now() + Duration::from_secs(5);
    while probe.seen.lock().unwrap().len() < 4 && std::time::Instant::now() < until {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let seen = probe.seen.lock().unwrap().clone();
    // Seq 0 refused: seq 1 reports one lost; seq 1 refused too, so seq 2
    // reports both (its report of seq 0 was lost with it).
    assert_eq!(seen, vec![(0, None), (1, Some(1)), (2, Some(2)), (3, None)]);
}

/// A connected worker that stops answering is hung after two missed pings:
/// its outstanding requests are uncertain and its routes unavailable.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn hung_connection_is_fenced() {
    init_tracing();
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("c.sock");
    let mut config = HostConfig::new(core_at(1));
    config.liveness = LivenessConfig { enabled: true, interval: Some(Duration::from_millis(150)), timeout: Some(Duration::from_millis(100)) };
    let host = host(config);
    host.serve_unix(&socket).unwrap();
    let mut m = probe_manifest(1);
    m["resources"] = json!([]);
    let t = host.admit(&signed(m)).unwrap();
    let mut s = tokio::net::UnixStream::connect(&socket).await.unwrap();
    let write = |v: Value| {
        let b = serde_json::to_vec(&v).unwrap();
        let mut out = (b.len() as u32).to_be_bytes().to_vec();
        out.extend(b);
        out
    };
    s.write_all(&write(json!({"protocol_version": 1, "request_id": "h-1", "operation": "hello",
        "payload": {"contract": {"major": 1, "minor": 1}, "launch_handle": t.launch_handle}}))).await.unwrap();
    let host2 = host.clone();
    let tk = t.clone();
    let activation = tokio::spawn(async move { host2.activate(&tk).await });
    // Answer register, health and serve; then go silent (pings unanswered).
    let mut pings = 0;
    let started = std::time::Instant::now();
    loop {
        let mut len = [0u8; 4];
        if tokio::time::timeout(Duration::from_secs(3), s.read_exact(&mut len)).await.is_err() {
            panic!("no frame");
        }
        let mut b = vec![0u8; u32::from_be_bytes(len) as usize];
        if s.read_exact(&mut b).await.is_err() {
            break;
        }
        let Ok(f) = serde_json::from_slice::<Value>(&b) else { break };
        if f.get("result").is_some() {
            continue;
        }
        match f["payload"]["phase"].as_str() {
            Some("ping") => {
                pings += 1;
                if pings > 4 {
                    panic!("pings kept coming after two misses");
                }
            }
            Some(p) => {
                let ok = if p == "health" { json!({"healthy": true}) } else { json!({}) };
                s.write_all(&write(json!({"protocol_version": 1, "request_id": f["request_id"], "result": {"Ok": ok}}))).await.unwrap();
            }
            None => {}
        }
        if started.elapsed() > Duration::from_secs(5) {
            panic!("not fenced");
        }
    }
    assert!(matches!(activation.await.unwrap(), Ok(Activation::Serving { .. })));
    assert!(pings >= 2, "two probes went out before the fence: {pings}");
    let o = host.http(call(Method::Get, "/api/v1/probe/", vec![], CallBody::Empty, false)).await;
    assert!(matches!(o, HttpOutcome::Fault(Fault::Unavailable)), "{o:?}");
    assert!(!host.connected("probe", t.generation));
    let _ = TopicRef { topic: String::new(), major: 1 };
}

/// After a refused hello the core closes the connection (A4.5 decides
/// whether a second hello may follow; `HelloRefusal::Retry` keeps it open).
#[tokio::test]
async fn refused_hello_closes_the_connection() {
    init_tracing();
    for (policy, second) in [
        (ozma_capability::host::HelloRefusal::Close, None),
        (ozma_capability::host::HelloRefusal::Retry { attempts: 4 }, Some("Ok")),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("c.sock");
        let mut config = HostConfig::new(core_at(1));
        config.hello_refusal = policy;
        let host = host(config);
        host.serve_unix(&socket).unwrap();
        let mut m = probe_manifest(1);
        m["resources"] = json!([]);
        let t = host.admit(&signed(m)).unwrap();
        let mut s = tokio::net::UnixStream::connect(&socket).await.unwrap();
        let frame = |v: Value| {
            let b = serde_json::to_vec(&v).unwrap();
            let mut out = (b.len() as u32).to_be_bytes().to_vec();
            out.extend(b);
            out
        };
        // Minor 0 below the manifest's minor 1: unsupported.
        s.write_all(&frame(json!({"protocol_version": 1, "request_id": "h-1", "operation": "hello",
            "payload": {"contract": {"major": 1, "minor": 0}, "launch_handle": t.launch_handle}}))).await.unwrap();
        async fn read(s: &mut tokio::net::UnixStream) -> Option<Value> {
            let mut len = [0u8; 4];
            s.read_exact(&mut len).await.ok()?;
            let mut b = vec![0u8; u32::from_be_bytes(len) as usize];
            s.read_exact(&mut b).await.ok()?;
            serde_json::from_slice::<Value>(&b).ok()
        }
        let r = read(&mut s).await.unwrap();
        assert_eq!(r["result"]["Err"], "unsupported");
        let _ = s.write_all(&frame(json!({"protocol_version": 1, "request_id": "h-2", "operation": "hello",
            "payload": {"contract": {"major": 1, "minor": 1}, "launch_handle": t.launch_handle}}))).await;
        let r = tokio::time::timeout(Duration::from_secs(2), read(&mut s)).await.unwrap();
        match second {
            None => assert!(r.is_none(), "closed after the refusal: {r:?}"),
            Some(k) => assert!(r.unwrap()["result"].get(k).is_some()),
        }
    }
}
