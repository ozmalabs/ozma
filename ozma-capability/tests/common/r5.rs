// SPDX-License-Identifier: AGPL-3.0-only
//! Helpers shared by the revision 5, 6 and 7 vector tests.
#![allow(dead_code)]

use std::collections::BTreeMap;

use ozma_capability::manifest::{Manifest, ManifestDocument, ManifestError};
use ozma_capability::routes::TemplateMatcher;
use ozma_capability::set::{verify_set, CoreDescriptor, RoutePolicy, SetRules};
use ozma_capability::signing::{check_signature_shape, UnknownAlgorithms};
use ozma_capability::topics::WildcardTopics;
use serde_json::Value;

use super::{golden, patched};

pub fn wire() -> Option<Value> {
    golden("capability-wire-v1.json")
}

pub fn manifests_file() -> Option<Value> {
    golden("controller-capability-v1.json")
}

/// Parse a manifest document: schema, signature shape and single-manifest rules.
pub fn doc(v: &Value) -> Result<ManifestDocument, ManifestError> {
    let d = ManifestDocument::from_value(v.clone())?;
    check_signature_shape(&d.signatures, ozma_crypto_suite::default_registry(), UnknownAlgorithms::Ignore)?;
    ozma_capability::manifest::validate_rules(&d.manifest, &TemplateMatcher)?;
    Ok(d)
}

/// The documents of a revision's set by ID: draft 1's, `example.edge` and
/// the example manifests of revisions 5 up to `upto`.
pub fn docs_upto(m: &Value, upto: u32) -> BTreeMap<String, Value> {
    let mut out: BTreeMap<String, Value> =
        m["manifests"].as_object().unwrap().iter().map(|(k, v)| (k.clone(), v.clone())).collect();
    out.insert("example.edge".into(), m["manifests_r4"]["example.edge"].clone());
    for r in 5..=upto {
        for (k, v) in m[format!("manifests_r{r}")].as_object().unwrap() {
            out.insert(k.clone(), v.clone());
        }
    }
    out
}

/// Every manifest by ID (all revisions), for `manifest` lookups.
pub fn all_manifests(m: &Value) -> BTreeMap<String, Value> {
    let mut out = docs_upto(m, 7);
    for (k, v) in m["manifests_r4"].as_object().unwrap() {
        out.insert(k.clone(), v.clone());
    }
    out
}

pub fn manifest(m: &Value, id: &str) -> Manifest {
    doc(&all_manifests(m)[id]).unwrap().manifest
}

pub fn expect_reject(result: Result<impl std::fmt::Debug, ManifestError>, case: &Value) {
    let reason = case["reason"].as_str().unwrap();
    let name = case["name"].as_str().unwrap();
    match result {
        Ok(v) => panic!("{name}: accepted {v:?}, expected {reason}"),
        Err(e) if reason == "schema" => assert!(e.is_schema(), "{name}: {e} is not a schema error"),
        Err(e) => {
            assert!(!e.is_schema(), "{name}: schema error {e}, expected rule {reason}");
            assert!(e.to_string().contains(reason), "{name}: {e} does not contain {reason}");
        }
    }
}

/// `manifest_cases` of a revision: the named manifest patched.
pub fn manifest_cases(m: &Value, revision: &Value, upto: u32) -> usize {
    let all = docs_upto(m, upto);
    let mut ran = 0;
    for case in revision["manifest_cases"].as_array().unwrap() {
        let v = patched(&all[case["manifest"].as_str().unwrap()], case["patch"].as_array().unwrap());
        let result = doc(&v);
        if case["expected"] == "accept" {
            assert!(result.is_ok(), "{}: {:?}", case["name"], result.err());
        } else {
            expect_reject(result.map(|_| ()), case);
        }
        ran += 1;
    }
    ran
}

