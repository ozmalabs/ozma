// SPDX-License-Identifier: AGPL-3.0-only
//! The SDK's revision 6 (contract ABI 1.3) vectors, the `revision_6`
//! sections of `capability-wire-v1.json` and `controller-capability-v1.json`
//! (sdk-a47 at 2586ada), through the crate.

mod common;

use common::r5::*;

#[test]
fn manifest_cases_r6() {
    let Some(m) = manifests_file() else { return };
    assert!(manifest_cases(&m, &m["revision_6"], 6) >= 30);
}

#[test]
fn set_cases_r6() {
    let Some(m) = manifests_file() else { return };
    assert!(set_cases(&m, &m["revision_6"], &m["revision_5"]["route_policy"], 6) >= 2);
}

use ozma_capability::edge::{edge_fault, ErrorProfile};
use ozma_capability::edge_rules::{edge_forward, typed_match, ForwardRendered, NodeAnswer, FORWARD_INSPECT_BYTES};
use ozma_capability::fault::http_status;
use ozma_capability::manifest::TypedBody;
use ozma_capability::protocol::{CoreConnection, ReceiveError};
use ozma_capability::wire;
use serde_json::{json, Value};

/// A forward vector's node with `pad` applied: `member` grown with `x`
/// until the compact body is exactly `bytes` long.
fn padded(node: &Value) -> Value {
    let Some(pad) = node.get("pad") else { return node.clone() };
    let mut node = node.clone();
    let mut value: serde_json::Map<String, Value> = serde_json::from_str(node["body"].as_str().unwrap()).unwrap();
    let base = serde_json::to_vec(&value).unwrap().len();
    let bytes = pad["bytes"].as_u64().unwrap() as usize;
    value.insert(pad["member"].as_str().unwrap().into(), json!("x".repeat(bytes - base)));
    let body = serde_json::to_string(&value).unwrap();
    assert_eq!(body.len(), bytes);
    node["body"] = json!(body);
    node.as_object_mut().unwrap().remove("pad");
    node
}

fn answer(node: &Value) -> NodeAnswer {
    if node["unreachable"] == true {
        return NodeAnswer::Unreachable;
    }
    let headers: Vec<(String, String)> = serde_json::from_value(node["headers"].clone()).unwrap();
    let body = if let Some(j) = node.get("json") {
        Some(serde_json::to_vec(j).unwrap())
    } else {
        // The edge reads at most the limit plus one byte.
        node.get("body").and_then(Value::as_str).map(|b| b.as_bytes()[..b.len().min(FORWARD_INSPECT_BYTES + 1)].to_vec())
    };
    NodeAnswer::Response { status: node["status"].as_u64().unwrap() as u16, headers, body }
}

fn rendered(r: ForwardRendered) -> Value {
    match r {
        ForwardRendered::Node { status, headers } => json!([status, headers, "node"]),
        ForwardRendered::Edge { status, body } => json!([status, [["content-type", "application/json"]], body]),
    }
}

#[test]
fn forward() {
    let (Some(w), Some(m)) = (wire(), manifests_file()) else { return };
    assert_eq!(w["revision_6"]["forward"]["inspect_bytes"], json!(FORWARD_INSPECT_BYTES));
    let typed = manifest(&m, "example.typed");
    let mut ran = 0;
    for case in w["revision_6"]["forward"]["cases"].as_array().unwrap() {
        let route = typed.route(case["route"].as_str().unwrap()).unwrap();
        let node = padded(&case["node"]);
        let got = rendered(edge_forward(route, &answer(&node)));
        assert_eq!(got, case["expect"], "{}", case["name"]);
        assert!(got[0] != 401 && got[0] != 403);
        ran += 1;
    }
    assert!(ran >= 20);
    // Routes without pass_typed render exactly as revision 5 says.
    let cred = manifest(&m, "example.credential");
    for case in w["revision_5"]["forward"]["cases"].as_array().unwrap() {
        let route = cred.route(case["route"].as_str().unwrap()).unwrap();
        assert_eq!(rendered(edge_forward(route, &answer(&case["node"]))), case["expect"], "{case}");
    }
}

#[test]
fn predicates() {
    let Some(w) = wire() else { return };
    let mut ran = 0;
    for row in w["revision_6"]["predicates"].as_array().unwrap() {
        let schema: TypedBody = serde_json::from_value(row["schema"].clone()).unwrap();
        let value = match row.get("value_text") {
            Some(t) => wire::strict_parse(t.as_str().unwrap().as_bytes()).unwrap(),
            None => row["value"].clone(),
        };
        assert_eq!(typed_match(&schema, &value), row["expect"] == true, "{row}");
        ran += 1;
    }
    assert!(ran >= 20);
}

#[test]
fn fault_codes() {
    let (Some(w), Some(m)) = (wire(), manifests_file()) else { return };
    let spec = &w["revision_6"]["fault_codes"];
    let mut ran = 0;
    for row in spec["frames"].as_array().unwrap() {
        let (outcome, value) = classify(&w, &m, row);
        assert_eq!(outcome, row["expected"].as_str().unwrap(), "{}", row["name"]);
        if outcome == "accept" {
            let sent: Value = serde_json::from_str(row["text"].as_str().unwrap()).unwrap();
            assert_eq!(result_json(&value.unwrap()), sent["result"], "{}", row["name"]);
        }
        ran += 1;
    }
    assert!(ran >= 15);
    for row in spec["send"].as_array().unwrap() {
        let fault = ozma_capability::fault::parse_fault(row["fault"].as_str().unwrap()).unwrap();
        let got = wire::fault_result(fault, row["code"].as_str(), row["minor"].as_u64().unwrap() as u32);
        assert_eq!(result_json(&got), row["expect"], "{row}");
    }
    for row in spec["relay"].as_array().unwrap() {
        let got = wire::result_at(&wire_result(&row["result"]), row["minor"].as_u64().unwrap() as u32);
        assert_eq!(result_json(&got), row["expect"], "{row}");
    }
    for row in spec["edge"].as_array().unwrap() {
        let profile = if row["profile"] == "legacy" { ErrorProfile::Legacy } else { ErrorProfile::A4 };
        let Err(f) = wire_result(&row["result"]) else { panic!() };
        let (status, body) = edge_fault(profile, &f, None);
        assert_eq!(json!([status, body]), row["expect"], "{row}");
        assert_eq!(status, http_status(f.fault));
    }
}

#[test]
fn hello() {
    let (Some(w), Some(m)) = (wire(), manifests_file()) else { return };
    let spec = &w["revision_6"]["hello"];
    let abi = serde_json::from_value(w["core"]["contract"].clone()).unwrap();
    let gate = Handles { handles: handles(&w), manifest: std::sync::Arc::new(manifest(&m, spec["manifest"].as_str().unwrap())) };
    for row in spec["cases"].as_array().unwrap() {
        let mut conn = CoreConnection::new(abi, 600_000, 8);
        let env = json!({"protocol_version": 1, "request_id": "hello-6", "operation": "hello",
            "payload": {"contract": row["offered"], "launch_handle": "lh-audio-7f3a9c2e"}});
        let got = match conn.receive(&frame(&env.to_string()), &gate) {
            Ok(_) => "accept".to_string(),
            Err(ReceiveError::Close(_)) => "close".to_string(),
            Err(ReceiveError::Refuse(r)) => ozma_capability::fault::fault_name(r.fault.fault).to_string(),
        };
        assert_eq!(got, row["expect"].as_str().unwrap(), "{row}");
    }
}
