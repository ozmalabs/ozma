// SPDX-License-Identifier: AGPL-3.0-only
//! Host and capability runtime end to end: in-process and over a real Unix
//! socket with the Rust client.

mod common;

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use bytes::Bytes;
use ozma_capability::capability::{Capability, Cx, EventDelivery, HandlerError, HttpRequest, HttpResponse, ResponseBody, RpcRequest, WsMessage};
use ozma_capability::client::{CallOptions, CapabilityRuntime};
use ozma_capability::context::{Principal, PrincipalId, PrincipalKind, SessionId};
use ozma_capability::fault::{Fault, FaultError};
use ozma_capability::host::{Authenticated, CallBody, CoreCall, CoreService, Host, HostConfig, HttpCall, HttpOutcome, LocalEvent, ReplyBody};
use ozma_capability::manifest::{Method, TopicRef};
use ozma_capability::scopes::Scope;
use ozma_capability::session::Chunk;
use ozma_capability::wire::Phase;
use serde_json::{json, Map, Value};
use tokio::sync::mpsc;

use common::{core, host_with, init_tracing, minimal, signed};

struct Core;

#[async_trait]
impl CoreService for Core {
    async fn call(&self, call: CoreCall) -> Result<Value, FaultError> {
        match call.method.as_str() {
            "secret_handle" => Ok(json!({"handle": format!("sh-{}", call.caller.capability)})),
            "whoami" => Ok(json!({
                "caller": call.caller.capability,
                "principal": call.delegated.as_ref().map(|d| d.principal.id.as_wire().to_string()),
            })),
            _ => Err(FaultError::new(Fault::Unsupported, "no such method")),
        }
    }
}

fn host() -> Host {
    host_with(HostConfig::new(core()), Arc::new(Core))
}

fn user(scopes: &[Scope]) -> Option<Authenticated> {
    Some(Authenticated {
        principal: Principal {
            kind: PrincipalKind::User,
            id: PrincipalId::new("alice").unwrap(),
        },
        scopes: scopes.to_vec(),
        session: SessionId::new("sess-1"),
        auth_method: None,
    })
}

fn call(method: Method, path: &str, body: CallBody, auth: Option<Authenticated>) -> HttpCall {
    HttpCall {
        method,
        path: path.into(),
        query: String::new(),
        headers: vec![
            ("content-type".into(), "application/json".into()),
            ("authorization".into(), "Bearer secret".into()),
            ("cookie".into(), "s=1".into()),
        ],
        body,
        content_length: None,
        auth,
        request_id: None,
        upgrade: false,
        client_cert: None,
    }
}