/// `set_cases` of a revision: the revision's set against its core and
/// local policy (`route_policy_patch` merged at the top level).
pub fn set_cases(m: &Value, revision: &Value, policy_of: &Value, upto: u32) -> usize {
    let mut ran = 0;
    for case in revision["set_cases"].as_array().unwrap() {
        let mut ds = docs_upto(m, upto);
        let mut core = revision["core"].clone();
        for p in case["patch"].as_array().unwrap() {
            if p.get("core").is_some() {
                core = patched(&core, std::slice::from_ref(p));
            } else {
                let id = p["manifest"].as_str().unwrap();
                let v = patched(&ds[id], std::slice::from_ref(p));
                ds.insert(id.into(), v);
            }
        }
        let mut policy = policy_of.clone();
        for (k, v) in case.get("route_policy_patch").and_then(Value::as_object).into_iter().flatten() {
            policy[k] = v.clone();
        }
        let policy = RoutePolicy::from_value(&policy).expect("route policy");
        let result = CoreDescriptor::from_value(&core).and_then(|core| {
            let parsed: Vec<ManifestDocument> = ds.values().map(doc).collect::<Result<_, _>>()?;
            let ms: Vec<&Manifest> = parsed.iter().map(|d| &d.manifest).collect();
            let rules = SetRules { routes: &TemplateMatcher, topics: &WildcardTopics, policy: &policy };
            verify_set(&ms, &core, &rules).map(|p| p.order)
        });
        if case["expected"] == "accept" {
            let order = result.unwrap_or_else(|e| panic!("{}: {e}", case["name"]));
            let mut got = order.clone();
            got.sort();
            assert_eq!(got, ds.keys().cloned().collect::<Vec<_>>(), "{}", case["name"]);
        } else {
            expect_reject(result, case);
        }
        ran += 1;
    }
    ran
}

// ---------------------------------------------------------------------------
// Frames

use std::collections::HashMap;
use std::sync::Arc;

use ozma_capability::fault::fault_name;
use ozma_capability::manifest::RouteKind;
use ozma_capability::protocol::{
    check_core_request, Binding, CapabilityFrameError, CoreConnection, HelloGate, ReceiveError, Received,
};
use ozma_capability::streams::StreamKind;
use ozma_capability::wire::{self, Phase, Request, RequestEnvelope, Sent, WireResult};
use ozma_capability::Rules;

pub fn frame(text: &str) -> Vec<u8> {
    let mut out = (text.len() as u32).to_be_bytes().to_vec();
    out.extend_from_slice(text.as_bytes());
    out
}

pub fn parse(text: &str) -> RequestEnvelope {
    let wire::Envelope::Request { protocol_version, request_id, operation, payload } =
        wire::parse_envelope(text.as_bytes()).unwrap()
    else {
        panic!("not a request: {text}")
    };
    wire::parse_request(&protocol_version, request_id, operation, payload).unwrap()
}

pub fn label<T>(r: Result<T, ozma_capability::FaultError>) -> String {
    match r {
        Ok(_) => "ok".into(),
        Err(f) => fault_name(f.fault).into(),
    }
}

pub fn handles(w: &Value) -> HashMap<String, Binding> {
    w["core"]["handles"]
        .as_object()
        .unwrap()
        .iter()
        .map(|(h, b)| (h.clone(), Binding { capability: b[0].as_str().unwrap().into(), generation: b[1].as_u64().unwrap() }))
        .collect()
}

/// A gate over the vector handles bound to one manifest, without records.
pub struct Handles {
    pub handles: HashMap<String, Binding>,
    pub manifest: Arc<Manifest>,
}

impl HelloGate for Handles {
    fn binding(&self, h: &str) -> Option<Binding> {
        self.handles.get(h).cloned()
    }
    fn manifest(&self, _: &Binding) -> Option<Arc<Manifest>> {
        Some(self.manifest.clone())
    }
}

fn sent_of(s: &str) -> Sent {
    match s {
        "http" | "http:http" => Sent::Http(RouteKind::Http),
        "http:websocket" => Sent::Http(RouteKind::Websocket),
        "rpc" => Sent::Rpc,
        "rpc:stream" => Sent::RpcStream,
        "lifecycle:health" => Sent::Lifecycle(Phase::Health),
        other => panic!("unknown outstanding {other}"),
    }
}

fn kind_of(s: &str) -> StreamKind {
    match s {
        "http" => StreamKind::Http,
        "websocket" => StreamKind::Websocket,
        "rpc" => StreamKind::Rpc,
        other => panic!("unknown stream kind {other}"),
    }
}

