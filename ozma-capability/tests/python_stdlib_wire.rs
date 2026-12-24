// SPDX-License-Identifier: AGPL-3.0-only
//! Cross-language wire smoke tests: the Rust host/edge with synthetic
//! Jellyfin-style credentials against a real Python stdlib worker
//! subprocess over a Unix socket. The fixture is a test-only minimal wire
//! peer using the standard library; it is not the pinned SDK Python runtime
//! and makes no claim of ABI 1.6 SDK Python support.

#![cfg(unix)]

mod common;

use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use ozma_capability::context::REDACTED;
use ozma_capability::host::{
    CallBody, HostConfig, HttpCall, HttpOutcome, NoCoreService, ReplyBody,
};
use ozma_capability::manifest::Method;
use ozma_capability::set::{CoreDescriptor, RoutePolicy};
use serde_json::{json, Value};

use common::{host_with, init_tracing, minimal, signed};

const WORKER: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/tests/fixtures/python_stdlib_wire_worker.py"
);
const STREAM_PATH: &str = "/Videos/00000000-0000-4000-8000-000000000001/stream";

fn core_at(minor: u32) -> CoreDescriptor {
    CoreDescriptor::from_value(&json!({
        "contract": {"major": 1, "minor": minor},
        "contracts": [{"contract": "org.ozma.controller.core", "major": 1, "minor": 0}],
        "topics": [],
        "reserved_routes": []
    }))
    .unwrap()
}

fn worker_manifest(minor: u32) -> Value {
    let mut m = minimal("jellyfin");
    m["contract"] = json!({"major": 1, "minor": minor});
    m["implementation"] = json!("python-process");
    m["routes"] = json!([
        {"id": "jellyfin-stream", "path": "/Videos/{item_id}/stream", "methods": ["GET"],
         "auth": "none", "kind": "http",
         "credential": {"kind": "jellyfin_stream", "sources": [
             {"in": "query", "name": "api_key"},
             {"in": "header", "name": "x-emby-token"},
             {"in": "header", "name": "authorization"}
         ]}}
    ]);
    m
}

fn call() -> HttpCall {
    HttpCall {
        method: Method::Get,
        path: STREAM_PATH.into(),
        query: "api_key=invalid%2Dticket&mediaSourceId=source-1".into(),
        headers: vec![
            ("X-Emby-Token".into(), "valid-header".into()),
            ("Authorization".into(), "valid-auth".into()),
            ("Accept".into(), "application/json".into()),
        ],
        body: CallBody::Empty,
        content_length: None,
        auth: None,
        request_id: None,
        upgrade: false,
        client_cert: None,
    }
}

async fn run_python_worker(
    core_minor: u32,
    offered_minor: u32,
    manifest_minor: u32,
) -> (u32, Value) {
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("wire-smoke.sock");
    let mut config = HostConfig::new(core_at(core_minor));
    config.route_policy = RoutePolicy::from_value(&json!({
        "unauthenticated": {"jellyfin": {}},
        "credential_routes": {"jellyfin": ["jellyfin-stream"]}
    }))
    .unwrap();
    config.connect_timeout = Duration::from_secs(5);
    let host = host_with(config, Arc::new(NoCoreService));
    host.serve_unix(&socket).unwrap();

    let doc = signed(worker_manifest(manifest_minor));
    let ticket = host.admit(&doc).unwrap();
    let env = host.launch_environment(&ticket);
    let mut command = tokio::process::Command::new("python3");
    command
        .arg(WORKER)
        .envs(env)
        .env("OZMA_TEST_OFFER_MINOR", offered_minor.to_string())
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    let child = command.spawn().expect("spawn python3 stdlib wire worker");
    let activation = host.activate(&ticket).await;
    let generation = ticket.generation;
    if let Err(e) = activation {
        drop(child);
        panic!("python worker activation failed: {e}");
    }
    let negotiated = host
        .negotiated_minor("jellyfin", generation)
        .expect("worker connection negotiated");
    let outcome = host.http(call()).await;
    drop(child);
    let body = match outcome {
        HttpOutcome::Response {
            status: 200,
            body: ReplyBody::Bytes(b),
            ..
        } => serde_json::from_slice::<Value>(&b).unwrap(),
        other => panic!("python worker response: {other:?}"),
    };
    (negotiated, body)
}

fn sha256_hex(text: &str) -> String {
    use sha2::Digest;
    sha2::Sha256::digest(text.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

#[tokio::test]
async fn python_stdlib_worker_abi_1_6_ordered_credentials_and_redaction() {
    init_tracing();
    let (negotiated, body) = run_python_worker(6, 6, 6).await;
    assert_eq!(negotiated, 6);
    assert_eq!(body["minor"], 6);
    let context = &body["context_redacted"];
    assert_eq!(context["credential"]["kind"], "jellyfin_stream");
    assert_eq!(context["credential"]["in"], "query");
    assert_eq!(context["credential"]["name"], "api_key");
    assert_eq!(context["credential"]["value"], REDACTED);
    assert_eq!(
        context["credential"]["value_sha256"],
        sha256_hex("invalid-ticket")
    );
    let credentials = context["credentials"].as_array().unwrap();
    assert_eq!(credentials.len(), 3);
    for (entry, (location, name, secret)) in credentials.iter().zip([
        ("query", "api_key", "invalid-ticket"),
        ("header", "x-emby-token", "valid-header"),
        ("header", "authorization", "valid-auth"),
    ]) {
        assert_eq!(entry["kind"], "jellyfin_stream");
        assert_eq!(entry["in"], location);
        assert_eq!(entry["name"], name);
        assert_eq!(entry["value"], REDACTED);
        assert_eq!(entry["value_sha256"], sha256_hex(secret));
    }
    assert_eq!(
        context["credential"]["value_sha256"],
        credentials[0]["value_sha256"]
    );
    assert_eq!(
        body["forwarded_headers"],
        json!([["accept", "application/json"]])
    );
    assert_eq!(body["forwarded_query"], "mediaSourceId=source-1");
    let serialized = body.to_string();
    for secret in ["invalid-ticket", "valid-header", "valid-auth"] {
        assert!(
            !serialized.contains(secret),
            "python response leaked raw synthetic token: {serialized}"
        );
    }
}

#[tokio::test]
async fn python_stdlib_worker_abi_1_5_wire_behavior_unchanged() {
    init_tracing();
    let (negotiated, body) = run_python_worker(6, 5, 2).await;
    assert_eq!(negotiated, 5);
    assert_eq!(body["minor"], 5);
    let context = &body["context_redacted"];
    assert_eq!(context["credential"]["kind"], "jellyfin_stream");
    assert_eq!(context["credential"]["in"], "query");
    assert_eq!(context["credential"]["name"], "api_key");
    assert_eq!(context["credential"]["value"], REDACTED);
    assert_eq!(
        context["credential"]["value_sha256"],
        sha256_hex("invalid-ticket")
    );
    assert!(
        context.get("credentials").is_none(),
        "ABI 1.5 must not carry credentials: {body}"
    );
    assert_eq!(
        body["forwarded_headers"],
        json!([["accept", "application/json"]])
    );
    assert_eq!(body["forwarded_query"], "mediaSourceId=source-1");
    let serialized = body.to_string();
    for secret in ["invalid-ticket", "valid-header", "valid-auth"] {
        assert!(
            !serialized.contains(secret),
            "python response leaked raw synthetic token: {serialized}"
        );
    }
}