async fn body_of(outcome: HttpOutcome) -> (u16, Value) {
    match outcome {
        HttpOutcome::Response { status, body, .. } => {
            let bytes = match body {
                ReplyBody::Bytes(b) => b.to_vec(),
                ReplyBody::Stream(mut s) => {
                    let mut out = Vec::new();
                    loop {
                        match s.recv().await {
                            Some(Chunk::Data(b)) => out.extend_from_slice(&b),
                            Some(Chunk::Close(None)) => break,
                            other => panic!("stream ended with {other:?}"),
                        }
                    }
                    out
                }
            };
            (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
        }
        other => panic!("not a response: {other:?}"),
    }
}

/// A capability that echoes, counts writes, sleeps on request, streams and
/// subscribes.
struct Echo {
    generation_tag: &'static str,
    writes: Arc<AtomicU64>,
    events: mpsc::UnboundedSender<(String, u64)>,
    healthy: bool,
}

#[async_trait]
impl Capability for Echo {
    async fn lifecycle(&self, phase: Phase, _cx: &Cx) -> Result<Option<String>, HandlerError> {
        if phase == Phase::Health && !self.healthy {
            return Err(HandlerError::failed("not healthy"));
        }
        Ok(None)
    }

    async fn http(&self, request: HttpRequest, cx: Cx) -> Result<HttpResponse, HandlerError> {
        match request.route.as_str() {
            "echo-read" => Ok(HttpResponse::json(200, &json!({
                "tag": self.generation_tag,
                "path": request.path,
                "headers": request.headers,
                "principal": request.context.principal.as_ref().map(|p| p.id.as_wire().to_string()),
            }))),
            "echo-write" => {
                let sleep_ms: u64 = request.header("x-sleep-ms").and_then(|v| v.parse().ok()).unwrap_or(0);
                let body = request.body.bytes().await.map_err(HandlerError::failed)?;
                tokio::time::sleep(Duration::from_millis(sleep_ms)).await;
                let n = self.writes.fetch_add(1, Ordering::SeqCst) + 1;
                // Act for the caller through the core while handling it.
                let who = cx
                    .core
                    .call_with("org.ozma.controller.core", 1, "whoami", json!({}), CallOptions {
                        on_behalf_of: Some(cx.request_id.clone()),
                        ..Default::default()
                    })
                    .await
                    .map(|(v, _)| v)
                    .unwrap_or(Value::Null);
                Ok(HttpResponse::json(200, &json!({"tag": self.generation_tag, "write": n, "len": body.len(), "who": who})))
            }
            "echo-big" => {
                let len = request.body.bytes().await.map_err(HandlerError::failed)?.len();
                Ok(HttpResponse {
                    status: 200,
                    headers: vec![("content-type".into(), "application/json".into())],
                    body: ResponseBody::Full(Bytes::from(format!("{{\"len\":{len},\"pad\":\"{}\"}}", "x".repeat(100_000)))),
                })
            }
            "echo-ws" => Ok(HttpResponse::websocket(vec![("sec-websocket-protocol".into(), "echo.v1".into())], move |mut ws| {
                Box::pin(async move {
                    while let Some(m) = ws.recv().await {
                        match m {
                            WsMessage::Text(t) if t == "who" => {
                                // Act for the user who opened the socket.
                                let who = cx
                                    .core
                                    .call_with("org.ozma.controller.core", 1, "whoami", json!({}), CallOptions {
                                        on_behalf_of: Some(cx.request_id.clone()),
                                        ..Default::default()
                                    })
                                    .await
                                    .map(|(v, _)| v.to_string())
                                    .unwrap_or_else(|e| format!("{:?}", e.fault));
                                let _ = ws.send(WsMessage::Text(who)).await;
                            }
                            WsMessage::Text(t) => {
                                let _ = ws.send(WsMessage::Text(format!("echo:{t}"))).await;
                            }
                            WsMessage::Close(_) => break,
                            WsMessage::Binary(b) => {
                                let _ = ws.send(WsMessage::Binary(b)).await;
                            }
                        }
                    }
                })
            })),
            _ => Ok(HttpResponse::new(404, Bytes::new())),
        }
    }

    async fn rpc(&self, request: RpcRequest, _cx: Cx) -> Result<Value, HandlerError> {
        match request.method.as_str() {
            "echo" => Ok(json!({"args": request.args, "caller": request.context.caller.capability, "tag": self.generation_tag})),
            "fail" => Err(HandlerError::failed("boom")),
            _ => Err(Fault::Unsupported.into()),
        }
    }

    async fn event(&self, event: EventDelivery, _cx: Cx) -> Result<(), HandlerError> {
        let _ = self.events.send((event.topic, event.context.seq));
        Ok(())
    }
}

fn echo_manifest(version: &str, drain_ms: u64, write_timeout_ms: u64) -> Value {
    let mut m = minimal("echo");
    m["version"] = json!(version);
    m["provides"] = json!([{"contract": "org.ozma.controller.echo", "major": 1, "minor": 0}]);
    m["requires"] = json!([{"contract": "org.ozma.controller.core", "major": 1, "min_minor": 0, "methods": ["secret_handle", "whoami"]}]);
    m["routes"] = json!([
        {"id": "echo-read", "path": "/api/v1/echo/{item}", "methods": ["GET"], "scope": "read", "kind": "http"},
        {"id": "echo-write", "path": "/api/v1/echo", "methods": ["POST"], "scope": "write", "kind": "http", "timeout_ms": write_timeout_ms, "max_body_bytes": 1_000_000},
        {"id": "echo-big", "path": "/api/v1/echo/big", "methods": ["POST"], "scope": "write", "kind": "http", "max_body_bytes": 1_000_000},
        {"id": "echo-ws", "path": "/api/v1/echo/ws", "methods": ["GET"], "scope": "read", "kind": "websocket"}
    ]);
    m["events"] = json!({"publish": [{"topic": "org.ozma.controller.echo.said", "major": 1}], "subscribe": [{"topic": "org.ozma.controller.core.*", "major": 1}]});
    m["lifecycle"]["drain_timeout_ms"] = json!(drain_ms);
    m
}

struct EchoHandles {
    writes: Arc<AtomicU64>,
    events: mpsc::UnboundedReceiver<(String, u64)>,
}

fn echo(tag: &'static str, healthy: bool) -> (Arc<Echo>, EchoHandles) {
    let writes = Arc::new(AtomicU64::new(0));
    let (tx, rx) = mpsc::unbounded_channel();
    (
        Arc::new(Echo {
            generation_tag: tag,
            writes: writes.clone(),
            events: tx,
            healthy,
        }),
        EchoHandles { writes, events: rx },
    )
}

#[tokio::test]
async fn in_process_http_scopes_and_headers() {
    init_tracing();
    let host = host();
    let ticket = host.admit(&signed(echo_manifest("1.0.0", 500, 5000))).unwrap();
    let (cap, _h) = echo("v1", true);
    host.attach_in_process(&ticket, cap);
    host.activate(&ticket).await.unwrap();

    let (status, body) = body_of(host.http(call(Method::Get, "/api/v1/echo/a%2Fb", CallBody::Empty, user(&[Scope::Read]))).await).await;
    assert_eq!(status, 200);
    assert_eq!(body["path"], "/api/v1/echo/a%2Fb", "raw path forwarded");
    let names: Vec<&str> = body["headers"].as_array().unwrap().iter().map(|h| h[0].as_str().unwrap()).collect();
    assert!(!names.contains(&"authorization") && !names.contains(&"cookie"), "{names:?}");
    // Admin satisfies read; read does not satisfy write; no auth is 401.
    let (status, _) = body_of(host.http(call(Method::Get, "/api/v1/echo/x", CallBody::Empty, user(&[Scope::Admin]))).await).await;
    assert_eq!(status, 200);
    assert!(matches!(host.http(call(Method::Post, "/api/v1/echo", CallBody::Empty, user(&[Scope::Read]))).await, HttpOutcome::Fault(Fault::Denied)));
    assert!(matches!(host.http(call(Method::Get, "/api/v1/echo/x", CallBody::Empty, None)).await, HttpOutcome::Unauthenticated));
    assert!(matches!(host.http(call(Method::Get, "/api/v1/nope", CallBody::Empty, None)).await, HttpOutcome::NotFound));
    assert!(matches!(host.http(call(Method::Delete, "/api/v1/echo", CallBody::Empty, user(&[Scope::Admin]))).await, HttpOutcome::MethodNotAllowed));
    assert!(matches!(host.http(call(Method::Get, "/api/v1/status", CallBody::Empty, None)).await, HttpOutcome::Core { .. }));
    let mut big = call(Method::Post, "/api/v1/echo", CallBody::Empty, user(&[Scope::Write]));
    big.content_length = Some(2_000_000);
    assert!(matches!(host.http(big).await, HttpOutcome::PayloadTooLarge));
    // on_behalf_of copies the principal of the request being handled.
    let (status, body) = body_of(host.http(call(Method::Post, "/api/v1/echo", CallBody::Bytes(Bytes::from_static(b"{}")), user(&[Scope::Write]))).await).await;
    assert_eq!(status, 200);
    assert_eq!(body["who"], json!({"caller": "echo", "principal": "alice"}));
}

#[tokio::test]
async fn streamed_bodies_and_websocket() {
    init_tracing();
    let host = host();
    let ticket = host.admit(&signed(echo_manifest("1.0.0", 500, 5000))).unwrap();
    let (cap, _h) = echo("v1", true);
    host.attach_in_process(&ticket, cap);
    host.activate(&ticket).await.unwrap();
    // 200 KiB request body (streamed) and a 100 KiB response (streamed).
    let (tx, rx) = mpsc::channel(4);
    tokio::spawn(async move {
        for _ in 0..4 {
            tx.send(Ok(Bytes::from(vec![b'a'; 50 * 1024]))).await.unwrap();
        }
    });
    let (status, body) = body_of(host.http(call(Method::Post, "/api/v1/echo/big", CallBody::Stream(rx), user(&[Scope::Write]))).await).await;
    assert_eq!(status, 200);
    assert_eq!(body["len"], 200 * 1024);
    assert_eq!(body["pad"].as_str().unwrap().len(), 100_000);
    // WebSocket as framed streams.
    let HttpOutcome::WebSocket(mut pipe) = host.http(call(Method::Get, "/api/v1/echo/ws", CallBody::Empty, user(&[Scope::Read]))).await else {
        panic!("no websocket")
    };
    assert!(pipe.headers.iter().any(|(n, v)| n == "sec-websocket-protocol" && v == "echo.v1"));
    pipe.to_capability.send(WsMessage::Text("hi".into())).await.unwrap();
    assert_eq!(pipe.from_capability.recv().await, Some(Chunk::Text("echo:hi".into())));
    // on_behalf_of may name the open upgrade.
    pipe.to_capability.send(WsMessage::Text("who".into())).await.unwrap();
    let Some(Chunk::Text(who)) = pipe.from_capability.recv().await else { panic!() };
    assert_eq!(serde_json::from_str::<Value>(&who).unwrap(), json!({"caller": "echo", "principal": "alice"}));
    pipe.to_capability.send(WsMessage::Close(Some(1000))).await.unwrap();
    assert!(matches!(pipe.from_capability.recv().await, Some(Chunk::Close(_))));
    // Revoking the session closes its sockets with 1008.
    let HttpOutcome::WebSocket(mut pipe) = host.http(call(Method::Get, "/api/v1/echo/ws", CallBody::Empty, user(&[Scope::Read]))).await else {
        panic!("no websocket")
    };
    assert_eq!(host.revoke_session(&SessionId::new("sess-1").unwrap()), 1);
    assert_eq!(pipe.from_capability.recv().await, Some(Chunk::Close(Some(1008))));
}

/// Every subscriber gets every event: the Python controller's single shared
/// queue (each event reaching one of four readers) must not recur.
#[tokio::test]
async fn event_fan_out_reaches_every_subscriber() {
    init_tracing();
    let host = host();
    let mut receivers = Vec::new();
    for id in ["sub-a", "sub-b", "sub-c"] {
        let mut m = minimal(id);
        m["events"]["subscribe"] = json!([{"topic": "org.ozma.controller.core.node.online", "major": 1}]);
        let ticket = host.admit(&signed(m)).unwrap();
        let (cap, h) = echo("x", true);
        host.attach_in_process(&ticket, cap);
        host.activate(&ticket).await.unwrap();
        receivers.push(h.events);
    }
    let mut local: Vec<mpsc::Receiver<LocalEvent>> = (0..2)
        .map(|_| host.subscribe_local(TopicRef { topic: "org.ozma.controller.core.*".into(), major: 1 }, 16))
        .collect();
    for i in 0..5 {
        let mut data = Map::new();
        data.insert("node".into(), json!(format!("n{i}")));
        host.publish_core("org.ozma.controller.core.node.online", 1, data).unwrap();
    }
    for rx in &mut receivers {
        let mut seqs = Vec::new();
        for _ in 0..5 {
            let (topic, seq) = tokio::time::timeout(Duration::from_secs(5), rx.recv()).await.unwrap().unwrap();
            assert_eq!(topic, "org.ozma.controller.core.node.online");
            seqs.push(seq);
        }
        assert_eq!(seqs, [0, 1, 2, 3, 4]);
    }
    for rx in &mut local {
        for i in 0..5 {
            let e = rx.recv().await.unwrap();
            assert_eq!(e.data["node"], format!("n{i}"));
        }
    }
    assert!(host.publish_core("org.ozma.controller.core.undeclared", 1, Map::new()).is_err());
}

/// Hot update: staged generation N+1 while N serves an in-flight request;
/// atomic swap; N drains and its in-flight request completes; a request
/// held past the drain budget is fenced as uncertain; N's handle is
/// revoked; generations never repeat.
#[tokio::test]
async fn hot_update_with_requests_in_flight() {
    init_tracing();
    let host = host();
    let t1 = host.admit(&signed(echo_manifest("1.0.0", 1000, 5000))).unwrap();
    let (c1, h1) = echo("v1", true);
    host.attach_in_process(&t1, c1);
    host.activate(&t1).await.unwrap();

    let slow = |ms: u64| {
        let mut c = call(Method::Post, "/api/v1/echo", CallBody::Bytes(Bytes::from_static(b"{}")), user(&[Scope::Write]));
        c.headers.push(("x-sleep-ms".into(), ms.to_string()));
        c
    };
    // One finishes within the drain budget, one does not.
    let h = host.clone();
    let finishing = tokio::spawn(async move { h.http(slow(300)).await });
    let h = host.clone();
    let fenced = tokio::spawn(async move { h.http(slow(3000)).await });
    tokio::time::sleep(Duration::from_millis(50)).await;

    let t2 = host.admit(&signed(echo_manifest("1.1.0", 1000, 5000))).unwrap();
    assert!(t2.generation > t1.generation);
    let (c2, _h2) = echo("v2", true);
    host.attach_in_process(&t2, c2);
    let activation = host.activate(&t2).await.unwrap();
    assert_eq!(
        activation,
        ozma_capability::host::Activation::Serving { generation: t2.generation, replaced: Some(t1.generation), unavailable_ms: None }
    );
    // New requests go to v2 immediately.
    let (_, body) = body_of(host.http(call(Method::Get, "/api/v1/echo/x", CallBody::Empty, user(&[Scope::Read]))).await).await;
    assert_eq!(body["tag"], "v2");
    // The in-flight request on v1 completes during drain.
    let (status, body) = body_of(finishing.await.unwrap()).await;
    assert_eq!((status, body["tag"].clone()), (200, json!("v1")));
    // The one past the drain budget is fenced.
    assert!(matches!(fenced.await.unwrap(), HttpOutcome::Fault(Fault::Uncertain)));
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(!host.handle_valid(&t1.launch_handle), "old launch handle revoked");
    assert!(host.handle_valid(&t2.launch_handle));
    assert_eq!(host.active_generation("echo"), Some(t2.generation));
    assert!(h1.writes.load(Ordering::SeqCst) >= 1);
}

#[tokio::test]
async fn failed_update_rolls_back() {
    init_tracing();
    let host = host();
    let t1 = host.admit(&signed(echo_manifest("1.0.0", 500, 5000))).unwrap();
    let (c1, _h1) = echo("v1", true);
    host.attach_in_process(&t1, c1);
    host.activate(&t1).await.unwrap();
    let t2 = host.admit(&signed(echo_manifest("1.1.0", 500, 5000))).unwrap();
    let (c2, _h2) = echo("v2", false);
    host.attach_in_process(&t2, c2);
    assert!(host.activate(&t2).await.is_err());
    assert_eq!(host.active_generation("echo"), Some(t1.generation));
    assert!(!host.handle_valid(&t2.launch_handle));
    let (_, body) = body_of(host.http(call(Method::Get, "/api/v1/echo/x", CallBody::Empty, user(&[Scope::Read]))).await).await;
    assert_eq!(body["tag"], "v1");
    // A newer generation number again; generations are never reused.
    let t3 = host.admit(&signed(echo_manifest("1.0.0", 500, 5000))).unwrap();
    assert!(t3.generation > t2.generation);
}

/// Timeout after commit: the first attempt times out (504) though the
/// capability commits; an exact retry with the same request ID replays the
/// committed result without running again.
#[tokio::test]
async fn timeout_after_commit_then_exact_retry() {
    init_tracing();
    let host = host();
    let ticket = host.admit(&signed(echo_manifest("1.0.0", 500, 200))).unwrap();
    let (cap, h) = echo("v1", true);
    host.attach_in_process(&ticket, cap);
    host.activate(&ticket).await.unwrap();
    let attempt = || {
        let mut c = call(Method::Post, "/api/v1/echo", CallBody::Bytes(Bytes::from_static(b"{\"x\":1}")), user(&[Scope::Write]));
        c.headers.push(("x-sleep-ms".into(), "400".into()));
        c.request_id = Some("idem-42".into());
        c
    };
    assert!(matches!(host.http(attempt()).await, HttpOutcome::Fault(Fault::Uncertain)));
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(h.writes.load(Ordering::SeqCst), 1, "committed after the deadline");
    let (status, body) = body_of(host.http(attempt()).await).await;
    assert_eq!((status, body["write"].clone()), (200, json!(1)));
    assert_eq!(h.writes.load(Ordering::SeqCst), 1, "not run again");
    // Changed content under the same request ID conflicts.
    let mut changed = attempt();
    changed.body = CallBody::Bytes(Bytes::from_static(b"{\"x\":2}"));
    assert!(matches!(host.http(changed).await, HttpOutcome::Fault(Fault::Conflict)));
}

/// rpc between capabilities through the host: requires and methods,
/// unavailable provider without a receipt, handler-error mapping, and the
/// dependent refcount.
#[tokio::test]
async fn rpc_routing_between_capabilities() {
    init_tracing();
    let host = host();
    let mut caller_m = minimal("caller");
    caller_m["requires"] = json!([{"contract": "org.ozma.controller.echo", "major": 1, "min_minor": 0, "methods": ["echo", "fail"]}]);
    // The caller needs echo loaded first (resolved requirement).
    assert!(host.admit(&signed(caller_m.clone())).is_err());
    let te = host.admit(&signed(echo_manifest("1.0.0", 500, 5000))).unwrap();
    let (cap, _h) = echo("v1", true);
    host.attach_in_process(&te, cap);
    host.activate(&te).await.unwrap();
    let tc = host.admit(&signed(caller_m)).unwrap();
    let (ccap, _hc) = echo("caller", true);
    let caller = host.connect_in_process(&tc, ccap).await.unwrap();
    host.activate(&tc).await.unwrap();
    let core = caller.core.clone();
    let v = core.call("org.ozma.controller.echo", 1, "echo", json!({"n": 1})).await.unwrap();
    assert_eq!((v["caller"].clone(), v["args"]["n"].clone()), (json!("caller"), json!(1)));
    // Methods not listed in requires are denied before dispatch.
    assert_eq!(core.call("org.ozma.controller.echo", 1, "other", json!({})).await.unwrap_err().fault, Fault::Denied);
    // A non-fault handler error is backend_unavailable.
    assert_eq!(core.call("org.ozma.controller.echo", 1, "fail", json!({})).await.unwrap_err().fault, Fault::BackendUnavailable);
    // Contracts not in requires are denied.
    assert_eq!(core.call("org.ozma.controller.core", 1, "whoami", json!({})).await.unwrap_err().fault, Fault::Denied);
    assert_eq!(host.dependents("echo"), vec!["caller".to_string()]);
    assert!(matches!(host.unload("echo").await, Err(ozma_capability::host::HostError::InUse { .. })));
    host.unload("caller").await.unwrap();
    // With the provider gone a call would be unavailable; with no dependents
    // the provider unloads.
    host.unload("echo").await.unwrap();
    assert_eq!(host.active_generation("echo"), None);
}

#[cfg(unix)]
mod unix_socket {
    use super::*;

    struct Streams(mpsc::UnboundedSender<mpsc::Sender<Bytes>>);

    #[async_trait]
    impl Capability for Streams {
        async fn http(&self, _: HttpRequest, _: Cx) -> Result<HttpResponse, HandlerError> {
            let (tx, rx) = mpsc::channel(1);
            self.0.send(tx).unwrap();
            Ok(HttpResponse { status: 200, headers: vec![], body: ResponseBody::Stream(rx) })
        }
    }

    impl ozma_capability::edge::Authenticator for Streams {
        fn authenticate(&self, _: &axum::http::request::Parts) -> Option<Authenticated> {
            user(&[Scope::Read, Scope::Write])
        }
    }

    #[tokio::test]
    async fn dropped_http_body_refuses_next_frame_without_retry_or_sibling_loss() {
        use axum::body::Body;
        use axum::http::Request;
        use http_body_util::BodyExt;
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("capabilities.sock");
        let host = host();
        host.serve_unix(&socket).unwrap();
        let mut manifest = echo_manifest("1.0.0", 500, 5000);
        manifest["implementation"] = json!("rust-process");
        let doc = signed(manifest);
        let ticket = host.admit(&doc).unwrap();
        let (tx, mut calls) = mpsc::unbounded_channel();
        let cap = Arc::new(Streams(tx));
        let edge = ozma_capability::edge::Edge::new(host.clone(), cap.clone());
        let runtime = CapabilityRuntime::new(Arc::new(doc.manifest), cap);
        let _connection = runtime.connect_unix(&socket, &ticket.launch_handle).await.unwrap();
        host.activate(&ticket).await.unwrap();

        let sibling = edge.dispatch(Request::get("/api/v1/echo/other").body(Body::empty()).unwrap()).await;
        let other = calls.recv().await.unwrap();
        let mut response = edge.dispatch(Request::post("/api/v1/echo").body(Body::empty()).unwrap()).await;
        let producer = calls.recv().await.unwrap();
        producer.send(Bytes::from_static(b"first")).await.unwrap();
        assert_eq!(response.body_mut().frame().await.unwrap().unwrap().into_data().unwrap(), "first");
        drop(response);
        // No cancel operation on the wire. One more frame discovers the
        // closed stream; its refusal must wake even an idle channel reader.
        producer.send(Bytes::from_static(b"next")).await.unwrap();
        tokio::time::timeout(Duration::from_secs(2), producer.closed()).await.unwrap();
        other.send(Bytes::from_static(b"still live")).await.unwrap();
        drop(other);
        assert_eq!(sibling.into_body().collect().await.unwrap().to_bytes(), "still live");
        host.unload("echo").await.unwrap();
        assert!(calls.try_recv().is_err());
    }

    #[tokio::test]
    async fn dropping_full_http_window_stops_backpressured_producer() {
        let mut config = HostConfig::new(core());
        config.stream_window = 1;
        let host = host_with(config, Arc::new(Core));
        let ticket = host.admit(&signed(echo_manifest("1.0.0", 500, 5000))).unwrap();
        let (tx, mut calls) = mpsc::unbounded_channel();
        host.attach_in_process(&ticket, Arc::new(Streams(tx)));
        host.activate(&ticket).await.unwrap();
        let response = host.http(call(Method::Get, "/api/v1/echo/window", CallBody::Empty, user(&[Scope::Read]))).await;
        let producer = calls.recv().await.unwrap();
        // A later HTTP result on this ordered connection acts as a barrier
        // after the single frame has left the worker's channel.
        producer.send(Bytes::from_static(b"unread")).await.unwrap();
        drop(producer.reserve().await.unwrap());
        let next = host.http(call(Method::Get, "/api/v1/echo/next", CallBody::Empty, user(&[Scope::Read]))).await;
        drop(response);
        tokio::time::timeout(Duration::from_secs(2), producer.closed()).await.unwrap();
        let producer = calls.recv().await.unwrap();
        // One frame outstanding, one waiting for credit, one in the channel.
        for _ in 0..3 {
            producer.send(Bytes::from_static(b"data")).await.unwrap();
        }
        assert_eq!(producer.capacity(), 0);
        drop(next);
        tokio::time::timeout(Duration::from_secs(2), producer.closed()).await.unwrap();
        host.unload("echo").await.unwrap();
    }

    /// A Rust process-style capability over a real Unix socket with the
    /// Rust client: peer credentials, hello with the launch handle, http,
    /// rpc to the core and to another capability, publish, unregister and
    /// revocation.
    #[tokio::test]
    async fn process_capability_end_to_end() {
        init_tracing();
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("capabilities.sock");
        let host = host();
        host.serve_unix(&socket).unwrap();
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(std::fs::metadata(&socket).unwrap().permissions().mode() & 0o777, 0o600);

        let mut em = echo_manifest("1.0.0", 500, 5000);
        em["implementation"] = json!("rust-process");
        let doc = signed(em);
        let ticket = host.admit(&doc).unwrap();
        let env = host.launch_environment(&ticket);
        assert_eq!(env[0], ("OZMA_CAPABILITY_SOCKET".to_string(), socket.display().to_string()));
        let (cap, mut handles) = echo("proc", true);
        let runtime = CapabilityRuntime::new(Arc::new(doc.manifest.clone()), cap);
        let mut connection = runtime.connect_unix(&socket, &ticket.launch_handle).await.unwrap();
        assert_eq!(connection.generation, ticket.generation);
        host.activate(&ticket).await.unwrap();

        let (status, body) = body_of(host.http(call(Method::Get, "/api/v1/echo/z", CallBody::Empty, user(&[Scope::Read]))).await).await;
        assert_eq!((status, body["tag"].clone()), (200, json!("proc")));
        // 200 KiB streamed in and 100 KiB streamed out over the socket.
        let (tx, rx) = mpsc::channel(4);
        tokio::spawn(async move {
            for _ in 0..4 {
                tx.send(Ok(Bytes::from(vec![b'b'; 50 * 1024]))).await.unwrap();
            }
        });
        let (status, body) = body_of(host.http(call(Method::Post, "/api/v1/echo/big", CallBody::Stream(rx), user(&[Scope::Write]))).await).await;
        assert_eq!((status, body["len"].clone()), (200, json!(200 * 1024)));

        // Capability → core rpc, with requires methods enforced.
        let core = connection.core.clone();
        let v = core.call("org.ozma.controller.core", 1, "secret_handle", json!({})).await.unwrap();
        assert_eq!(v["handle"], "sh-echo");
        let denied = core.call("org.ozma.controller.core", 1, "secret_rotate", json!({})).await.unwrap_err();
        assert_eq!(denied.fault, Fault::Denied);
        // Exact retry of an rpc replays from the core's receipt.
        let (a, id) = core
            .call_with("org.ozma.controller.core", 1, "secret_handle", json!({}), CallOptions::default())
            .await
            .unwrap();
        let (b, _) = core
            .call_with("org.ozma.controller.core", 1, "secret_handle", json!({}), CallOptions { request_id: Some(id.clone()), ..Default::default() })
            .await
            .unwrap();
        assert_eq!(a, b);
        let changed = core
            .call_with("org.ozma.controller.core", 1, "secret_handle", json!({"x": 1}), CallOptions { request_id: Some(id), ..Default::default() })
            .await
            .unwrap_err();
        assert_eq!(changed.fault, Fault::Conflict);
        // Publish on a declared topic; undeclared is refused locally.
        let mut local = host.subscribe_local(TopicRef { topic: "org.ozma.controller.echo.said".into(), major: 1 }, 4);
        core.publish("org.ozma.controller.echo.said", 1, json!({"x": 1})).await.unwrap();
        let e = tokio::time::timeout(Duration::from_secs(2), local.recv()).await.unwrap().unwrap();
        assert_eq!(e.data["x"], 1);
        assert_eq!(core.publish("org.ozma.controller.other.said", 1, json!({})).await.unwrap_err().fault, Fault::Denied);
        // Core event delivered over the socket.
        host.publish_core("org.ozma.controller.core.node.online", 1, Map::new()).unwrap();
        let (topic, _) = tokio::time::timeout(Duration::from_secs(2), handles.events.recv()).await.unwrap().unwrap();
        assert_eq!(topic, "org.ozma.controller.core.node.online");

        // Unregister: the connection closes and the handle is revoked.
        host.unload("echo").await.unwrap();
        tokio::time::timeout(Duration::from_secs(5), connection.closed()).await.unwrap();
        assert!(matches!(host.http(call(Method::Get, "/api/v1/echo/z", CallBody::Empty, user(&[Scope::Read]))).await, HttpOutcome::NotFound));
        let again = runtime.connect_unix(&socket, &ticket.launch_handle).await;
        assert_eq!(again.err().map(|e| e.fault), Some(Fault::Denied));
    }

    /// A worker that dies leaves its routes answering 503, not 404. The
    /// worker here is a hand-written wire client that answers lifecycle
    /// frames and then drops its socket.
    #[tokio::test]
    async fn lost_worker_answers_unavailable() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        init_tracing();
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("l.sock");
        let host = host();
        host.serve_unix(&socket).unwrap();
        let mut em = echo_manifest("1.0.0", 500, 5000);
        em["implementation"] = json!("rust-process");
        let ticket = host.admit(&signed(em)).unwrap();
        let handle = ticket.launch_handle.clone();
        let worker = tokio::spawn(async move {
            let mut s = tokio::net::UnixStream::connect(&socket).await.unwrap();
            async fn send(s: &mut tokio::net::UnixStream, v: Value) {
                let b = serde_json::to_vec(&v).unwrap();
                s.write_all(&(b.len() as u32).to_be_bytes()).await.unwrap();
                s.write_all(&b).await.unwrap();
            }
            async fn recv(s: &mut tokio::net::UnixStream) -> Value {
                let mut p = [0u8; 4];
                s.read_exact(&mut p).await.unwrap();
                let mut b = vec![0u8; u32::from_be_bytes(p) as usize];
                s.read_exact(&mut b).await.unwrap();
                serde_json::from_slice(&b).unwrap()
            }
            send(&mut s, json!({"protocol_version": 1, "request_id": "h-1", "operation": "hello",
                "payload": {"contract": {"major": 1, "minor": 0}, "launch_handle": handle}})).await;
            assert!(recv(&mut s).await["result"]["Ok"]["generation"].is_u64());
            loop {
                let f = recv(&mut s).await;
                let phase = f["payload"]["phase"].as_str().unwrap_or("").to_string();
                let ok = if phase == "health" { json!({"healthy": true}) } else { json!({}) };
                send(&mut s, json!({"protocol_version": 1, "request_id": f["request_id"], "result": {"Ok": ok}})).await;
                if phase == "serve" {
                    break; // then the worker "crashes"
                }
            }
        });
        host.activate(&ticket).await.unwrap();
        worker.await.unwrap();
        tokio::time::sleep(Duration::from_millis(100)).await;
        let r = host.http(call(Method::Get, "/api/v1/echo/z", CallBody::Empty, user(&[Scope::Read]))).await;
        assert!(matches!(r, HttpOutcome::Fault(Fault::Unavailable)), "{r:?}");
    }

    /// The core sends `register` right behind the hello reply. The client
    /// must be bound before it reads that frame (single-threaded runtime,
    /// both frames in one write): it answers `register`, it does not close.
    #[tokio::test(flavor = "current_thread")]
    async fn register_right_behind_hello_is_answered() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        init_tracing();
        let (core_end, cap_end) = tokio::net::UnixStream::pair().unwrap();
        let mut em = echo_manifest("1.0.0", 500, 5000);
        em["implementation"] = json!("rust-process");
        let doc = signed(em);
        let (cap, _h) = echo("x", true);
        let runtime = CapabilityRuntime::new(Arc::new(doc.manifest.clone()), cap);
        let endpoint = ozma_capability::transport::unix::framed(cap_end, "echo");
        let client = tokio::spawn(async move { runtime.connect_endpoint(endpoint, "lh-test-handle-0001").await.map(|_c| ()) });
        let mut s = core_end;
        let frame = |v: Value| {
            let b = serde_json::to_vec(&v).unwrap();
            let mut out = (b.len() as u32).to_be_bytes().to_vec();
            out.extend(b);
            out
        };
        let mut p = [0u8; 4];
        s.read_exact(&mut p).await.unwrap();
        let mut b = vec![0u8; u32::from_be_bytes(p) as usize];
        s.read_exact(&mut b).await.unwrap();
        let hello: Value = serde_json::from_slice(&b).unwrap();
        let mut both = frame(json!({"protocol_version": 1, "request_id": hello["request_id"], "result": {"Ok": {
            "contract": hello["payload"]["contract"], "capability": "echo", "generation": 4,
            "max_frame_bytes": 65536, "receipt_ttl_ms": 600000, "stream_window": 8, "core_receipts": "kept"}}}));
        both.extend(frame(json!({"protocol_version": 1, "request_id": "r-1", "operation": "lifecycle",
            "payload": {"phase": "register", "generation": 4, "timeout_ms": 1000}})));
        s.write_all(&both).await.unwrap();
        let n = tokio::time::timeout(Duration::from_secs(2), s.read_exact(&mut p)).await.unwrap();
        assert!(n.is_ok(), "client closed instead of answering register");
        let mut b = vec![0u8; u32::from_be_bytes(p) as usize];
        s.read_exact(&mut b).await.unwrap();
        let reply: Value = serde_json::from_slice(&b).unwrap();
        assert_eq!(reply["request_id"], "r-1");
        assert!(reply["result"].get("Ok").is_some(), "{reply}");
        client.await.unwrap().unwrap();
    }

    #[tokio::test]
    async fn wrong_launch_handle_is_denied() {
        init_tracing();
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("c.sock");
        let host = host();
        host.serve_unix(&socket).unwrap();
        let mut em = echo_manifest("1.0.0", 500, 5000);
        em["implementation"] = json!("rust-process");
        let doc = signed(em);
        let _ticket = host.admit(&doc).unwrap();
        let (cap, _h) = echo("x", true);
        let runtime = CapabilityRuntime::new(Arc::new(doc.manifest.clone()), cap);
        let r = runtime.connect_unix(&socket, "lh-0000000000000000000000000000").await;
        assert_eq!(r.err().map(|e| e.fault), Some(Fault::Denied));
    }
}