/// The outcome of a frame vector (`sender`, `minor`, `manifest`, `text`,
/// `outstanding`, `streams`, `stream_kinds`): core-sent frames through the
/// capability end, capability-sent frames through the core's classifier on
/// a connection bound to audio generation 7. Returns the outcome and, for
/// an accepted response, its result.
pub fn classify(w: &Value, m: &Value, row: &Value) -> (String, Option<WireResult>) {
    let rules = Rules::default();
    let minor = row["minor"].as_u64().unwrap() as u32;
    let manifest = Arc::new(manifest(m, row.get("manifest").and_then(Value::as_str).unwrap_or("audio")));
    let text = row["text"].as_str().unwrap();
    if row["sender"] == "core" {
        let outcome = match check_core_request(text.as_bytes(), &manifest, &rules, minor) {
            Ok(Some(env)) => match &env.request {
                Request::Lifecycle(p) if p.phase == Phase::Register && minor >= 1 => {
                    label(wire::check_lease_grants_at(&manifest, p.leases.as_deref(), minor)).replace("ok", "accept")
                }
                _ => "accept".into(),
            },
            Ok(None) => "discard".into(),
            Err(CapabilityFrameError::NotARequest) => "accept".into(),
            Err(CapabilityFrameError::Close(_)) => "close".into(),
            Err(CapabilityFrameError::Refuse(_, f)) => fault_name(f.fault).into(),
        };
        return (outcome, None);
    }
    let abi = serde_json::from_value(w["core"]["contract"].clone()).unwrap();
    let mut conn = CoreConnection::new(abi, 600_000, 8);
    conn.bind(
        Binding { capability: "audio".into(), generation: 7 },
        ozma_capability::manifest::Abi { major: 1, minor },
        Some(manifest.clone()),
    );
    for (id, s) in row.get("outstanding").and_then(Value::as_object).into_iter().flatten() {
        conn.outstanding.insert(id.clone(), sent_of(s.as_str().unwrap()));
    }
    for (id, seq) in row.get("streams").and_then(Value::as_object).into_iter().flatten() {
        conn.streams.open_at(id, seq.as_u64().unwrap(), 0);
    }
    for (id, k) in row.get("stream_kinds").and_then(Value::as_object).into_iter().flatten() {
        conn.streams.set_kind(id, kind_of(k.as_str().unwrap()));
    }
    let gate = Handles { handles: handles(w), manifest };
    match conn.receive(&frame(text), &gate) {
        Ok(Received::Response { invalid: true, .. }) => ("backend_unavailable".into(), None),
        Ok(Received::Response { result, .. }) => ("accept".into(), Some(result)),
        Ok(_) => ("accept".into(), None),
        Err(ReceiveError::Close(_)) => ("close".into(), None),
        Err(ReceiveError::Refuse(r)) => (fault_name(r.fault.fault).into(), None),
    }
}

pub fn result_json(r: &WireResult) -> Value {
    wire::result_value(r)
}

pub fn wire_result(v: &Value) -> WireResult {
    match (v.get("Ok"), v.get("Err")) {
        (Some(ok), _) => Ok(ok.clone()),
        (_, Some(e)) => {
            let fault = ozma_capability::fault::parse_fault(e.as_str().unwrap()).unwrap();
            Err(wire::WireFault { fault, code: v.get("code").and_then(Value::as_str).map(String::from) })
        }
        _ => panic!("{v}"),
    }
}

/// `authorization` cases of a revision: the capability end's inbound check
/// at the case's minor and, from `core_minor`, the core's recheck of the
/// context; the receipt class.
pub fn authorization(m: &Value, revision: &Value, upto: u32, core_minor: u32) -> usize {
    use ozma_capability::wire::Operation;
    let rules = Rules::default();
    let mut ran = 0;
    for case in revision["authorization"].as_array().unwrap() {
        let name = case["name"].as_str().unwrap();
        let owner = doc(&docs_upto(m, upto)[case.get("capability").and_then(Value::as_str).unwrap_or("example.session")]).unwrap().manifest;
        let minor = case["minor"].as_u64().unwrap() as u32;
        let payload = serde_json::json!({"route": case["route"], "method": case["method"], "path": case["path"], "query": "",
            "headers": [], "timeout_ms": 30000, "context": case["context"]});
        let route = owner.route(case["route"].as_str().unwrap()).unwrap();
        let got = match wire::parse_request(&serde_json::json!(1), "az-5".into(), Operation::Http, payload) {
            Ok(env) => {
                let inbound = wire::check_abi(&env.request, minor).and_then(|_| {
                    ozma_capability::protocol::check_inbound(&owner, &env, rules.scopes, &*rules.routes, &*rules.topics)
                });
                let inbound = label(inbound);
                if minor >= core_minor {
                    let Request::Http(p) = &env.request else { unreachable!() };
                    let core = label(ozma_capability::protocol::check_context(route, &p.context, rules.scopes));
                    assert_eq!(core, inbound, "{name}: core and capability agree");
                }
                inbound
            }
            Err(_) => "invalid_request".into(),
        };
        assert_eq!(got, case["expect"].as_str().unwrap(), "{name}");
        assert_eq!(
            serde_json::json!(ozma_capability::receipts::needs_receipt(Operation::Http, Some(route))),
            case["receipt"],
            "{name} receipt"
        );
        ran += 1;
    }
    ran
}
