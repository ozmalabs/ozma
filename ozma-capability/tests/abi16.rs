// SPDX-License-Identifier: AGPL-3.0-only
//! Contract ABI 1.6 (revision 9): ordered credential sources, the
//! compatibility first alias, strict list rechecks, redaction, receipt
//! integrity, version negotiation and a real in-process host-worker
//! roundtrip using synthetic Jellyfin-style invalid-ticket + header sources.
//! All tokens are synthetic; no live calls or secrets.

mod common;

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use async_trait::async_trait;
use ozma_capability::capability::{Capability, Cx, HandlerError, HttpRequest, HttpResponse};
use ozma_capability::context::{log_view, Credential, HttpContext, REDACTED};
use ozma_capability::edge_rules::edge_credentials;
use ozma_capability::fault::Fault;
use ozma_capability::host::{CallBody, HostConfig, HttpCall, HttpOutcome, ReplyBody};
use ozma_capability::manifest::{Abi, CredentialIn, Manifest, Method, Route};
use ozma_capability::protocol::{
    check_context_at, check_core_request, Binding, CapabilityFrameError, CoreConnection, HelloGate,
    ReceiveError, Received,
};
use ozma_capability::receipts::{Begin, ReceiptScope, Receipts};
use ozma_capability::set::{CoreDescriptor, RoutePolicy};
use ozma_capability::wire::{self, Operation, Request};
use ozma_capability::Rules;
use serde_json::{json, Value};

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

fn jellyfin_sources() -> Value {
    json!({"kind": "jellyfin_stream", "sources": [
        {"in": "query", "name": "api_key"},
        {"in": "header", "name": "x-emby-token"},
        {"in": "header", "name": "authorization"}
    ]})
}

fn jellyfin_manifest(minor: u32) -> Value {
    let mut m = minimal("jellyfin");
    m["contract"] = json!({"major": 1, "minor": minor});
    m["routes"] = json!([
        {"id": "jellyfin-stream", "path": "/Videos/{item_id}/stream", "methods": ["GET"],
         "auth": "none", "kind": "http", "credential": jellyfin_sources()},
        {"id": "jellyfin-verify", "path": "/api/v1/jellyfin/verify", "methods": ["POST"],
         "auth": "none", "kind": "http", "credential": jellyfin_sources()}
    ]);
    m
}

fn jellyfin_policy() -> RoutePolicy {
    RoutePolicy::from_value(&json!({
        "unauthenticated": {"jellyfin": {"write_routes": ["jellyfin-verify"]}},
        "credential_routes": {"jellyfin": ["jellyfin-stream", "jellyfin-verify"]}
    }))
    .unwrap()
}

fn config(minor: u32) -> HostConfig {
    let mut c = HostConfig::new(core_at(minor));
    c.route_policy = jellyfin_policy();
    c
}

fn call(
    method: Method,
    path: &str,
    query: &str,
    headers: &[(&str, &str)],
    request_id: Option<&str>,
) -> HttpCall {
    HttpCall {
        method,
        path: path.into(),
        query: query.into(),
        headers: headers
            .iter()
            .map(|(n, v)| (n.to_string(), v.to_string()))
            .collect(),
        body: CallBody::Empty,
        content_length: None,
        auth: None,
        request_id: request_id.map(str::to_string),
        upgrade: false,
        client_cert: None,
    }
}

#[derive(Default)]
struct Echo {
    calls: AtomicUsize,
}

#[async_trait]
impl Capability for Echo {
    async fn http(&self, req: HttpRequest, cx: Cx) -> Result<HttpResponse, HandlerError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        Ok(HttpResponse::json(
            200,
            &json!({
                "minor": cx.core.minor(),
                "context": req.context,
                "headers": req.headers,
                "query": req.query
            }),
        ))
    }
}

async fn body_json(o: HttpOutcome) -> Value {
    match o {
        HttpOutcome::Response {
            status: 200,
            body: ReplyBody::Bytes(b),
            ..
        } => serde_json::from_slice(&b).unwrap(),
        other => panic!("unexpected outcome: {other:?}"),
    }
}

fn expected_credentials() -> Value {
    json!([
        {"kind": "jellyfin_stream", "in": "query", "name": "api_key", "value": "invalid-ticket"},
        {"kind": "jellyfin_stream", "in": "header", "name": "x-emby-token", "value": "valid-header"},
        {"kind": "jellyfin_stream", "in": "header", "name": "authorization", "value": "valid-auth"}
    ])
}

