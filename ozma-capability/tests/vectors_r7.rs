// SPDX-License-Identifier: AGPL-3.0-only
//! The SDK's revision 7 (contract ABI 1.4) vectors, the `revision_7`
//! sections of `capability-wire-v1.json` and `controller-capability-v1.json`
//! (sdk-a47 at 2586ada), through the crate.

mod common;

use common::r5::*;

#[test]
fn manifest_cases_r7() {
    let Some(m) = manifests_file() else { return };
    assert!(manifest_cases(&m, &m["revision_7"], 7) >= 11);
}

#[test]
fn set_cases_r7() {
    let Some(m) = manifests_file() else { return };
    assert!(set_cases(&m, &m["revision_7"], &m["revision_7"]["route_policy"], 7) >= 8);
}

use std::collections::HashMap;

use ozma_capability::edge_rules::{edge_credential, edge_optional_session, SessionRecord, SessionStore};
use ozma_capability::host::edge_request_headers;
use ozma_capability::protocol::{CoreConnection, ReceiveError, Received};
use ozma_capability::scopes::Scope;
use ozma_capability::wire::{self, Operation};
use ozma_capability::Rules;
use serde_json::{json, Value};

#[test]
fn authorization_r7() {
    let Some(m) = manifests_file() else { return };
    assert!(authorization(&m, &m["revision_7"], 7, 4) >= 20);
}

struct Sessions(HashMap<String, SessionRecord>);

impl SessionStore for Sessions {
    fn lookup(&self, v: &str) -> Option<SessionRecord> {
        self.0.get(v).cloned()
    }
}

fn sessions(w: &Value) -> Sessions {
    Sessions(
        w["revision_7"]["sessions"]
            .as_object()
            .unwrap()
            .iter()
            .map(|(k, v)| {
                let scopes: Vec<Scope> = serde_json::from_value(v["scopes"].clone()).unwrap();
                (k.clone(), SessionRecord { user: v["user"].as_str().unwrap().into(), scopes, session: v["session"].as_str().unwrap().into(), authenticated_at_ms: None })
            })
            .collect(),
    )
}

fn inbound(m: &ozma_capability::manifest::Manifest, payload: Value, minor: u32) -> String {
    let rules = Rules::default();
    match wire::parse_request(&json!(1), "edge-7".into(), Operation::Http, payload) {
        Ok(env) => label(wire::check_abi(&env.request, minor).and_then(|_| {
            ozma_capability::protocol::check_inbound(m, &env, rules.scopes, &*rules.routes, &*rules.topics)
        })),
        Err(_) => "invalid_request".into(),
    }
}

#[test]
fn edge() {
    let (Some(w), Some(m)) = (wire(), manifests_file()) else { return };
    let session = manifest(&m, "example.session");
    let store = sessions(&w);
    let mut ran = 0;
    for case in w["revision_7"]["edge"]["cases"].as_array().unwrap() {
        let name = case["name"].as_str().unwrap();
        let route = session.route(case["route"].as_str().unwrap()).unwrap();
        let headers: Vec<(String, String)> = serde_json::from_value(case["headers"].clone()).unwrap();
        let got = edge_optional_session(route, &headers, &store);
        let got_v = serde_json::to_value(&got).unwrap();
        assert_eq!(got_v, case["expect"], "{name}");
        if got_v != json!({}) {
            let payload = json!({"route": route.id, "method": "GET", "path": route.path, "query": "", "headers": [],
                "timeout_ms": 30000, "context": got_v});
            assert_eq!(inbound(&session, payload.clone(), 4), "ok", "{name}");
            if got.auth_failed.is_some() {
                assert_eq!(inbound(&session, payload, 3), "invalid_request", "{name}");
            }
        }
        ran += 1;
    }
    assert!(ran >= 12);
    // One forwarded userinfo request with a credential and a session.
    let spec = &w["revision_7"]["edge"]["request"];
    let route = session.route(spec["route"].as_str().unwrap()).unwrap();
    let headers: Vec<(String, String)> = serde_json::from_value(spec["headers"].clone()).unwrap();
    let (credential, rest, query) = edge_credential(route, &headers, spec["query"].as_str().unwrap());
    let mut context = edge_optional_session(route, &headers, &store);
    context.credential = credential;
    assert_eq!(serde_json::to_value(&context).unwrap(), spec["expect_context"]);
    let forwarded = edge_request_headers(rest);
    assert_eq!(json!(forwarded), spec["expect_headers"]);
    assert!(!json!(forwarded).to_string().contains("ozma_session"));
    let payload = json!({"route": route.id, "method": "GET", "path": route.path, "query": query, "headers": forwarded,
        "timeout_ms": 30000, "context": context});
    assert_eq!(inbound(&session, payload, 4), "ok");
}

#[test]
fn hello() {
    let (Some(w), Some(m)) = (wire(), manifests_file()) else { return };
    hello_cases(&w, &m, &w["revision_7"]["hello"]);
}

/// `hello` sections of revisions 6 and 7: a minor offered for a manifest.
pub fn hello_cases(w: &Value, m: &Value, spec: &Value) {
    let abi = serde_json::from_value(w["core"]["contract"].clone()).unwrap();
    let gate = Handles { handles: handles(w), manifest: std::sync::Arc::new(manifest(m, spec["manifest"].as_str().unwrap())) };
    for row in spec["cases"].as_array().unwrap() {
        let mut conn = CoreConnection::new(abi, 600_000, 8);
        let env = json!({"protocol_version": 1, "request_id": "hello-7", "operation": "hello",
            "payload": {"contract": row["offered"], "launch_handle": "lh-audio-7f3a9c2e"}});
        let got = match conn.receive(&frame(&env.to_string()), &gate) {
            Ok(Received::Hello(_)) => "accept".to_string(),
            Ok(_) => "accept".to_string(),
            Err(ReceiveError::Close(_)) => "close".to_string(),
            Err(ReceiveError::Refuse(r)) => ozma_capability::fault::fault_name(r.fault.fault).to_string(),
        };
        assert_eq!(got, row["expect"].as_str().unwrap(), "{row}");
    }
}
