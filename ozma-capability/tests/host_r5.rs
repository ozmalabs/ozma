// SPDX-License-Identifier: AGPL-3.0-only
//! Host and capability-end behaviour of contract revisions 5 to 7 (ABI 1.2
//! to 1.4) through real connections: credential routes, fault codes and
//! their removal below 1.3, the optional browser session, edge forward
//! with `pass_typed`, streamed `rpc` calls with a provider body limit, the
//! early-answer close, hello negotiating down on one connection, and
//! network grants with `enforcement`.

mod common;

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use bytes::Bytes;
use ozma_capability::capability::{
    Body, Capability, Cx, HandlerError, HttpRequest, HttpResponse, RpcRequest,
};
use ozma_capability::client::{CallOptions, RpcReply, StreamCall};
use ozma_capability::context::{AuthMethod, Principal, PrincipalId, PrincipalKind};
use ozma_capability::edge_rules::{SessionRecord, SessionStore};
use ozma_capability::fault::{Fault, FaultError};
use ozma_capability::host::{
    Authenticated, CallBody, Host, HostConfig, HttpCall, HttpOutcome, NoCoreService, NodeFetch,
    NodeForwardRequest, NodeForwarder, ReplyBody,
};
use ozma_capability::manifest::Method;
use ozma_capability::scopes::Scope;
use ozma_capability::session::Chunk;
use ozma_capability::set::{CoreDescriptor, RoutePolicy};
use ozma_capability::wire::Phase;
use serde_json::{json, Value};
use tokio::sync::mpsc;

use common::{host_with, init_tracing, minimal, signed};

fn core_at(minor: u32) -> CoreDescriptor {
    CoreDescriptor::from_value(&json!({
        "contract": {"major": 1, "minor": minor},
        "contracts": [{"contract": "org.ozma.controller.core", "major": 1, "minor": 0}],
        "topics": [],
        "reserved_routes": []
    }))
    .unwrap()
}

fn policy() -> RoutePolicy {
    RoutePolicy::from_value(&json!({
        "unauthenticated": {"probe": {"write_routes": ["enroll"]}},
        "credential_routes": {"probe": ["enroll"]},
        "browser_session_optional": {"probe": ["authorize"]}
    }))
    .unwrap()
}

fn config(minor: u32) -> HostConfig {
    let mut c = HostConfig::new(core_at(minor));
    c.route_policy = policy();
    c
}

fn host(config: HostConfig) -> Host {
    host_with(config, Arc::new(NoCoreService))
}

fn call(
    method: Method,
    path: &str,
    headers: &[(&str, &str)],
    auth: Option<Authenticated>,
) -> HttpCall {
    HttpCall {
        method,
        path: path.into(),
        query: String::new(),
        headers: headers
            .iter()
            .map(|(n, v)| (n.to_string(), v.to_string()))
            .collect(),
        body: CallBody::Empty,
        content_length: None,
        auth,
        request_id: None,
        upgrade: false,
        client_cert: None,
    }
}

fn user() -> Option<Authenticated> {
    Some(Authenticated {
        principal: Principal {
            kind: PrincipalKind::User,
            id: PrincipalId::new("alice").unwrap(),
        },
        scopes: vec![Scope::Admin],
        session: None,
        auth_method: Some(AuthMethod::Jwt),
    })
}

fn node() -> Option<Authenticated> {
    Some(Authenticated {
        principal: Principal {
            kind: PrincipalKind::Node,
            id: PrincipalId::new("node-1").unwrap(),
        },
        scopes: vec![Scope::Read],
        session: None,
        auth_method: None,
    })
}

struct DispatchCounter(Arc<AtomicUsize>);

#[async_trait]
impl Capability for DispatchCounter {
    async fn http(&self, _req: HttpRequest, _cx: Cx) -> Result<HttpResponse, HandlerError> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Ok(HttpResponse::new(200, Bytes::new()))
    }
}