#[tokio::test]
async fn in_process_host_worker_roundtrip_ordered_credentials() {
    init_tracing();
    let host = host_with(config(6), Arc::new(ozma_capability::host::NoCoreService));
    let ticket = host.admit(&signed(jellyfin_manifest(6))).unwrap();
    let cap = Arc::new(Echo::default());
    host.attach_in_process(&ticket, cap.clone());
    host.activate(&ticket).await.unwrap();
    assert_eq!(
        host.negotiated_minor("jellyfin", ticket.generation),
        Some(6)
    );

    let outcome = host
        .http(call(
            Method::Get,
            "/Videos/00000000-0000-4000-8000-000000000001/stream",
            "api_key=invalid%2Dticket&mediaSourceId=source-1",
            &[
                ("X-Emby-Token", "valid-header"),
                ("Authorization", "valid-auth"),
                ("Accept", "application/json"),
            ],
            None,
        ))
        .await;
    let v = body_json(outcome).await;
    assert_eq!(v["minor"], 6);
    assert_eq!(v["context"]["credential"], expected_credentials()[0]);
    assert_eq!(v["context"]["credentials"], expected_credentials());
    assert_eq!(v["headers"], json!([["accept", "application/json"]]));
    assert_eq!(v["query"], "mediaSourceId=source-1");
    let serialized = v.to_string();
    assert!(!serialized.contains("x-emby-token\",\"valid-header\""));
    assert!(!v["headers"].to_string().contains("invalid-ticket"));

    // Absent middle source is omitted; later sources keep declaration order.
    let v = body_json(
        host.http(call(
            Method::Get,
            "/Videos/00000000-0000-4000-8000-000000000001/stream",
            "api_key=invalid-ticket&other=kept",
            &[("Authorization", "valid-auth"), ("X-Trace", "trace-1")],
            None,
        ))
        .await,
    )
    .await;
    assert_eq!(
        v["context"]["credentials"],
        json!([
            {"kind": "jellyfin_stream", "in": "query", "name": "api_key", "value": "invalid-ticket"},
            {"kind": "jellyfin_stream", "in": "header", "name": "authorization", "value": "valid-auth"}
        ])
    );
    assert_eq!(v["context"]["credential"], v["context"]["credentials"][0]);
    assert_eq!(v["headers"], json!([["x-trace", "trace-1"]]));
    assert_eq!(v["query"], "other=kept");

    // No present source: both fields are omitted.
    let v = body_json(
        host.http(call(
            Method::Get,
            "/Videos/00000000-0000-4000-8000-000000000001/stream",
            "mediaSourceId=source-3",
            &[("Accept", "application/json")],
            None,
        ))
        .await,
    )
    .await;
    assert_eq!(v["context"], json!({}));
    assert_eq!(v["headers"], json!([["accept", "application/json"]]));
    assert_eq!(v["query"], "mediaSourceId=source-3");
    assert_eq!(cap.calls.load(Ordering::SeqCst), 3);
}

#[tokio::test]
async fn older_abi_stays_wire_identical_with_first_alias_only() {
    init_tracing();
    let host = host_with(config(5), Arc::new(ozma_capability::host::NoCoreService));
    let ticket = host.admit(&signed(jellyfin_manifest(2))).unwrap();
    host.attach_in_process(&ticket, Arc::new(Echo::default()));
    host.activate(&ticket).await.unwrap();
    assert_eq!(
        host.negotiated_minor("jellyfin", ticket.generation),
        Some(5)
    );

    let v = body_json(
        host.http(call(
            Method::Get,
            "/Videos/00000000-0000-4000-8000-000000000001/stream",
            "api_key=invalid-ticket&mediaSourceId=source-1",
            &[
                ("X-Emby-Token", "valid-header"),
                ("Authorization", "valid-auth"),
                ("Accept", "application/json"),
            ],
            None,
        ))
        .await,
    )
    .await;
    assert_eq!(v["minor"], 5);
    assert_eq!(v["context"]["credential"], expected_credentials()[0]);
    assert!(v["context"].get("credentials").is_none(), "{v}");
    assert_eq!(v["headers"], json!([["accept", "application/json"]]));
    assert_eq!(v["query"], "mediaSourceId=source-1");

    // A single-source route on 1.6 carries a one-entry list; below 1.6 it
    // keeps only the singular field.
    let one = json!({"kind": "mesh_enrollment", "sources": [
        {"in": "header", "name": "authorization", "scheme": "bearer"}
    ]});
    let mut m = minimal("single");
    m["contract"] = json!({"major": 1, "minor": 2});
    m["routes"] = json!([
        {"id": "enroll", "path": "/api/v1/single/enroll", "methods": ["POST"],
         "auth": "none", "kind": "http", "credential": one}
    ]);
    let mut pol = RoutePolicy::from_value(&json!({
        "unauthenticated": {"single": {"write_routes": ["enroll"]}},
        "credential_routes": {"single": ["enroll"]}
    }))
    .unwrap();
    pol.browser_session = Default::default();
    // (core minor, peer offer cap, expect credentials array): ABI 1.5 wire
    // behavior is unchanged both on a 1.5 core and against a 1.5 peer of a
    // 1.6 core; only a 1.6 core with a 1.6 peer negotiates 1.6.
    for (core_minor, peer_minor, expect_array) in
        [(5u32, 5u32, false), (6u32, 5u32, false), (6u32, 6u32, true)]
    {
        let mut c = HostConfig::new(core_at(core_minor));
        c.route_policy = pol.clone();
        let host = host_with(c, Arc::new(ozma_capability::host::NoCoreService));
        let t = host.admit(&signed(m.clone())).unwrap();
        host.attach_in_process_at(&t, Arc::new(Echo::default()), peer_minor);
        host.activate(&t).await.unwrap();
        assert_eq!(
            host.negotiated_minor("single", t.generation),
            Some(peer_minor),
            "core {core_minor} peer {peer_minor}"
        );
        let v = body_json(
            host.http(call(
                Method::Post,
                "/api/v1/single/enroll",
                "",
                &[("authorization", "Bearer otp-1")],
                None,
            ))
            .await,
        )
        .await;
        assert_eq!(v["context"]["credential"]["value"], "otp-1");
        assert_eq!(
            v["context"].get("credentials").is_some(),
            expect_array,
            "{v}"
        );
        if expect_array {
            assert_eq!(v["context"]["credentials"][0], v["context"]["credential"]);
        }
        assert_eq!(
            v["context"]["credentials"].as_array().map(Vec::len),
            expect_array.then_some(1)
        );
    }
}

