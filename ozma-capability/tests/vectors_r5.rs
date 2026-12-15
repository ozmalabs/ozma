// SPDX-License-Identifier: AGPL-3.0-only
//! The SDK's revision 5 (contract ABI 1.2) vectors, the `revision_5`
//! sections of `capability-wire-v1.json` and `controller-capability-v1.json`
//! (sdk-a47 at 2586ada), through the crate.

mod common;

use common::r5::*;

#[test]
fn manifest_cases_r5() {
    let Some(m) = manifests_file() else { return };
    assert!(manifest_cases(&m, &m["revision_5"], 5) >= 22);
}

#[test]
fn set_cases_r5() {
    let Some(m) = manifests_file() else { return };
    assert!(set_cases(&m, &m["revision_5"], &m["revision_5"]["route_policy"], 5) >= 6);
}

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

use ozma_capability::canonical::{canonical_exact, request_digest, DigestVersion, MAX_NUMBER_CHARS};
use ozma_capability::context::{log_view, HttpContext};
use ozma_capability::edge_rules::{edge_credential, edge_forward, ForwardRendered, NodeAnswer};
use ozma_capability::host::{edge_request_headers, edge_response_headers_at};
use ozma_capability::manifest::{EgressProtocol, Manifest};
use ozma_capability::protocol::{Binding, CoreConnection, ReceiveError, Received};
use ozma_capability::receipts::{Begin, ReceiptScope, Receipts};
use ozma_capability::set::RoutePolicy;
use ozma_capability::wire::{self, CoreReceipts, HelloResult, LeaseGrant};
use serde_json::{json, Value};

fn r5() -> Option<(Value, Value, Value)> {
    let w = wire()?;
    let m = manifests_file()?;
    let r = w["revision_5"].clone();
    Some((w, m, r))
}

fn begin_label(b: Begin) -> Value {
    match b {
        Begin::Run => json!(["run", null]),
        Begin::Wait(_) => json!(["wait", null]),
        Begin::Replay(r) => json!(["replay", result_json(&r)]),
    }
}

#[test]
fn digest() {
    let Some((_, _, r)) = r5() else { return };
    let spec = &r["digest"];
    let env = |n: &str| parse(spec["requests"][n].as_str().unwrap());
    for pair in spec["pairs"].as_array().unwrap() {
        let (a, b) = (env(pair["a"].as_str().unwrap()).digest(), env(pair["b"].as_str().unwrap()).digest());
        assert_eq!(a.get(DigestVersion::V1) == b.get(DigestVersion::V1), pair["v1_equal"] == true, "{pair}");
        assert_eq!(a.get(DigestVersion::V2) == b.get(DigestVersion::V2), pair["v2_equal"] == true, "{pair}");
    }
    let hex = |d: [u8; 32]| d.iter().map(|b| format!("{b:02x}")).collect::<String>();
    for (name, row) in spec["digests"].as_object().unwrap() {
        let d = env(name).digest();
        assert_eq!(hex(d.get(DigestVersion::V1)), row["v1"].as_str().unwrap(), "{name} v1");
        assert_eq!(hex(d.get(DigestVersion::V2)), row["v2"].as_str().unwrap(), "{name} v2");
    }
    for row in spec["exact_canonical"].as_array().unwrap() {
        let v = wire::strict_parse(row["input"].as_str().unwrap().as_bytes()).unwrap();
        assert_eq!(String::from_utf8(canonical_exact(&v)).unwrap(), row["canonical"].as_str().unwrap(), "{row}");
    }
    let _ = request_digest;
    // The collision vector: receipts keyed by digest v2 answer conflict
    // where v1 replayed the wrong result; a restored v1 row answers
    // uncertain for an inexact payload.
    let rs = &spec["receipts"];
    let mut receipts = Receipts::new(rs["ttl_ms"].as_u64().unwrap());
    let scope = ReceiptScope::Instance("audio".into());
    for step in rs["steps"].as_array().unwrap() {
        let e = env(step["request"].as_str().unwrap());
        match step["op"].as_str().unwrap() {
            "begin" => {
                let got = begin_label(receipts.begin(&scope, &e.request_id, e.digest(), step["at"].as_u64().unwrap()));
                assert_eq!(got, step["expect"], "{step}");
            }
            "commit" => receipts.commit(&scope, &e.request_id, e.digest(), wire_result(&step["result"]), step["at"].as_u64().unwrap()),
            "restore" => {
                let version = if step["version"] == "v1" { DigestVersion::V1 } else { DigestVersion::V2 };
                receipts.restore(&scope, &e.request_id, version, e.digest().get(version), wire_result(&step["result"]), step["expires"].as_u64().unwrap());
            }
            other => panic!("{other}"),
        }
    }
}