#[tokio::test]
async fn abi_1_1_route_principals_are_enforced_before_dispatch() {
    init_tracing();
    let mut host_config = HostConfig::new(core_at(1));
    host_config.route_policy = RoutePolicy::default();
    let host = host(host_config);
    let mut manifest = minimal("probe");
    manifest["contract"] = json!({"major": 1, "minor": 1});
    manifest["routes"] = json!([
        {"id": "node-only", "path": "/api/v1/probe/node-only", "methods": ["GET"],
         "scope": "read", "kind": "http", "principals": ["node"]},
        {"id": "user-default", "path": "/api/v1/probe/user-default", "methods": ["GET"],
         "scope": "read", "kind": "http"}
    ]);
    let ticket = host.admit(&signed(manifest)).unwrap();
    let calls = Arc::new(AtomicUsize::new(0));
    host.attach_in_process(&ticket, Arc::new(DispatchCounter(calls.clone())));
    host.activate(&ticket).await.unwrap();

    assert!(matches!(
        host.http(call(Method::Get, "/api/v1/probe/node-only", &[], user()))
            .await,
        HttpOutcome::Unauthenticated
    ));
    assert_eq!(
        calls.load(Ordering::SeqCst),
        0,
        "denied user reached the capability"
    );

    assert!(matches!(
        host.http(call(Method::Get, "/api/v1/probe/node-only", &[], node()))
            .await,
        HttpOutcome::Response { status: 200, .. }
    ));
    assert_eq!(calls.load(Ordering::SeqCst), 1);

    assert!(matches!(
        host.http(call(Method::Get, "/api/v1/probe/user-default", &[], node()))
            .await,
        HttpOutcome::Unauthenticated
    ));
    assert_eq!(
        calls.load(Ordering::SeqCst),
        1,
        "node principal reached default-user route"
    );

    assert!(matches!(
        host.http(call(Method::Get, "/api/v1/probe/user-default", &[], user()))
            .await,
        HttpOutcome::Response { status: 200, .. }
    ));
    assert_eq!(calls.load(Ordering::SeqCst), 2);
}

/// Echoes contexts and headers; `conflict` answers a coded fault; `node`
/// answers with an edge-forward handle.
struct Probe;

#[async_trait]
impl Capability for Probe {
    async fn http(&self, req: HttpRequest, _cx: Cx) -> Result<HttpResponse, HandlerError> {
        match req.route.as_str() {
            "conflict" => Err(HandlerError::Fault(
                FaultError::new(Fault::Conflict, "node offline").with_code("scenario_node_offline"),
            )),
            "node" => Ok(HttpResponse::new(200, Bytes::new())
                .header("ozma-node-forward", "h-1")
                .header("ozma-node-path", "/api/v1/i2c/buses")),
            _ => Ok(HttpResponse::json(
                200,
                &json!({"context": req.context, "headers": req.headers, "query": req.query}),
            )),
        }
    }
}

fn probe_manifest(minor: u32) -> Value {
    let mut m = minimal("probe");
    m["contract"] = json!({"major": 1, "minor": minor});
    let mut routes = vec![
        json!({"id": "enroll", "path": "/api/v1/probe/enroll", "methods": ["POST"], "auth": "none", "kind": "http",
               "credential": {"kind": "mesh_enrollment", "sources": [{"in": "header", "name": "authorization", "scheme": "bearer"}]}}),
        json!({"id": "conflict", "path": "/api/v1/probe/conflict", "methods": ["GET"], "scope": "read", "kind": "http"}),
        json!({"id": "node", "path": "/api/v1/probe/node", "methods": ["GET"], "scope": "read", "kind": "http",
               "forward": {"errors": "map", "headers": {"add": {"cache-control": "no-store"}}}}),
        json!({"id": "info", "path": "/api/v1/probe/info", "methods": ["GET", "HEAD"], "scope": "read", "kind": "http"}),
    ];
    if minor >= 1 {
        routes.push(
            json!({"id": "node-only", "path": "/api/v1/probe/node-only", "methods": ["GET"],
            "scope": "read", "kind": "http", "principals": ["node"]}),
        );
    }
    if minor >= 3 {
        routes[2]["forward"]["pass_typed"] = json!([{"status": [409], "body": {"type": "object", "required": ["code"],
            "properties": {"code": {"type": "string", "pattern": "^i2c\\."}}}}]);
    }
    if minor >= 4 {
        routes.push(json!({"id": "authorize", "path": "/api/v1/probe/authorize", "methods": ["GET"], "auth": "none",
            "kind": "http", "browser_session": "optional"}));
    }
    m["routes"] = json!(routes);
    m
}

async fn json_of(o: HttpOutcome) -> Value {
    match o {
        HttpOutcome::Response {
            status: 200,
            body: ReplyBody::Bytes(b),
            ..
        } => serde_json::from_slice(&b).unwrap(),
        other => panic!("{other:?}"),
    }
}