#[test]
fn edge_credentials_strips_all_sources_and_handles_malformed() {
    let route: Route = serde_json::from_value(json!({
        "id": "jellyfin-stream", "path": "/Videos/{item_id}/stream",
        "methods": ["GET"], "auth": "none", "kind": "http",
        "credential": {
            "kind": "jellyfin_stream",
            "sources": [
                {"in": "query", "name": "api_key"},
                {"in": "header", "name": "x-emby-token"},
                {"in": "header", "name": "authorization", "scheme": "bearer"},
                {"in": "query", "name": "fallback"}
            ]
        }
    }))
    .unwrap();

    // Malformed bearer schemes count as absent, but every declared source
    // is still removed from the forwarded request.
    let headers = vec![
        ("X-Emby-Token".into(), "  valid-header  ".into()),
        ("Authorization".into(), "Basic not-bearer".into()),
        ("x-unrelated".into(), "kept".into()),
    ];
    let (creds, out_headers, out_query) =
        edge_credentials(&route, &headers, "api_key=&x=1&fallback=%E2%9C%93");
    assert_eq!(
        creds,
        vec![
            Credential {
                kind: "jellyfin_stream".into(),
                in_: CredentialIn::Header,
                name: "x-emby-token".into(),
                value: "valid-header".into()
            },
            Credential {
                kind: "jellyfin_stream".into(),
                in_: CredentialIn::Query,
                name: "fallback".into(),
                value: "✓".into()
            }
        ]
    );
    assert_eq!(
        out_headers,
        vec![("x-unrelated".to_string(), "kept".to_string())]
    );
    assert_eq!(out_query, "x=1");

    // Repeated values for one source contribute only the first matching
    // value; a lowercase bearer scheme is accepted and the remainder trimmed.
    let headers = vec![
        ("authorization".into(), "bEaReR   tok-1  ".into()),
        ("authorization".into(), "Bearer tok-2".into()),
    ];
    let (creds, out_headers, out_query) = edge_credentials(&route, &headers, "mediaSourceId=s");
    assert_eq!(creds.len(), 1);
    assert_eq!(creds[0].value, "tok-1");
    assert!(out_headers.is_empty());
    assert_eq!(out_query, "mediaSourceId=s");
}

fn parse_route_manifest() -> ozma_capability::manifest::Manifest {
    signed(jellyfin_manifest(6)).manifest
}

fn inbound_label(
    manifest: &ozma_capability::manifest::Manifest,
    context: Value,
    minor: u32,
) -> String {
    let env = json!({
        "protocol_version": 1,
        "request_id": "http-r9",
        "operation": "http",
        "payload": {
            "route": "jellyfin-stream",
            "method": "GET",
            "path": "/Videos/00000000-0000-4000-8000-000000000001/stream",
            "query": "",
            "headers": [],
            "timeout_ms": 30000,
            "context": context
        }
    });
    match check_core_request(
        env.to_string().as_bytes(),
        manifest,
        &Rules::default(),
        minor,
    ) {
        Ok(_) => "ok".into(),
        Err(CapabilityFrameError::Refuse(_, f)) => {
            ozma_capability::fault::fault_name(f.fault).into()
        }
        Err(CapabilityFrameError::Close(m)) => panic!("closed: {m}"),
        Err(CapabilityFrameError::NotARequest) => panic!("not a request"),
    }
}