#[test]
fn numbers() {
    let Some((_, _, r)) = r5() else { return };
    assert_eq!(MAX_NUMBER_CHARS, 1024);
    for row in r["numbers"]["frames"].as_array().unwrap() {
        let got = wire::strict_parse(row["text"].as_str().unwrap().as_bytes());
        assert_eq!(if got.is_ok() { "accept" } else { "close" }, row["expect"].as_str().unwrap(), "{}", row["name"]);
    }
    for row in r["numbers"]["send"].as_array().unwrap() {
        let digits = row["digits"].as_u64().unwrap() as usize;
        let n: Value = serde_json::from_str(&format!("7{}", "0".repeat(digits - 1))).unwrap();
        let env = json!({"protocol_version": 1, "request_id": "n-1", "operation": "event",
            "payload": {"topic": "a.b", "major": 1, "data": {"n": n}}});
        assert_eq!(label(wire::encode_frame(&env)), row["expect"].as_str().unwrap(), "{}", row["name"]);
    }
}

/// A host model over the vector handles with registration records.
#[derive(Default)]
struct Model {
    handles: HashMap<String, Binding>,
    registered: std::collections::BTreeSet<(String, u64)>,
    receipts: Option<CoreReceipts>,
    manifest: Option<Arc<Manifest>>,
}

impl ozma_capability::protocol::HelloGate for Model {
    fn binding(&self, h: &str) -> Option<Binding> {
        self.handles.get(h).cloned()
    }
    fn manifest(&self, _: &Binding) -> Option<Arc<Manifest>> {
        self.manifest.clone()
    }
    fn registered(&self, b: &Binding) -> Option<bool> {
        Some(self.registered.contains(&(b.capability.clone(), b.generation)))
    }
    fn core_receipts(&self) -> CoreReceipts {
        self.receipts.unwrap_or(CoreReceipts::Kept)
    }
}

#[test]
fn hello() {
    let Some((w, m, r)) = r5() else { return };
    let abi = serde_json::from_value(w["core"]["contract"].clone()).unwrap();
    let spec = &r["hello"];
    for name in ["retry", "downgrade", "limit"] {
        let mut model = Model { handles: handles(&w), manifest: Some(Arc::new(manifest(&m, "audio"))), ..Default::default() };
        if name == "downgrade" {
            // Registered, then a restart that lost receipts; the record goes.
            model.receipts = Some(CoreReceipts::Lost);
        }
        let mut conn = CoreConnection::new(abi, 600_000, 8);
        for step in spec[name].as_array().unwrap() {
            let (outcome, result) = match conn.receive(&frame(step["text"].as_str().unwrap()), &model) {
                Ok(Received::Hello(h)) => ("accept".to_string(), Some(serde_json::to_value(&h.result).unwrap())),
                Ok(_) => ("accept".to_string(), None),
                Err(ReceiveError::Close(_)) => ("close".to_string(), None),
                Err(ReceiveError::Refuse(x)) => (ozma_capability::fault::fault_name(x.fault.fault).to_string(), None),
            };
            assert_eq!(outcome, step["expect"].as_str().unwrap(), "{name}: {step}");
            if let Some(expected) = step.get("result") {
                assert_eq!(result.as_ref(), Some(expected), "{name}: {step}");
                let h: HelloResult = serde_json::from_value(expected.clone()).unwrap();
                assert!(h.check_at(h.contract.minor));
            }
            let closed = step.get("closed").and_then(Value::as_bool).unwrap_or(false) || outcome == "close";
            assert_eq!(conn.closed, closed, "{name}: {step}");
        }
    }
    for row in spec["results"].as_array().unwrap() {
        let h: HelloResult = serde_json::from_value(row["result"].clone()).unwrap();
        let ok = h.check_at(row["minor"].as_u64().unwrap() as u32);
        assert_eq!(if ok { "ok" } else { "backend_unavailable" }, row["expect"].as_str().unwrap(), "{}", row["name"]);
        if ok {
            assert_eq!(json!(h.reconnect_core_receipts()), row["core_receipts"], "{}", row["name"]);
        }
    }
}