struct Sessions;

impl SessionStore for Sessions {
    fn lookup(&self, v: &str) -> Option<SessionRecord> {
        matches!(v, "c-alice" | "c-alice-no-time").then(|| SessionRecord {
            user: "alice".into(),
            scopes: vec![Scope::Read],
            session: "sess-a1".into(),
            authenticated_at_ms: (v == "c-alice").then_some(1_700_000_000_123),
        })
    }
}

/// A node that answers a typed 409 for its I2C buses.
struct Node;

#[async_trait]
impl NodeForwarder for Node {
    async fn fetch(&self, r: NodeForwardRequest) -> NodeFetch {
        assert_eq!(
            (r.capability.as_str(), r.handle.as_str(), r.path.as_str()),
            ("probe", "h-1", "/api/v1/i2c/buses")
        );
        let (tx, body) = mpsc::channel(2);
        tx.send(Ok(Bytes::from_static(
            br#"{"ok":false,"code":"i2c.busy","error":"busy"}"#,
        )))
        .await
        .unwrap();
        NodeFetch::Response {
            status: 409,
            headers: vec![
                ("content-type".into(), "application/json".into()),
                ("set-cookie".into(), "n=1".into()),
            ],
            body,
        }
    }
}

async fn bytes_of(body: ReplyBody) -> Vec<u8> {
    match body {
        ReplyBody::Bytes(b) => b.to_vec(),
        ReplyBody::Stream(mut s) => {
            let mut out = Vec::new();
            while let Some(c) = s.recv().await {
                match c {
                    Chunk::Data(b) => out.extend_from_slice(&b),
                    Chunk::Close(_) => break,
                    _ => {}
                }
            }
            out
        }
    }
}