#[test]
fn strict_credential_list_recheck() {
    let manifest = parse_route_manifest();
    let valid = json!({
        "credential": expected_credentials()[0],
        "credentials": expected_credentials()
    });
    assert_eq!(inbound_label(&manifest, valid.clone(), 6), "ok");
    // Without the plural list, a multi-source route is invalid on 1.6 but
    // keeps its ABI 1.2 behavior below 1.6.
    let singular = json!({"credential": expected_credentials()[0]});
    assert_eq!(
        inbound_label(&manifest, singular.clone(), 6),
        "invalid_request"
    );
    assert_eq!(inbound_label(&manifest, singular, 5), "ok");
    // A 1.6 list never travels on an older connection.
    assert_eq!(
        inbound_label(&manifest, valid.clone(), 5),
        "invalid_request"
    );

    let entries = expected_credentials();
    // Draft reference explicitly accepts a singular-only context on ABI 1.6
    // when the route declares exactly one source. A multi-source route above
    // still requires the list, and a list must still match credential.
    let mut single = minimal("single");
    single["contract"] = json!({"major": 1, "minor": 6});
    single["routes"] = json!([
        {"id": "jellyfin-stream", "path": "/Videos/{item_id}/stream", "methods": ["GET"],
         "auth": "none", "kind": "http",
         "credential": {"kind": "jellyfin_stream", "sources": [{"in": "query", "name": "api_key"}]}}
    ]);
    let single = signed(single).manifest;
    assert_eq!(
        inbound_label(&single, json!({"credential": entries[0]}), 6),
        "ok",
        "draft reference permits singular-only context for a single-source route on ABI 1.6"
    );
    assert_eq!(
        inbound_label(
            &single,
            json!({"credential": entries[0], "credentials": [entries[0]]}),
            6
        ),
        "ok"
    );
    assert_eq!(
        inbound_label(&single, json!({"credentials": [entries[0]]}), 6),
        "invalid_request"
    );
    let invalid = vec![
        json!({"credential": entries[0], "credentials": [entries[2], entries[0]]}),
        json!({"credential": entries[0], "credentials": [entries[0], entries[0]]}),
        json!({"credential": entries[0], "credentials": [entries[0], {"kind": "jellyfin_stream", "in": "header", "name": "x-unknown", "value": "other"}]}),
        json!({"credential": entries[0], "credentials": [entries[0], {"kind": "other", "in": "header", "name": "x-emby-token", "value": "v"}]}),
        json!({"credential": entries[1], "credentials": [entries[0], entries[1]]}),
        json!({"credential": entries[0], "credentials": [
            entries[0].clone(),
            {"kind": "jellyfin_stream", "in": "query", "name": "api_key", "value": "other-ticket"}
        ]}),
        json!({"credential": entries[0], "credentials": []}),
        json!({"credential": entries[0], "credentials": [entries[0], entries[1], entries[2], entries[0], entries[1]]}),
        json!({"credentials": entries}),
        json!({"credential": entries[0], "credentials": {"value": "invalid-ticket"}}),
        json!({"credential": {"kind": "jellyfin_stream", "in": "query", "name": "api_key", "value": ""}, "credentials": [{"kind": "jellyfin_stream", "in": "query", "name": "api_key", "value": ""}]}),
        json!({"credential": entries[0], "credentials": [
            entries[0].clone(),
            {"kind": "jellyfin_stream", "in": "header", "name": "x-emby-token", "value": "valid-header", "extra": true}
        ]}),
    ];
    for ctx in invalid {
        assert_eq!(
            inbound_label(&manifest, ctx.clone(), 6),
            "invalid_request",
            "{ctx}"
        );
    }

    // Credential fields on a route that declares none.
    let mut plain = minimal("plain");
    plain["routes"] = json!([
        {"id": "plain", "path": "/api/v1/plain", "methods": ["GET"], "scope": "read", "kind": "http"}
    ]);
    let plain = signed(plain).manifest;
    let env = json!({
        "protocol_version": 1, "request_id": "http-9", "operation": "http",
        "payload": {"route": "plain", "method": "GET", "path": "/api/v1/plain",
            "query": "", "headers": [], "timeout_ms": 30000,
            "context": {"credential": expected_credentials()[0], "credentials": [expected_credentials()[0]]}}
    });
    match check_core_request(env.to_string().as_bytes(), &plain, &Rules::default(), 6) {
        Err(CapabilityFrameError::Refuse(_, f)) => assert_eq!(f.fault, Fault::InvalidRequest),
        other => panic!("{other:?}"),
    }
    match check_core_request(env.to_string().as_bytes(), &plain, &Rules::default(), 5) {
        Err(CapabilityFrameError::Refuse(_, f)) => assert_eq!(f.fault, Fault::InvalidRequest),
        other => panic!("{other:?}"),
    }
}