#[test]
fn fences() {
    let Some((_, _, r)) = r5() else { return };
    let spec = &r["fences"];
    let mut receipts = Receipts::new(600_000);
    let scope = ReceiptScope::Instance("audio".into());
    for step in spec["steps"].as_array().unwrap() {
        let e = parse(spec["requests"][step["request"].as_str().unwrap()].as_str().unwrap());
        let at = step["at"].as_u64().unwrap();
        match step["op"].as_str().unwrap() {
            "begin" => assert_eq!(begin_label(receipts.begin(&scope, &e.request_id, e.digest(), at)), step["expect"], "{step}"),
            "cancel" => receipts.cancel(&scope, &e.request_id, e.digest(), step["effect_started"].as_bool().unwrap(), at),
            "finish" => {
                let recorded = receipts.finish(&scope, &e.request_id, e.digest(), wire_result(&step["result"]), at);
                assert_eq!(if recorded { "recorded" } else { "discarded" }, step["expect"].as_str().unwrap(), "{step}");
            }
            other => panic!("{other}"),
        }
    }
    for row in spec["connection_loss"].as_array().unwrap() {
        let will = row["will_reconnect"] == true;
        for (id, w) in row["inflight"].as_object().unwrap() {
            let got = ozma_capability::client::on_connection_loss(w["receipted"] == true, will);
            assert_eq!(got, row["expect"][id].as_str().unwrap(), "{row}");
        }
    }
}

#[test]
fn leases() {
    let Some((_, m, r)) = r5() else { return };
    let spec = &r["leases"];
    let audio_leased = {
        let mut v = all_manifests(&m)["audio"]["manifest"].clone();
        v["resources"] = spec["audio-leased"]["resources"].clone();
        serde_json::from_value::<Manifest>(v).unwrap()
    };
    let mut none = manifest(&m, "audio");
    none.resources.clear();
    let cred = manifest(&m, "example.credential");
    for case in spec["cases"].as_array().unwrap() {
        let man = match case["manifest"].as_str().unwrap() {
            "audio-leased" => &audio_leased,
            "none" => &none,
            _ => &cred,
        };
        let grants: Option<Vec<LeaseGrant>> =
            (!case["leases"].is_null()).then(|| serde_json::from_value(case["leases"].clone()).unwrap());
        let minor = case["minor"].as_u64().unwrap() as u32;
        let got = label(wire::check_lease_grants_at(man, grants.as_deref(), minor));
        assert_eq!(got, case["expect"].as_str().unwrap(), "{}", case["name"]);
    }
    for row in spec["enforcement"].as_array().unwrap() {
        assert_eq!(json!(wire::network_enforcement(row["provider"].as_str().unwrap())), row["expect"]);
    }
    let grant: LeaseGrant = serde_json::from_value(spec["egress"]["grant"].clone()).unwrap();
    for row in spec["egress"]["cases"].as_array().unwrap() {
        let protocol: EgressProtocol = serde_json::from_value(row["protocol"].clone()).unwrap();
        let got = wire::egress_allows(&grant, protocol, row["host"].as_str().unwrap(), row["port"].as_u64().unwrap() as u32);
        assert_eq!(got, row["expect"] == true, "{row}");
    }
}

/// `head` and `hop_by_hop`: a HEAD result has no body and keeps the GET
/// length; Connection-listed headers are hop-by-hop.
#[test]
fn http_framing() {
    let Some((_, _, r)) = r5() else { return };
    for row in r["head"].as_array().unwrap() {
        let res = &row["result"];
        let headers: Vec<(String, String)> = serde_json::from_value(res["headers"].clone()).unwrap();
        let got = wire::check_result_headers(row["method"].as_str().unwrap(), &headers, res["body_b64"].as_str(), res["streamed"] == true);
        let got = match got {
            Ok(Some(n)) => json!(n),
            Ok(None) => Value::Null,
            Err(f) => json!(ozma_capability::fault::fault_name(f.fault)),
        };
        assert_eq!(got, row["expect"], "{}", row["name"]);
    }
    let hop = &r["hop_by_hop"];
    let req: Vec<(String, String)> = serde_json::from_value(hop["request"]["in"].clone()).unwrap();
    let want: Vec<(String, String)> = serde_json::from_value(hop["request"]["expect"].clone()).unwrap();
    assert_eq!(edge_request_headers(req), want);
    let resp: Vec<(String, String)> = serde_json::from_value(hop["response"]["in"].clone()).unwrap();
    let want: Vec<(String, String)> = serde_json::from_value(hop["response"]["expect"].clone()).unwrap();
    assert_eq!(edge_response_headers_at("x", "r", resp, &RoutePolicy::default(), false, 0), want);
}