/// ABI 1.4 end to end: credential, fault code, optional session, edge
/// forward with pass_typed, HEAD framing.
#[tokio::test]
async fn abi_1_4_edge_features() {
    init_tracing();
    let mut c = config(5);
    c.session_store = Some(Arc::new(Sessions));
    c.node_forwarder = Some(Arc::new(Node));
    let new_host = host(c);
    let t = new_host.admit(&signed(probe_manifest(5))).unwrap();
    new_host.attach_in_process(&t, Arc::new(Probe));
    new_host.activate(&t).await.unwrap();
    assert_eq!(new_host.negotiated_minor("probe", t.generation), Some(5));

    // Credential route: the token arrives only as context.credential.
    let v = json_of(
        new_host
            .http(call(
                Method::Post,
                "/api/v1/probe/enroll",
                &[("Authorization", "Bearer otp-1"), ("accept", "*/*")],
                None,
            ))
            .await,
    )
    .await;
    assert_eq!(
        v["context"]["credential"],
        json!({"kind": "mesh_enrollment", "in": "header", "name": "authorization", "value": "otp-1"})
    );
    assert!(!v["headers"].to_string().contains("otp-1"), "{v}");
    let v = json_of(
        new_host
            .http(call(
                Method::Post,
                "/api/v1/probe/enroll",
                &[("authorization", "Basic x")],
                None,
            ))
            .await,
    )
    .await;
    assert!(v["context"].get("credential").is_none(), "{v}");

    // A coded fault reaches the edge with its code.
    match new_host
        .http(call(Method::Get, "/api/v1/probe/conflict", &[], user()))
        .await
    {
        HttpOutcome::Coded(Fault::Conflict, code) => assert_eq!(code, "scenario_node_offline"),
        other => panic!("{other:?}"),
    }

    // The optional browser session.
    let v = json_of(
        new_host
            .http(call(
                Method::Get,
                "/api/v1/probe/authorize",
                &[("cookie", "ozma_session=c-alice")],
                None,
            ))
            .await,
    )
    .await;
    assert_eq!(
        v["context"],
        json!({"principal": {"kind": "user", "id": "alice"}, "scopes": ["read"], "session": "sess-a1", "auth_method": "browser_session", "authenticated_at_ms": 1_700_000_000_123_u64})
    );
    let context =
        serde_json::from_value::<ozma_capability::context::HttpContext>(v["context"].clone())
            .unwrap();
    assert!(context.clone().for_minor(4).authenticated_at_ms.is_none());
    assert_eq!(context.authenticated_at_ms, Some(1_700_000_000_123));
    let request = ozma_capability::wire::Request::Http(ozma_capability::wire::HttpPayload {
        route: "authorize".into(),
        method: Method::Get,
        path: "/api/v1/probe/authorize".into(),
        query: None,
        headers: Vec::new(),
        body_b64: None,
        streamed: None,
        timeout_ms: 1000,
        context,
    });
    assert_eq!(
        ozma_capability::wire::check_abi(&request, 4).unwrap_err().fault,
        Fault::InvalidRequest,
        "a 1.4 connection cannot receive the 1.5 session field"
    );
    ozma_capability::wire::check_abi(&request, 5).unwrap();

    // Client-supplied timestamps never override session-store evidence.
    let v = json_of(
        new_host
            .http(call(
                Method::Get,
                "/api/v1/probe/authorize",
                &[
                    ("cookie", "ozma_session=c-alice"),
                    ("authenticated_at_ms", "1"),
                ],
                None,
            ))
            .await,
    )
    .await;
    assert_eq!(v["context"]["authenticated_at_ms"], 1_700_000_000_123_u64);

    // A valid session without verified authentication-time evidence stays
    // valid but carries no timestamp; session creation is not a substitute.
    let v = json_of(
        new_host
            .http(call(
                Method::Get,
                "/api/v1/probe/authorize",
                &[
                    ("cookie", "ozma_session=c-alice-no-time"),
                    ("authenticated_at_ms", "1700000000123"),
                ],
                None,
            ))
            .await,
    )
    .await;
    assert_eq!(v["context"]["principal"]["id"], "alice");
    assert!(v["context"].get("authenticated_at_ms").is_none(), "{v}");

    let mut old_core = config(4);
    old_core.session_store = Some(Arc::new(Sessions));
    let old_host = host(old_core);
    let old_ticket = old_host.admit(&signed(probe_manifest(4))).unwrap();
    old_host.attach_in_process_at(&old_ticket, Arc::new(Probe), 4);
    old_host.activate(&old_ticket).await.unwrap();
    let old_response = json_of(
        old_host
            .http(call(
                Method::Get,
                "/api/v1/probe/authorize",
                &[("cookie", "ozma_session=c-alice")],
                None,
            ))
            .await,
    )
    .await;
    assert!(old_response["context"].get("authenticated_at_ms").is_none());
    assert!(!v["headers"].to_string().contains("ozma_session"));
    let v = json_of(
        new_host
            .http(call(
                Method::Get,
                "/api/v1/probe/authorize",
                &[("cookie", "ozma_session=gone")],
                None,
            ))
            .await,
    )
    .await;
    assert_eq!(v["context"], json!({"auth_failed": true}));
    let v = json_of(
        new_host
            .http(call(Method::Get, "/api/v1/probe/authorize", &[], None))
            .await,
    )
    .await;
    assert_eq!(v["context"], json!({}));

    // Edge forward: a typed 409 passes with the node's bytes and the kept
    // and added headers; the node's set-cookie never does.
    match new_host
        .http(call(Method::Get, "/api/v1/probe/node", &[], user()))
        .await
    {
        HttpOutcome::Response {
            status,
            headers,
            body,
        } => {
            assert_eq!(status, 409);
            assert_eq!(
                headers,
                vec![
                    ("content-type".to_string(), "application/json".to_string()),
                    ("cache-control".into(), "no-store".into())
                ]
            );
            assert_eq!(
                bytes_of(body).await,
                br#"{"ok":false,"code":"i2c.busy","error":"busy"}"#
            );
        }
        other => panic!("{other:?}"),
    }

    // HEAD on a route that lists it: no body, the GET length kept.
    let get = match new_host
        .http(call(Method::Get, "/api/v1/probe/info", &[], user()))
        .await
    {
        HttpOutcome::Response { body, .. } => bytes_of(body).await.len(),
        other => panic!("{other:?}"),
    };
    match new_host
        .http(call(Method::Head, "/api/v1/probe/info", &[], user()))
        .await
    {
        HttpOutcome::Response {
            status: 200,
            headers,
            body,
        } => {
            assert!(
                headers.contains(&("content-length".to_string(), get.to_string())),
                "{headers:?}"
            );
            assert!(bytes_of(body).await.is_empty());
        }
        other => panic!("{other:?}"),
    }
}