#[test]
fn manifest_source_validation_is_strict() {
    fn route(credential: Value) -> Value {
        let mut m = minimal("jellyfin");
        m["contract"] = json!({"major": 1, "minor": 6});
        m["routes"] = json!([
            {"id": "stream", "path": "/stream", "methods": ["GET"], "auth": "none", "kind": "http", "credential": credential}
        ]);
        m
    }
    fn rejected(m: Value, schema: bool, reason: &str) {
        let err = ozma_capability::manifest::ManifestDocument::from_value(json!({
            "schema": "org.ozma.controller-capability/1",
            "manifest": m,
            "signatures": [{"algorithm": "ed25519", "key_id": "k", "signature": "00"}]
        }))
        .and_then(|d| {
            ozma_capability::manifest::validate_rules(
                &d.manifest,
                &ozma_capability::routes::TemplateMatcher,
            )
            .map(|_| d)
        })
        .unwrap_err();
        assert_eq!(err.is_schema(), schema, "{err}");
        assert!(err.to_string().contains(reason), "{err} vs {reason}");
    }
    rejected(
        route(json!({"kind": "jellyfin_stream", "sources": []})),
        true,
        "credential sources",
    );
    rejected(
        route(json!({"kind": "jellyfin_stream", "sources": [
            {"in": "header", "name": "a"}, {"in": "header", "name": "b"},
            {"in": "header", "name": "c"}, {"in": "header", "name": "d"}, {"in": "header", "name": "e"}
        ]})),
        true,
        "credential sources",
    );
    rejected(
        route(
            json!({"kind": "jellyfin_stream", "sources": [{"in": "query", "name": "api_key", "scheme": "bearer"}]}),
        ),
        true,
        "scheme is for header sources",
    );
    rejected(
        route(json!({"kind": "jellyfin_stream", "sources": [
            {"in": "header", "name": "x-token"}, {"in": "header", "name": "x-token"}
        ]})),
        false,
        "is repeated",
    );
    rejected(
        route(json!({"kind": "jellyfin_stream", "sources": [{"in": "header", "name": "X-Token"}]})),
        false,
        "must be lowercase",
    );
    rejected(
        route(json!({"kind": "jellyfin_stream", "sources": [{"in": "header", "name": "cookie"}]})),
        false,
        "is not a credential source",
    );
    rejected(
        route(
            json!({"kind": "jellyfin_stream", "sources": [{"in": "header", "name": "ozma-token"}]}),
        ),
        false,
        "is not a credential source",
    );
    rejected(
        route(
            json!({"kind": "jellyfin_stream", "sources": [{"in": "header", "name": "bad name"}]}),
        ),
        true,
        "credential source name",
    );
    rejected(
        route(json!({"kind": "Bad", "sources": [{"in": "header", "name": "x-token"}]})),
        true,
        "credential kind",
    );
    let ok = ozma_capability::manifest::ManifestDocument::from_value(json!({
        "schema": "org.ozma.controller-capability/1",
        "manifest": route(json!({"kind": "jellyfin_stream", "sources": [{"in": "header", "name": "x-ok"}]})),
        "signatures": [{"algorithm": "ed25519", "key_id": "k", "signature": "00"}]
    }))
    .unwrap();
    ozma_capability::manifest::validate_rules(
        &ok.manifest,
        &ozma_capability::routes::TemplateMatcher,
    )
    .unwrap();

    // `authorization` and the WebSocket `token` query are only credential
    // sources on auth-none routes.
    let mut auth_route = minimal("auth");
    auth_route["contract"] = json!({"major": 1, "minor": 2});
    auth_route["routes"] = json!([
        {"id": "auth", "path": "/auth", "methods": ["GET"], "scope": "read", "kind": "http",
         "credential": {"kind": "k", "sources": [{"in": "header", "name": "authorization"}]}}
    ]);
    let err = ozma_capability::manifest::ManifestDocument::from_value(json!({
        "schema": "org.ozma.controller-capability/1", "manifest": auth_route,
        "signatures": [{"algorithm": "ed25519", "key_id": "k", "signature": "00"}]
    }))
    .unwrap();
    let r = ozma_capability::manifest::validate_rules(
        &err.manifest,
        &ozma_capability::routes::TemplateMatcher,
    )
    .unwrap_err()
    .to_string();
    assert!(r.contains("only an auth none route"), "{r}");
    let mut ws = minimal("ws");
    ws["contract"] = json!({"major": 1, "minor": 2});
    ws["routes"] = json!([
        {"id": "ws", "path": "/ws", "methods": ["GET"], "scope": "read", "kind": "websocket",
         "credential": {"kind": "k", "sources": [{"in": "query", "name": "token"}]}}
    ]);
    let err = ozma_capability::manifest::ManifestDocument::from_value(json!({
        "schema": "org.ozma.controller-capability/1", "manifest": ws,
        "signatures": [{"algorithm": "ed25519", "key_id": "k", "signature": "00"}]
    }))
    .unwrap();
    assert!(ozma_capability::manifest::validate_rules(
        &err.manifest,
        &ozma_capability::routes::TemplateMatcher
    )
    .unwrap_err()
    .to_string()
    .contains("?token="));
}