#[test]
fn streams() {
    let Some((w, m, r)) = r5() else { return };
    for row in r["rpc_body_limit"].as_array().unwrap() {
        let got = wire::rpc_body_limit(row["received"].as_u64().unwrap(), row["limit"].as_u64());
        assert_eq!(got.map(|g| result_json(&g)).unwrap_or(Value::Null), row["expect"], "{row}");
    }
    for row in r["answered_body_close"].as_array().unwrap() {
        let code = wire::answered_body_close(&wire_result(&row["answer"]));
        assert_eq!(json!({"chunk": "close", "close_code": code}), row["expect"], "{row}");
        let end = wire::request_body_end(Some(code), 0, None);
        assert_eq!(end == wire::BodyEnd::TooLarge, code == 1009, "{row}");
    }
    let spec = &r["stream_ids"];
    for case in spec["cases"].as_array().unwrap() {
        let op = case["operation"].as_str().unwrap();
        let rid = case["request_id"].as_str().unwrap();
        let payload = match op {
            "rpc" => json!({"contract": "org.ozma.controller.core", "major": 1, "method": "nodes.list", "args": {}, "timeout_ms": 1000}),
            "http" => json!({"route": "r", "method": "GET", "path": "/", "headers": [], "timeout_ms": 1000, "context": {}}),
            _ => json!({"topic": "org.ozma.controller.audio.x", "major": 1, "data": {}}),
        };
        // http is core-to-capability; test it on the capability end's view
        // through the shared check.
        let open: Vec<&str> = spec["open"].as_array().unwrap().iter().map(|v| v.as_str().unwrap()).collect();
        let got = label(ozma_capability::protocol::check_stream_id(op, rid, &|id| open.contains(&id)));
        assert_eq!(got, case["expect"].as_str().unwrap(), "{case}");
        let _ = &payload;
    }
    let b = &r["backoff"];
    let d = wire::reconnect_delays(wire::RECONNECT_INITIAL_MS, wire::RECONNECT_MAX_DELAY_MS, wire::RECONNECT_GIVE_UP_MS);
    assert_eq!(json!(d), b["expect"]);
    let c = &b["custom"];
    let d = wire::reconnect_delays(c["initial_ms"].as_u64().unwrap(), c["max_ms"].as_u64().unwrap(), c["give_up_ms"].as_u64().unwrap());
    assert_eq!(json!(d), c["expect"]);
    let _ = (w, m);
}

#[test]
fn credential_edge() {
    let Some((_, m, r)) = r5() else { return };
    let cred = manifest(&m, "example.credential");
    let spec = &r["credential_edge"];
    for case in spec["cases"].as_array().unwrap() {
        let route = cred.route(case["route"].as_str().unwrap()).unwrap();
        let headers: Vec<(String, String)> = serde_json::from_value(case["headers"].clone()).unwrap();
        let (c, h, q) = edge_credential(route, &headers, case["query"].as_str().unwrap());
        let got = json!([c, h, q]);
        assert_eq!(got, case["expect"], "{case}");
    }
    let log = &spec["log"];
    let frame: Value = serde_json::from_str(log["text"].as_str().unwrap()).unwrap();
    let view = log_view(&frame);
    assert_eq!(view["payload"]["context"]["credential"], log["expect_credential"]);
    let secret = log["secret"].as_str().unwrap();
    assert!(!view.to_string().contains(secret));
    let env = parse(log["text"].as_str().unwrap());
    let wire::Request::Http(p) = &env.request else { panic!() };
    // Debug of the context never shows the value either.
    assert!(!format!("{:?}", p.context).contains(secret));
    let _: &HttpContext = &p.context;
}