/// A 1.2 capability: the code is removed on its connection, the
/// typed error maps to 502 without pass_typed, and without a forwarder the
/// node is unreachable.
#[tokio::test]
async fn abi_1_2_strips_codes_and_maps_errors() {
    init_tracing();
    let mut c = config(4);
    c.node_forwarder = Some(Arc::new(Node));
    let host = host(c);
    let t = host.admit(&signed(probe_manifest(2))).unwrap();
    host.attach_in_process_at(&t, Arc::new(Probe), 2);
    host.activate(&t).await.unwrap();
    assert_eq!(host.negotiated_minor("probe", t.generation), Some(2));
    assert!(matches!(
        host.http(call(Method::Get, "/api/v1/probe/conflict", &[], user()))
            .await,
        HttpOutcome::Fault(Fault::Conflict)
    ));
    match host
        .http(call(Method::Get, "/api/v1/probe/node", &[], user()))
        .await
    {
        HttpOutcome::Response {
            status: 502, body, ..
        } => {
            assert_eq!(
                serde_json::from_slice::<Value>(&bytes_of(body).await).unwrap(),
                json!({"detail": "Node returned HTTP 409"})
            );
        }
        other => panic!("{other:?}"),
    }
    let host2 = super_host_without_forwarder().await;
    match host2
        .http(call(Method::Get, "/api/v1/probe/node", &[], user()))
        .await
    {
        HttpOutcome::Response {
            status: 502, body, ..
        } => {
            assert_eq!(
                serde_json::from_slice::<Value>(&bytes_of(body).await).unwrap(),
                json!({"detail": "Node unreachable"})
            );
        }
        other => panic!("{other:?}"),
    }
}

async fn super_host_without_forwarder() -> Host {
    let host = host(config(2));
    let t = host.admit(&signed(probe_manifest(2))).unwrap();
    host.attach_in_process(&t, Arc::new(Probe));
    host.activate(&t).await.unwrap();
    host
}

/// A provider with a 16-byte body limit on `put`; `count` reads the body.
#[derive(Default)]
struct Store {
    bodies: Mutex<Vec<usize>>,
}

#[async_trait]
impl Capability for Store {
    async fn rpc(&self, req: RpcRequest, _cx: Cx) -> Result<Value, HandlerError> {
        let mut n = 0;
        if let Some(Body::Stream(mut s)) = req.body {
            while let Some(b) = s
                .next()
                .await
                .map_err(|e| HandlerError::failed(format!("{e:?}")))?
            {
                n += b.len();
            }
        }
        self.bodies.lock().unwrap().push(n);
        Ok(json!({"n": n}))
    }

    fn rpc_body_limit(&self, _contract: &str, method: &str) -> Option<u64> {
        (method == "put").then_some(16)
    }
}

struct Nothing;

#[async_trait]
impl Capability for Nothing {}