#[test]
fn redaction_covers_credentials_and_malformed_frames() {
    let text = "{\"protocol_version\":1,\"request_id\":\"http-r9\",\"operation\":\"http\",\"payload\":{\"route\":\"jellyfin-stream\",\"method\":\"GET\",\"path\":\"/Videos/00000000-0000-4000-8000-000000000001/stream\",\"query\":\"\",\"headers\":[],\"timeout_ms\":30000,\"context\":{\"credential\":{\"kind\":\"jellyfin_stream\",\"in\":\"query\",\"name\":\"api_key\",\"value\":\"invalid-ticket\"},\"credentials\":[{\"kind\":\"jellyfin_stream\",\"in\":\"query\",\"name\":\"api_key\",\"value\":\"invalid-ticket\"},{\"kind\":\"jellyfin_stream\",\"in\":\"header\",\"name\":\"x-emby-token\",\"value\":\"valid-header\"},{\"kind\":\"jellyfin_stream\",\"in\":\"header\",\"name\":\"authorization\",\"value\":\"valid-auth\"}]}}}";
    let frame: Value = serde_json::from_str(text).unwrap();
    let view = log_view(&frame);
    assert_eq!(view["payload"]["context"]["credential"]["value"], REDACTED);
    for c in view["payload"]["context"]["credentials"]
        .as_array()
        .unwrap()
    {
        assert_eq!(c["value"], REDACTED);
    }
    assert_eq!(
        view["payload"]["context"]["credential"]["kind"],
        "jellyfin_stream"
    );
    assert_eq!(
        view["payload"]["context"]["credentials"][1]["name"],
        "x-emby-token"
    );
    let shown = view.to_string();
    for secret in ["invalid-ticket", "valid-header", "valid-auth"] {
        assert!(!shown.contains(secret), "{shown}");
    }
    let env = wire::parse_request(
        &json!(1),
        "http-r9".into(),
        Operation::Http,
        frame["payload"].clone(),
    )
    .unwrap();
    let Request::Http(p) = &env.request else {
        panic!()
    };
    assert_eq!(p.context.credentials.as_ref().unwrap().len(), 3);
    let debug = format!("{:?}", p.context);
    for secret in ["invalid-ticket", "valid-header", "valid-auth"] {
        assert!(!debug.contains(secret), "{debug}");
    }

    let malformed = vec![
        json!({"payload": {"context": {"credential": {"value": "secret-a"}, "credentials": "secret-b"}}}),
        json!({"payload": {"context": {"credentials": {"value": "secret-c"}}}}),
        json!({"payload": {"context": {"credentials": [
            {"value": "secret-d"}, ["secret-e"], "secret-f", {"value": {"nested": "secret-g"}},
            {"other": {"value": "secret-k"}}, {"foo": "secret-l"}, {"kind": "k", "in": "header", "name": "n", "extra": "secret-m"}
        ]}}}),
        json!({"payload": {"context": {"credential": {"foo": "secret-n"}}}}),
        json!({"payload": {"context": {"credential": {"kind": {"nested": "secret-o"}}}}}),
        json!({"payload": {"context": {"credential": "secret-h"}}}),
        json!({"payload": {"context": {"credential": ["secret-i"]}}}),
        json!({"payload": {"context": {"credentials": null, "credential": null}}}),
        json!({"not": "a frame"}),
        json!([]),
    ];
    for row in malformed {
        let view = log_view(&row);
        let shown = view.to_string();
        for secret in [
            "secret-a", "secret-b", "secret-c", "secret-d", "secret-e", "secret-f", "secret-g",
            "secret-h", "secret-i", "secret-k", "secret-l", "secret-m", "secret-n", "secret-o",
        ] {
            assert!(!shown.contains(secret), "{row} -> {shown} leaks {secret}");
        }
        assert!(serde_json::to_value(&view).is_ok());
    }
}

#[test]
fn receipt_digest_covers_full_credentials_and_replays_exactly() {
    // Digests cover the unredacted context including every credential value.
    let frame = |auth: &str, extra_key_order: bool| {
        let ctx = json!({
            "credential": {"kind": "jellyfin_stream", "in": "query", "name": "api_key", "value": "invalid-ticket"},
            "credentials": [
                {"kind": "jellyfin_stream", "in": "query", "name": "api_key", "value": "invalid-ticket"},
                {"kind": "jellyfin_stream", "in": "header", "name": "authorization", "value": auth}
            ]
        });
        let payload = if extra_key_order {
            json!({"timeout_ms": 30000, "context": ctx, "headers": [], "query": "", "path": "/Videos/x/stream",
                   "method": "GET", "route": "jellyfin-stream"})
        } else {
            json!({"route": "jellyfin-stream", "method": "GET", "path": "/Videos/x/stream", "query": "",
                   "headers": [], "timeout_ms": 30000, "context": ctx})
        };
        let env = json!({"protocol_version": 1, "request_id": "receipt-1", "operation": "http", "payload": payload});
        wire::parse_request(
            &json!(1),
            "receipt-1".into(),
            Operation::Http,
            env["payload"].clone(),
        )
        .unwrap()
    };
    let a = frame("valid-auth", false);
    let a_reordered = frame("valid-auth", true);
    let b = frame("other-fallback", false);
    assert_eq!(a.digest().v2, a_reordered.digest().v2);
    assert_ne!(a.digest().v2, b.digest().v2);
    // Redaction must not be what the digest hashes.
    let before = wire::parse_request(
        &json!(1),
        "receipt-1".into(),
        Operation::Http,
        a.payload.clone(),
    )
    .unwrap();
    let mut redacted_payload = a.payload.clone();
    redacted_payload["context"]["credential"]["value"] = json!(REDACTED);
    for c in redacted_payload["context"]["credentials"]
        .as_array_mut()
        .unwrap()
    {
        c["value"] = json!(REDACTED);
    }
    let redacted_env = wire::parse_request(
        &json!(1),
        "receipt-1".into(),
        Operation::Http,
        redacted_payload,
    )
    .unwrap();
    assert_ne!(before.digest().v2, redacted_env.digest().v2);

    // Receipts conflict on changed later credential, replay on exact retry.
    let scope = ReceiptScope::Instance("jellyfin".into());
    let mut receipts = Receipts::new(60_000);
    assert!(matches!(
        receipts.begin(&scope, "receipt-1", a.digest(), 0),
        Begin::Run
    ));
    let result = Ok(json!({"status": 200, "headers": []}));
    receipts.commit(&scope, "receipt-1", a.digest(), result.clone(), 0);
    assert!(
        matches!(receipts.begin(&scope, "receipt-1", a_reordered.digest(), 1), Begin::Replay(r) if r == result)
    );
    assert!(matches!(
        receipts.begin(&scope, "receipt-1", b.digest(), 1),
        Begin::Replay(Err(ref f)) if f.fault == Fault::Conflict
    ));
}