#[test]
fn cookies() {
    let Some((_, _, r)) = r5() else { return };
    let spec = &r["cookies"];
    let now = spec["now"].as_i64().unwrap();
    for (policy, cases) in [(&spec["policy"], &spec["cases"]), (&spec["unlisted_policy"], &spec["unlisted"])] {
        let policy = RoutePolicy::from_value(policy).unwrap();
        for case in cases.as_array().unwrap() {
            let got = edge_response_headers_at(
                "identity-services",
                case["route"].as_str().unwrap(),
                vec![("set-cookie".into(), case["value"].as_str().unwrap().into())],
                &policy,
                case["plain_http"] == true,
                now,
            );
            assert_eq!(!got.is_empty(), case["expect"] == true, "{case}");
        }
    }
}

/// A forward vector's node as the edge has read it.
pub fn node_answer(node: &Value) -> NodeAnswer {
    if node["unreachable"] == true {
        return NodeAnswer::Unreachable;
    }
    let headers: Vec<(String, String)> = serde_json::from_value(node["headers"].clone()).unwrap();
    let body = if let Some(j) = node.get("json") {
        Some(serde_json::to_vec(j).unwrap())
    } else {
        node.get("body").and_then(Value::as_str).map(|b| b.as_bytes().to_vec())
    };
    NodeAnswer::Response { status: node["status"].as_u64().unwrap() as u16, headers, body }
}

pub fn rendered(r: ForwardRendered) -> Value {
    match r {
        ForwardRendered::Node { status, headers } => json!([status, headers, "node"]),
        ForwardRendered::Edge { status, body } => json!([status, [["content-type", "application/json"]], body]),
    }
}

#[test]
fn forward() {
    let Some((_, m, r)) = r5() else { return };
    let cred = manifest(&m, "example.credential");
    for case in r["forward"]["cases"].as_array().unwrap() {
        let route = cred.route(case["route"].as_str().unwrap()).unwrap();
        let got = rendered(edge_forward(route, &node_answer(&case["node"])));
        assert_eq!(got, case["expect"], "{case}");
        assert!(got[0] != 401 && got[0] != 403);
    }
}

#[test]
fn calls() {
    let Some((_, _, r)) = r5() else { return };
    let spec = &r["calls"];
    for row in spec["timeouts"].as_array().unwrap() {
        let handling = row.get("handling").map(|h| (h["received_at"].as_u64().unwrap(), h["timeout_ms"].as_u64().unwrap()));
        let got = wire::call_timeout_ms(row["requested_ms"].as_u64(), handling, row["now"].as_u64().unwrap_or(0));
        let got = match got {
            Ok(t) => json!(t),
            Err(f) => json!(ozma_capability::fault::fault_name(f.fault)),
        };
        assert_eq!(got, row["expect"], "{}", row["name"]);
    }
    for row in spec["core_deadlines"].as_array().unwrap() {
        let obo = row.get("on_behalf_of").map(|o| (o["dispatched_at"].as_u64().unwrap(), o["timeout_ms"].as_u64().unwrap()));
        let got = wire::core_call_deadline_ms(row["payload"]["timeout_ms"].as_u64().unwrap(), row["received_at"].as_u64().unwrap(), obo);
        assert_eq!(json!(got), row["expect"], "{row}");
    }
}

#[test]
fn messages() {
    let Some((_, _, r)) = r5() else { return };
    for case in r["messages"]["cases"].as_array().unwrap() {
        let size = case["size"].as_u64().unwrap();
        let max = case["max_message_bytes"].as_u64().unwrap();
        assert_eq!(json!(size.div_ceil(max)), case["parts"]);
        let plan = wire::websocket_message(size as usize, max, 1);
        let got = match plan {
            wire::MessagePlan::TooBig => json!({"chunk": "close", "close_code": 1009}),
            wire::MessagePlan::Fragments(n) => json!({"fragments": n}),
            wire::MessagePlan::Send => json!("send"),
        };
        assert_eq!(got, case["whole"], "{case}");
    }
}

#[test]
fn frames() {
    let Some((w, m, r)) = r5() else { return };
    let mut ran = 0;
    for row in r["frames"].as_array().unwrap() {
        let (outcome, _) = classify(&w, &m, row);
        assert_eq!(outcome, row["expected"].as_str().unwrap(), "{}", row["name"]);
        ran += 1;
    }
    assert!(ran >= 6);
    let _: BTreeMap<String, Value> = BTreeMap::new();
}