#[tokio::test]
async fn unsigned_or_untrusted_manifest_is_not_admitted() {
    let host = host();
    let mut doc = signed(minimal("rogue"));
    doc.manifest.version = "9.9.9".into();
    doc.raw_manifest["version"] = json!("9.9.9");
    assert!(host.admit(&doc).is_err(), "tampered manifest");
    let host2 = Host::new(
        HostConfig::new(core()),
        ozma_capability::signing::ManifestVerifier::default_policy(&[]).unwrap(),
        Arc::new(Core),
    );
    assert!(host2.admit(&signed(minimal("ok"))).is_err(), "no trusted key");
}

/// Workload-backend hooks: generation reservation, re-admission with a
/// recorded handle, and fencing a generation before it connects.
#[tokio::test]
async fn readmit_reserve_and_fence_before_connect() {
    init_tracing();
    let host = host();
    host.reserve_generations(10);
    let doc = signed(minimal("adopt"));
    let t = host.admit(&doc).unwrap();
    assert_eq!(t.generation, 11, "numbered above the reservation");
    host.fence_generation("adopt", t.generation);
    let started = std::time::Instant::now();
    assert!(host.activate(&t).await.is_err(), "fenced generation cannot activate");
    assert!(started.elapsed() < Duration::from_secs(2), "fails at once, not after connect_timeout");
    assert!(!host.handle_valid(&t.launch_handle));

    // Re-admission keeps the recorded generation and handle.
    let r = host.readmit(&doc, 7, "lh-recorded-handle-0001", false).unwrap();
    assert_eq!((r.generation, r.launch_handle.as_str()), (7, "lh-recorded-handle-0001"));
    assert!(host.readmit(&doc, 7, "lh-recorded-handle-0002", false).is_err(), "known generation");
    assert!(host.readmit(&doc, 0, "lh-recorded-handle-0003", false).is_err());
    assert!(host.readmit(&doc, 8, "no-prefix", false).is_err());
    let closed = host.connection_closed("adopt", 7);
    assert!(closed.is_none(), "not connected yet");
    let conn = host.connect_in_process(&r, Arc::new(Nothing)).await.unwrap();
    host.activate(&r).await.unwrap();
    let mut closed = host.connection_closed("adopt", 7).unwrap();
    assert!(!*closed.borrow());
    drop(conn);
    host.fence_generation("adopt", 7);
    tokio::time::timeout(Duration::from_secs(2), closed.wait_for(|c| *c)).await.unwrap().unwrap();
    // A later admit is numbered above everything seen.
    host.unload("adopt").await.unwrap();
    assert_eq!(host.admit(&doc).unwrap().generation, 12);
}

struct Nothing;
impl Capability for Nothing {}