fn jellyfin_sources_route() -> Value {
    json!({
        "id": "jellyfin-stream", "path": "/Videos/{item_id}/stream",
        "methods": ["GET"], "auth": "none", "kind": "http",
        "credential": jellyfin_sources()
    })
}

#[tokio::test]
async fn receipt_replay_and_conflict_end_to_end() {
    init_tracing();
    let host = host_with(config(6), Arc::new(ozma_capability::host::NoCoreService));
    let ticket = host.admit(&signed(jellyfin_manifest(6))).unwrap();
    let cap = Arc::new(Echo::default());
    host.attach_in_process(&ticket, cap.clone());
    host.activate(&ticket).await.unwrap();

    let retry = || {
        call(
            Method::Post,
            "/api/v1/jellyfin/verify",
            "api_key=invalid-ticket",
            &[("x-emby-token", "valid-header")],
            Some("jellyfin-req-1"),
        )
    };
    let first = body_json(host.http(retry()).await).await;
    assert_eq!(first["context"]["credentials"].as_array().unwrap().len(), 2);
    assert_eq!(cap.calls.load(Ordering::SeqCst), 1);

    // Exact retry replays the stored result without running the handler.
    let replay = body_json(host.http(retry()).await).await;
    assert_eq!(replay, first);
    assert_eq!(cap.calls.load(Ordering::SeqCst), 1);

    // Same request ID with a changed fallback credential is a conflict, not
    // a replay of the earlier secret-bearing result.
    let changed = call(
        Method::Post,
        "/api/v1/jellyfin/verify",
        "api_key=invalid-ticket",
        &[("x-emby-token", "different-header")],
        Some("jellyfin-req-1"),
    );
    match host.http(changed).await {
        HttpOutcome::Fault(Fault::Conflict) => {}
        other => panic!("expected conflict, got {other:?}"),
    }
    assert_eq!(cap.calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn abi_1_6_negotiation_and_version_gates() {
    assert_eq!(wire::ABI, Abi { major: 1, minor: 6 });
    assert_eq!(ozma_capability::client::CLIENT_MINOR, 6);
    assert!(ozma_capability::protocol::negotiate(
        Abi { major: 1, minor: 6 },
        Abi { major: 1, minor: 6 }
    )
    .is_ok());
    assert_eq!(
        ozma_capability::protocol::negotiate(
            Abi { major: 1, minor: 5 },
            Abi { major: 1, minor: 6 }
        )
        .unwrap_err()
        .fault,
        Fault::Unsupported
    );

    // A 1.6 manifest is not admitted by a 1.5 core; a 1.5 core still admits
    // and negotiates a 1.2 manifest at 1.5 (older ABIs unchanged).
    let host5 = host_with(config(5), Arc::new(ozma_capability::host::NoCoreService));
    let err = host5.admit(&signed(jellyfin_manifest(6))).unwrap_err();
    assert!(err.to_string().contains("not served by core 1.5"), "{err}");
    let t = host5.admit(&signed(jellyfin_manifest(2))).unwrap();
    host5.attach_in_process(&t, Arc::new(Echo::default()));
    host5.activate(&t).await.unwrap();
    assert_eq!(host5.negotiated_minor("jellyfin", t.generation), Some(5));

    // Core-side hello negotiation: 1.6 requires a 1.6 core, a manifest that
    // requires 1.6, and a peer offering 1.6. A 1.5 peer on a 1.6 core stays
    // at 1.5; a 1.5 core refuses a 1.6 offer and then accepts 1.5.
    struct Gate(Arc<Manifest>);
    impl HelloGate for Gate {
        fn binding(&self, handle: &str) -> Option<Binding> {
            (handle == "lh-audio-7f3a9c2e").then(|| Binding {
                capability: "jellyfin".into(),
                generation: 1,
            })
        }
        fn manifest(&self, _: &Binding) -> Option<Arc<Manifest>> {
            Some(self.0.clone())
        }
    }
    fn hello_frame(minor: u32) -> Vec<u8> {
        let env = json!({"protocol_version": 1, "request_id": "hello-9", "operation": "hello",
            "payload": {"contract": {"major": 1, "minor": minor}, "launch_handle": "lh-audio-7f3a9c2e"}});
        let body = serde_json::to_vec(&env).unwrap();
        let mut out = (body.len() as u32).to_be_bytes().to_vec();
        out.extend(body);
        out
    }
    let manifest6 = Arc::new(signed(jellyfin_manifest(6)).manifest);
    let gate6 = Gate(manifest6.clone());

    // 1.6 core + 1.6 manifest + 1.6 offer: negotiated 1.6.
    let mut core6 = CoreConnection::new(Abi { major: 1, minor: 6 }, 600_000, 8);
    match core6.receive(&hello_frame(6), &gate6) {
        Ok(Received::Hello(h)) => assert_eq!(h.result.contract, Abi { major: 1, minor: 6 }),
        other => panic!("1.6 hello: {other:?}"),
    }
    // 1.6 core + 1.6 manifest + 1.5 peer: refused, no downgrade below manifest.
    let mut core6_low_peer = CoreConnection::new(Abi { major: 1, minor: 6 }, 600_000, 8);
    match core6_low_peer.receive(&hello_frame(5), &gate6) {
        Err(ReceiveError::Refuse(r)) => assert_eq!(r.fault.fault, Fault::Unsupported),
        other => panic!("1.5 peer for 1.6 manifest: {other:?}"),
    }
    // 1.5 core + 1.5 manifest + 1.6 offer: refused, then 1.5 accepted.
    let manifest5 = Arc::new(signed(jellyfin_manifest(2)).manifest);
    let gate5 = Gate(manifest5);
    let mut core5 = CoreConnection::new(Abi { major: 1, minor: 5 }, 600_000, 8);
    match core5.receive(&hello_frame(6), &gate5) {
        Err(ReceiveError::Refuse(r)) => assert_eq!(r.fault.fault, Fault::Unsupported),
        other => panic!("1.6 offer to 1.5 core: {other:?}"),
    }
    match core5.receive(&hello_frame(5), &gate5) {
        Ok(Received::Hello(h)) => assert_eq!(h.result.contract, Abi { major: 1, minor: 5 }),
        other => panic!("1.5 downgrade: {other:?}"),
    }
    // 1.5 core + 1.6 manifest: refused even with a 1.5 offer.
    let mut core5_manifest6 = CoreConnection::new(Abi { major: 1, minor: 5 }, 600_000, 8);
    match core5_manifest6.receive(&hello_frame(5), &gate6) {
        Err(ReceiveError::Refuse(r)) => assert_eq!(r.fault.fault, Fault::Unsupported),
        other => panic!("1.5 core with 1.6 manifest: {other:?}"),
    }

    // A credential list requires ABI 1.6 on the wire.
    let c = Credential {
        kind: "jellyfin_stream".into(),
        in_: CredentialIn::Query,
        name: "api_key".into(),
        value: "invalid-ticket".into(),
    };
    let mut context = HttpContext::anonymous();
    context.credential = Some(c.clone());
    context.credentials = Some(vec![c]);
    let request = Request::Http(wire::HttpPayload {
        route: "jellyfin-stream".into(),
        method: Method::Get,
        path: "/Videos/x/stream".into(),
        query: None,
        headers: Vec::new(),
        body_b64: None,
        streamed: None,
        timeout_ms: 30_000,
        context: context.clone(),
    });
    assert_eq!(
        wire::check_abi(&request, 5).unwrap_err().fault,
        Fault::InvalidRequest
    );
    wire::check_abi(&request, 6).unwrap();
    assert!(context.clone().for_minor(5).credentials.is_none());
    assert!(context.clone().for_minor(5).credential.is_some());
    assert!(context.for_minor(6).credentials.is_some());

    let route: Route = serde_json::from_value(jellyfin_sources_route()).unwrap();
    let mut ctx = HttpContext::anonymous();
    ctx.credential = Some(Credential {
        kind: "jellyfin_stream".into(),
        in_: CredentialIn::Query,
        name: "api_key".into(),
        value: "invalid-ticket".into(),
    });
    assert!(check_context_at(
        &route,
        &ctx,
        ozma_capability::scopes::ScopeRule::Hierarchy,
        Some(5)
    )
    .is_ok());
    assert_eq!(
        check_context_at(
            &route,
            &ctx,
            ozma_capability::scopes::ScopeRule::Hierarchy,
            Some(6)
        )
        .unwrap_err()
        .fault,
        Fault::InvalidRequest
    );
}