fn body_of(chunks: &[&'static [u8]]) -> mpsc::Receiver<Bytes> {
    let (tx, rx) = mpsc::channel(chunks.len().max(1));
    for c in chunks {
        tx.try_send(Bytes::from_static(c)).unwrap();
    }
    rx
}

/// Streamed rpc calls from the Rust client: a body within the provider's
/// limit reaches the handler; one past it is `resource_exhausted` at once,
/// with no receipt (a retry with the same ID runs).
#[tokio::test]
async fn streamed_rpc_calls_and_the_provider_body_limit() {
    init_tracing();
    let host = host(HostConfig::new(core_at(4)));
    let mut store = minimal("store");
    store["contract"] = json!({"major": 1, "minor": 1});
    store["provides"] = json!([{"contract": "org.ozma.controller.store", "major": 1, "minor": 0}]);
    let ts = host.admit(&signed(store)).unwrap();
    let provider = Arc::new(Store::default());
    host.attach_in_process(&ts, provider.clone());
    host.activate(&ts).await.unwrap();
    let mut caller = minimal("caller");
    caller["contract"] = json!({"major": 1, "minor": 1});
    caller["requires"] =
        json!([{"contract": "org.ozma.controller.store", "major": 1, "min_minor": 0}]);
    let tc = host.admit(&signed(caller)).unwrap();
    let conn = host
        .connect_in_process(&tc, Arc::new(Nothing))
        .await
        .unwrap();
    host.activate(&tc).await.unwrap();

    let reply = conn
        .core
        .call_stream(
            "org.ozma.controller.store",
            1,
            "count",
            json!({}),
            StreamCall {
                body: Some(body_of(&[b"0123456789", b"0123456789", b"0123456789"])),
                response_stream: true,
                options: CallOptions::default(),
            },
        )
        .await
        .unwrap();
    match reply {
        RpcReply::Value(v) => assert_eq!(v, json!({"n": 30})),
        RpcReply::Streamed { .. } => panic!("not streamed"),
    }

    let options = CallOptions {
        request_id: Some("put-1".into()),
        ..Default::default()
    };
    let err = conn
        .core
        .call_stream(
            "org.ozma.controller.store",
            1,
            "put",
            json!({}),
            StreamCall {
                body: Some(body_of(&[b"0123456789", b"0123456789", b"0123456789"])),
                response_stream: false,
                options: options.clone(),
            },
        )
        .await
        .unwrap_err();
    assert_eq!(err.fault, Fault::ResourceExhausted);
    // No receipt: the retry runs (and fits).
    let ok = conn
        .core
        .call_stream(
            "org.ozma.controller.store",
            1,
            "put",
            json!({}),
            StreamCall {
                body: Some(body_of(&[b"0123456789"])),
                response_stream: false,
                options: CallOptions {
                    request_id: Some("put-2".into()),
                    ..Default::default()
                },
            },
        )
        .await
        .unwrap();
    assert!(matches!(ok, RpcReply::Value(v) if v == json!({"n": 10})));
    assert_eq!(provider.bodies.lock().unwrap().as_slice(), &[30, 10]);
}

/// The capability end negotiates down on one connection: a 1.4 runtime to
/// a 1.2 core over a socketpair, which cannot reconnect.
#[tokio::test]
async fn hello_negotiates_down_on_one_connection() {
    init_tracing();
    let host = host(HostConfig::new(core_at(2)));
    let mut m = minimal("probe");
    m["contract"] = json!({"major": 1, "minor": 1});
    let t = host.admit(&signed(m.clone())).unwrap();
    let conn = host
        .connect_in_process(&t, Arc::new(Nothing))
        .await
        .unwrap();
    assert_eq!(conn.core.minor(), 2);
    assert_eq!(host.negotiated_minor("probe", t.generation), Some(2));
}

/// Network grants carry enforcement at 1.2, and a profile resolves to
/// local policy's destinations (ranges included).
#[tokio::test]
async fn network_grants_report_enforcement() {
    init_tracing();
    struct Leases(Mutex<Vec<Value>>);
    #[async_trait]
    impl Capability for Leases {
        async fn lifecycle(&self, phase: Phase, cx: &Cx) -> Result<Option<String>, HandlerError> {
            if phase == Phase::Register {
                *self.0.lock().unwrap() = cx
                    .core
                    .leases()
                    .iter()
                    .map(|g| serde_json::to_value(g).unwrap())
                    .collect();
            }
            Ok(None)
        }
    }
    let mut c = HostConfig::new(core_at(4));
    c.route_policy = RoutePolicy::from_value(&json!({"egress_profiles": {"lan": [
        {"protocol": "tcp", "cidr": "192.168.0.0/16", "ports": [{"from": 7380, "to": 7390}]}]}}))
    .unwrap();
    let host = host(c);
    let mut m = minimal("desks");
    m["contract"] = json!({"major": 1, "minor": 2});
    m["resources"] = json!([
        {"id": "lan", "kind": "network", "name": "desks", "use": "shared", "share_within": "mesh", "access": "read-write", "egress": {"profile": "lan"}},
        {"id": "reg", "kind": "network", "name": "registry", "use": "shared", "share_within": "mesh", "access": "read-write",
         "egress": {"protocol": "https", "host": "registry.example", "port": 443}}
    ]);
    let t = host.admit(&signed(m)).unwrap();
    let cap = Arc::new(Leases(Mutex::new(Vec::new())));
    host.attach_in_process(&t, cap.clone());
    host.activate(&t).await.unwrap();
    let leases: BTreeMap<String, Value> = cap
        .0
        .lock()
        .unwrap()
        .iter()
        .map(|g| (g["id"].as_str().unwrap().to_string(), g.clone()))
        .collect();
    assert_eq!(leases["lan"]["enforcement"], "cooperative");
    assert_eq!(
        leases["lan"]["egress"],
        json!([{"protocol": "tcp", "cidr": "192.168.0.0/16", "ports": [{"from": 7380, "to": 7390}]}])
    );
    assert_eq!(
        leases["reg"]["egress"],
        json!([{"protocol": "https", "host": "registry.example", "port": 443}])
    );
}
