// SPDX-License-Identifier: AGPL-3.0-only
//! Runs the SDK conformance vectors (`controller-capability-v1.json`,
//! `capability-wire-v1.json`) through the crate.
//!
//! The vectors are read from `$OZMA_CAPABILITY_VECTORS` or, by default, the
//! A4 worktree next to this one (`../../sdk-a47/conformance/golden`). When
//! neither exists the tests print why and pass without running.

mod common;

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

use ozma_capability::fault::{fault_name, http_status, parse_fault, Fault, FAULTS};
use ozma_capability::lifecycle::{Fence, FenceVerdict, Lifecycle};
use ozma_capability::manifest::{Manifest, ManifestDocument, ManifestError, Method};
use ozma_capability::protocol::{
    check_context, check_core_request, check_on_behalf_of, route_rpc, Binding, HandleGate,
    CapabilityFrameError, CoreConnection, InflightAuthority, ProviderState, ReceiveError, Received,
};
use ozma_capability::receipts::{needs_receipt, receipt_scope, Begin, ReceiptScope, Receipts};
use ozma_capability::routes::{resolve, Resolution, RouteShape, TemplateMatcher, RouteMatcher};
use ozma_capability::scopes::{Scope, ScopeRule};
use ozma_capability::set::{check_dispatch, check_update, verify_set, CoreDescriptor, RoutePolicy, SetRules};
use ozma_capability::signing::{
    check_signature_shape, signing_message, CompositeEncoding, ManifestKey, ManifestVerifier,
    UnknownAlgorithms,
};
use ozma_capability::streams::{Disposition, Send as StreamSend, StreamReceiver, StreamSender};
use ozma_capability::topics::WildcardTopics;
use ozma_capability::wire::{
    self, parse_envelope, parse_request, ChunkKind, Envelope, Operation, Phase, RequestEnvelope,
    Sent, StreamPayload, WireResult,
};
use ozma_capability::Rules;
use serde_json::{json, Value};
use sha2::Digest;

use common::{golden, patched};

fn manifests() -> Option<Value> {
    golden("controller-capability-v1.json")
}

fn wire_vectors() -> Option<Value> {
    golden("capability-wire-v1.json")
}

fn doc(v: &Value) -> Result<ManifestDocument, ManifestError> {
    let d = ManifestDocument::from_value(v.clone())?;
    check_signature_shape(
        &d.signatures,
        ozma_crypto_suite::default_registry(),
        UnknownAlgorithms::Ignore,
    )?;
    ozma_capability::manifest::validate_rules(&d.manifest, &TemplateMatcher)?;
    Ok(d)
}

fn core_of(m: &Value) -> CoreDescriptor {
    CoreDescriptor::from_value(&m["core"]).expect("core table")
}

fn policy_of(v: &Value) -> RoutePolicy {
    serde_json::from_value(v.clone()).expect("route policy")
}

fn rules<'a>(policy: &'a RoutePolicy) -> SetRules<'a> {
    SetRules {
        routes: &TemplateMatcher,
        topics: &WildcardTopics,
        policy,
    }
}

/// Manifests in file order (serde_json maps are sorted; set checks report
/// the later of two conflicting owners, so order matters for messages).
fn docs(m: &Value) -> Vec<(String, Value)> {
    let raw = std::fs::read_to_string(common::golden_dir().join("controller-capability-v1.json")).unwrap_or_default();
    let mut out: Vec<(String, Value)> = m["manifests"]
        .as_object()
        .unwrap()
        .iter()
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    out.sort_by_key(|(k, _)| raw.find(&format!("\"{k}\": {{\n      \"schema\"")).unwrap_or(usize::MAX));
    out
}

fn set_check(values: &[&Value], core: &CoreDescriptor, policy: &RoutePolicy) -> Result<Vec<String>, ManifestError> {
    let parsed: Vec<ManifestDocument> = values.iter().map(|v| doc(v)).collect::<Result<_, _>>()?;
    let ms: Vec<&Manifest> = parsed.iter().map(|d| &d.manifest).collect();
    verify_set(&ms, core, &rules(policy)).map(|p| p.order)
}

fn expect_reject(result: Result<impl std::fmt::Debug, ManifestError>, case: &Value) {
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

#[test]
fn valid_set_and_dispatch() {
    let Some(m) = manifests() else { return };
    let ds = docs(&m);
    let values: Vec<&Value> = ds.iter().map(|(_, v)| v).collect();
    let order = set_check(&values, &core_of(&m), &policy_of(&m["route_policy"])).unwrap();
    assert_eq!(order, ["audio", "example.terminal", "media"]);
    for (_, v) in &ds {
        check_dispatch(&doc(v).unwrap().manifest, &m["dispatch_document"]).unwrap();
    }
    let mut changed = m["dispatch_document"].clone();
    changed["templates"][0]["instanceKey"] = json!("per-session");
    let audio = doc(&m["manifests"]["audio"]).unwrap().manifest;
    assert!(check_dispatch(&audio, &changed).unwrap_err().to_string().contains("instance_key differs"));
    let mut fewer = m["dispatch_document"].clone();
    fewer["templates"][0]["resources"].as_array_mut().unwrap().pop();
    assert!(check_dispatch(&audio, &fewer).unwrap_err().to_string().contains("differ from manifest lease requests"));
}

#[test]
fn signing_message_bytes() {
    let Some(m) = manifests() else { return };
    let s = &m["signing"];
    let d = doc(&m["manifests"][s["manifest"].as_str().unwrap()]).unwrap();
    let sig = &d.signatures[s["signature"].as_u64().unwrap() as usize];
    let message = signing_message(&d.raw_manifest, &sig.algorithm, &sig.key_id).unwrap();
    assert_eq!(hex(&sha2::Sha256::digest(&message)), s["message_sha256"].as_str().unwrap());
    assert_eq!(hex(&message[..64]), s["message_prefix_hex"].as_str().unwrap());
    let relabelled = signing_message(&d.raw_manifest, "ml-dsa-87", &sig.key_id).unwrap();
    assert_ne!(relabelled, message);
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

fn unhex(s: &str) -> Vec<u8> {
    (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap()).collect()
}

fn trust(m: &Value, only: Option<&Vec<Value>>) -> Vec<ManifestKey> {
    m["trust"]
        .as_object()
        .unwrap()
        .iter()
        .filter(|(k, _)| only.is_none_or(|o| o.iter().any(|x| x == *k)))
        .map(|(k, v)| ManifestKey {
            algorithm: v["algorithm"].as_str().unwrap().into(),
            key_id: v.get("key_id").and_then(Value::as_str).unwrap_or(k).into(),
            public_key: unhex(v["public_key_hex"].as_str().unwrap()),
        })
        .collect()
}

/// Crypto-policy vectors for admission, with real ML-DSA-65/87, Ed25519 and
/// composite verification through ozma-crypto-suite.
#[test]
fn policy_cases() {
    let Some(m) = manifests() else { return };
    for case in m["policy_cases"].as_array().unwrap() {
        let name = case["name"].as_str().unwrap();
        let mut d = m["manifests"]["audio"].clone();
        d["signatures"] = Value::Array(
            case["signatures"]
                .as_array()
                .unwrap()
                .iter()
                .map(|s| m["signature_pool"][s.as_str().unwrap()].clone())
                .collect(),
        );
        let policy = m["policies"][case["policy"].as_str().unwrap()].to_string();
        let keys = trust(&m, case.get("trust").and_then(Value::as_array));
        let now = case.get("now").unwrap_or(&m["policy_now"]).as_u64().unwrap();
        let verifier = match ManifestVerifier::new(&policy, &keys, UnknownAlgorithms::Ignore, CompositeEncoding::CryptoSuite) {
            Ok(v) => v,
            Err(e) => panic!("{name}: {e}"),
        };
        let result = ManifestDocument::from_value(d).and_then(|d| verifier.verify_at(&d, now));
        if case["expected"] == "accept" {
            assert!(result.is_ok(), "{name}: {result:?}");
        } else {
            let reason = case["reason"].as_str().unwrap();
            let e = result.expect_err(name);
            assert!(e.to_string().contains(reason), "{name}: {e} does not contain {reason}");
        }
    }
}

#[test]
fn every_signature_verifies_and_tampering_fails() {
    let Some(m) = manifests() else { return };
    let keys = trust(&m, None);
    let now = m["policy_now"].as_u64().unwrap();
    let pool = &m["signature_pool"];
    let mut labels: Vec<&str> = m["test_keys"].as_object().unwrap().keys().map(String::as_str).collect();
    labels.push("hybrid-1-ed25519-direct");
    for label in labels {
        let sig = &pool[label];
        let alg = sig["algorithm"].as_str().unwrap();
        let policy = format!(r#"{{"allowed":["{alg}"],"rule":{{"kind":"any"}}}}"#);
        let verifier = ManifestVerifier::new(&policy, &keys, UnknownAlgorithms::Ignore, CompositeEncoding::CryptoSuite).unwrap();
        let mut d = m["manifests"]["audio"].clone();
        d["signatures"] = json!([sig]);
        verifier.verify_at(&ManifestDocument::from_value(d.clone()).unwrap(), now).unwrap_or_else(|e| panic!("{label}: {e}"));
        d["manifest"]["version"] = json!("9.9.9");
        assert!(verifier.verify_at(&ManifestDocument::from_value(d).unwrap(), now).is_err(), "{label} tampered");
    }
    // Every manifest's own signatures verify under the default policy.
    let verifier = ManifestVerifier::default_policy(&keys).unwrap();
    for (name, v) in docs(&m) {
        verifier.verify_at(&ManifestDocument::from_value(v).unwrap(), now).unwrap_or_else(|e| panic!("{name}: {e}"));
    }
    // Lifted composite parts, keys under another algorithm, moved signatures.
    for label in ["hybrid-1-stripped", "classic-key-as-pq", "pq-2026-as-pq-2025"] {
        let sig = &pool[label];
        let alg = sig["algorithm"].as_str().unwrap();
        let policy = format!(r#"{{"allowed":["{alg}"],"rule":{{"kind":"any"}}}}"#);
        let verifier = ManifestVerifier::new(&policy, &keys, UnknownAlgorithms::Ignore, CompositeEncoding::CryptoSuite).unwrap();
        let mut d = m["manifests"]["audio"].clone();
        d["signatures"] = json!([sig]);
        assert!(verifier.verify_at(&ManifestDocument::from_value(d).unwrap(), now).is_err(), "{label}");
    }
    // Signing with the vector seeds reproduces the trusted public keys.
    for (name, row) in m["test_keys"].as_object().unwrap() {
        let seed: Vec<u8> = row["seeds_hex"].as_array().unwrap().iter().flat_map(|s| unhex(s.as_str().unwrap())).collect();
        let mut d = ManifestDocument::from_value(m["manifests"]["audio"].clone()).unwrap();
        let public = ozma_capability::signing::sign_with_seed(&mut d, row["algorithm"].as_str().unwrap(), name, &seed).unwrap();
        assert_eq!(hex(&public), m["trust"][name]["public_key_hex"].as_str().unwrap(), "{name}");
    }
}

#[test]
fn canonical_json() {
    let Some(m) = manifests() else { return };
    for case in m["canonical_json"].as_array().unwrap() {
        let got = String::from_utf8(ozma_capability::canonical::canonical(&case["input"])).unwrap();
        assert_eq!(got, case["canonical"].as_str().unwrap());
    }
}

#[test]
fn manifest_cases() {
    let Some(m) = manifests() else { return };
    for case in m["manifest_cases"].as_array().unwrap() {
        let base = &m["manifests"][case["manifest"].as_str().unwrap()];
        let v = patched(base, case["patch"].as_array().unwrap());
        let result = doc(&v);
        if case["expected"] == "accept" {
            assert!(result.is_ok(), "{}: {:?}", case["name"], result.err());
        } else {
            expect_reject(result.map(|_| ()), case);
        }
    }
}

#[test]
fn set_cases() {
    let Some(m) = manifests() else { return };
    for case in m["set_cases"].as_array().unwrap() {
        let mut ds: Vec<(String, Value)> = docs(&m);
        let mut core = m["core"].clone();
        for p in case["patch"].as_array().unwrap() {
            if p.get("core").is_some() {
                core = patched(&core, std::slice::from_ref(p));
            } else {
                let id = p["manifest"].as_str().unwrap();
                let entry = ds.iter_mut().find(|(k, _)| k == id).unwrap();
                entry.1 = patched(&entry.1, std::slice::from_ref(p));
            }
        }
        let policy = policy_of(case.get("route_policy").unwrap_or(&m["route_policy"]));
        let values: Vec<&Value> = ds.iter().map(|(_, v)| v).collect();
        let result = CoreDescriptor::from_value(&core).and_then(|core| set_check(&values, &core, &policy));
        if case["expected"] == "accept" {
            assert!(result.is_ok(), "{}: {:?}", case["name"], result.err());
        } else {
            expect_reject(result, case);
        }
    }
}

#[test]
fn update_cases() {
    let Some(m) = manifests() else { return };
    let core = core_of(&m);
    let policy = policy_of(&m["route_policy"]);
    let loaded: Vec<ManifestDocument> = docs(&m).iter().map(|(_, v)| doc(v).unwrap()).collect();
    let refs: Vec<&Manifest> = loaded.iter().map(|d| &d.manifest).collect();
    for case in m["update_cases"].as_array().unwrap() {
        let v = patched(&m["manifests"][case["manifest"].as_str().unwrap()], case["patch"].as_array().unwrap());
        let result = doc(&v).and_then(|d| check_update(&refs, &d.manifest, &core, &rules(&policy)).map(|p| p.order));
        if case["expected"] == "accept" {
            assert!(result.is_ok(), "{}: {:?}", case["name"], result.err());
        } else {
            expect_reject(result, case);
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
enum Owner {
    Core(Option<String>),
    Cap(String, String),
}

fn resolve_in<'a>(loaded: &'a [ManifestDocument], core: Option<&'a CoreDescriptor>, method: Method, path: &str) -> Resolution<Owner> {
    let mut candidates: Vec<(Owner, RouteShape<'a>)> = Vec::new();
    if let Some(core) = core {
        candidates.extend(core.reserved_routes.iter().map(|r| (Owner::Core(r.id.clone()), r.shape())));
    }
    for d in loaded {
        for r in &d.manifest.routes {
            candidates.push((Owner::Cap(d.manifest.id.clone(), r.id.clone()), r.shape()));
        }
    }
    resolve(&TemplateMatcher, candidates, method, path)
}

#[test]
fn route_resolution() {
    let Some(m) = manifests() else { return };
    let core = core_of(&m);
    let loaded: Vec<ManifestDocument> = docs(&m).iter().map(|(_, v)| doc(v).unwrap()).collect();
    for row in m["routes"].as_array().unwrap() {
        let method = Method::parse(row["method"].as_str().unwrap()).unwrap();
        let path = row["path"].as_str().unwrap();
        let got = match resolve_in(&loaded, Some(&core), method, path) {
            Resolution::NotFound => Value::Null,
            Resolution::MethodNotAllowed => json!("method"),
            Resolution::Route(Owner::Core(id), params) => {
                if let Some(p) = row.get("params") {
                    assert_eq!(&serde_json::to_value(&params).unwrap(), p, "{path}");
                }
                json!(["core", id])
            }
            Resolution::Route(Owner::Cap(c, r), params) => {
                if let Some(p) = row.get("params") {
                    assert_eq!(&serde_json::to_value(&params).unwrap(), p, "{path}");
                }
                json!([c, r])
            }
        };
        assert_eq!(got, row["expected"], "{method:?} {path}");
    }
    assert_eq!(resolve_in(&loaded, None, Method::Get, "/api/v1/users/me"), Resolution::NotFound);
}

#[test]
fn route_precedence_is_total() {
    let Some(m) = manifests() else { return };
    let core = core_of(&m);
    let loaded: Vec<ManifestDocument> = docs(&m).iter().map(|(_, v)| doc(v).unwrap()).collect();
    let mut paths: Vec<&str> = loaded.iter().flat_map(|d| d.manifest.routes.iter().map(|r| r.path.as_str())).collect();
    paths.extend(core.reserved_routes.iter().map(|r| r.path.as_str()));
    let matcher = TemplateMatcher;
    for a in &paths {
        for b in &paths {
            let same_shape = matcher.conflict(
                RouteShape::any(a, None),
                RouteShape::any(b, None),
            );
            if !same_shape && ozma_capability::routes::overlaps(a, b) {
                assert_ne!(matcher.precedence(a), matcher.precedence(b), "{a} {b}");
            }
        }
    }
}

/// Core-side authorization (route resolution, auth class, scope hierarchy),
/// the capability-side recheck, and the receipt class.
#[test]
fn authorization() {
    let Some(m) = manifests() else { return };
    let core = core_of(&m);
    let loaded: Vec<ManifestDocument> = docs(&m).iter().map(|(_, v)| doc(v).unwrap()).collect();
    let r = Rules::default();
    for case in m["authorization"]["cases"].as_array().unwrap() {
        let name = case["name"].as_str().unwrap();
        let method = Method::parse(case["method"].as_str().unwrap()).unwrap();
        let path = case["path"].as_str().unwrap();
        let payload = json!({"route": case["route"], "method": case["method"], "path": path, "query": "",
            "headers": [], "timeout_ms": 30000, "context": case["context"]});
        let env = parse_request(&json!(1), "az-1".into(), Operation::Http, payload).expect(name);
        let wire::Request::Http(p) = &env.request else { unreachable!() };
        // Core side.
        let core_side = match resolve_in(&loaded, Some(&core), method, path) {
            Resolution::Route(Owner::Cap(c, rid), _) if rid == p.route => {
                let d = loaded.iter().find(|d| d.manifest.id == c).unwrap();
                check_context(d.manifest.route(&rid).unwrap(), &p.context, r.scopes).map(|_| "ok")
            }
            _ => Err(ozma_capability::fault::fault(Fault::NotFound, "no route")),
        };
        let label = |x: Result<&str, ozma_capability::FaultError>| match x {
            Ok(s) => s.to_string(),
            Err(f) => fault_name(f.fault).to_string(),
        };
        assert_eq!(label(core_side), case["expect"].as_str().unwrap(), "{name} (core)");
        // Capability side: the capability the request is forwarded to.
        let owner = case["capability"].as_str().unwrap();
        let owner = loaded.iter().find(|d| d.manifest.id == owner).unwrap();
        let inbound = ozma_capability::protocol::check_inbound(&owner.manifest, &env, r.scopes, &*r.routes, &*r.topics).map(|_| "ok");
        assert_eq!(label(inbound), case["expect"].as_str().unwrap(), "{name} (capability)");
        let route = owner.manifest.route(&p.route).cloned();
        assert_eq!(needs_receipt(Operation::Http, route.as_ref()), case["receipt"].as_bool().unwrap(), "{name} receipt");
    }
}

#[test]
fn scope_hierarchy() {
    use Scope::*;
    for (granted, required, ok) in [
        (vec![Read], Read, true),
        (vec![Write], Read, true),
        (vec![Admin], Read, true),
        (vec![Admin], Write, true),
        (vec![Read], Write, false),
        (vec![Read, Write], Admin, false),
    ] {
        assert_eq!(ScopeRule::Hierarchy.satisfies(&granted, required), ok);
    }
}

#[test]
fn deliveries() {
    let Some(m) = manifests() else { return };
    let loaded: Vec<ManifestDocument> = docs(&m).iter().map(|(_, v)| doc(v).unwrap()).collect();
    for case in m["deliveries"]["cases"].as_array().unwrap() {
        let topic = case["topic"].as_str().unwrap();
        let major = case["major"].as_u64().unwrap() as u32;
        let got: Vec<&str> = loaded
            .iter()
            .filter(|d| d.manifest.subscribes(&WildcardTopics, topic, major))
            .map(|d| d.manifest.id.as_str())
            .collect();
        let want: Vec<&str> = case["expect"].as_array().unwrap().iter().map(|v| v.as_str().unwrap()).collect();
        assert_eq!(got, want, "{topic}/{major}");
    }
}

// ---------------------------------------------------------------------------
// Wire

#[test]
fn fault_mapping_is_total() {
    let Some(w) = wire_vectors() else { return };
    let table = w["http_status"].as_object().unwrap();
    assert_eq!(table.len(), FAULTS.len());
    for f in FAULTS {
        assert_eq!(table[fault_name(f)].as_u64().unwrap() as u16, http_status(f));
    }
    for name in table.keys() {
        assert!(parse_fault(name).is_some());
    }
}

fn frame_bytes(row: &Value) -> Vec<u8> {
    let body: Vec<u8> = if let Some(h) = row.get("body_hex") {
        unhex(h.as_str().unwrap())
    } else if let Some(t) = row.get("text") {
        let text = t.as_str().unwrap();
        match row.get("pad") {
            None => text.as_bytes().to_vec(),
            Some(pad) => {
                let mut env: Value = serde_json::from_str(text).unwrap();
                let path: Vec<&Value> = pad["path"].as_array().unwrap().iter().collect();
                let set = |env: &mut Value, s: String| {
                    let mut cur = env;
                    for k in &path[..path.len() - 1] {
                        cur = &mut cur[k.as_str().unwrap()];
                    }
                    cur[path[path.len() - 1].as_str().unwrap()] = Value::String(s);
                };
                if let Some(len) = pad.get("length") {
                    let c = pad["char"].as_str().unwrap();
                    set(&mut env, c.repeat(len.as_u64().unwrap() as usize));
                } else {
                    let base = serde_json::to_vec(&env).unwrap().len();
                    let target = pad["frame_bytes"].as_u64().unwrap() as usize;
                    set(&mut env, "x".repeat(target - base));
                }
                let b = serde_json::to_vec(&env).unwrap();
                if let Some(t) = pad.get("frame_bytes") {
                    assert_eq!(b.len() as u64, t.as_u64().unwrap());
                }
                b
            }
        }
    } else {
        Vec::new()
    };
    let mut out = match row.get("prefix_hex") {
        Some(p) => unhex(p.as_str().unwrap()),
        None => (body.len() as u32).to_be_bytes().to_vec(),
    };
    out.extend(body);
    out
}

fn sent_of(s: &str) -> Sent {
    use ozma_capability::manifest::RouteKind;
    match s {
        "http" | "http:http" => Sent::Http(RouteKind::Http),
        "http:websocket" => Sent::Http(RouteKind::Websocket),
        "lifecycle:health" => Sent::Lifecycle(Phase::Health),
        other => panic!("unknown outstanding {other}"),
    }
}

fn audio(m: &Value) -> Arc<Manifest> {
    Arc::new(doc(&m["manifests"]["audio"]).unwrap().manifest)
}

fn handles(w: &Value) -> HashMap<String, Binding> {
    w["core"]["handles"]
        .as_object()
        .unwrap()
        .iter()
        .map(|(h, b)| {
            (
                h.clone(),
                Binding {
                    capability: b[0].as_str().unwrap().into(),
                    generation: b[1].as_u64().unwrap(),
                },
            )
        })
        .collect()
}

fn core_abi(w: &Value) -> ozma_capability::manifest::Abi {
    serde_json::from_value(w["core"]["contract"].clone()).unwrap()
}

/// Every frame vector: capability-sent frames through the core's
/// connection classifier, core-sent frames through the capability end.
#[test]
fn frames() {
    let (Some(m), Some(w)) = (manifests(), wire_vectors()) else { return };
    let audio = audio(&m);
    let handles = handles(&w);
    let rules = Rules::default();
    for row in w["frames"].as_array().unwrap() {
        let name = row["name"].as_str().unwrap();
        let data = frame_bytes(row);
        let (outcome, value): (String, Option<Value>) = if row["sender"] == "core" {
            match wire::split_frame(&data) {
                Err(_) => ("close".into(), None),
                Ok((body, _)) => match check_core_request(body, &audio, &rules, 0) {
                    Ok(Some(_)) | Err(CapabilityFrameError::NotARequest) => ("accept".into(), None),
                    Ok(None) => ("discard".into(), None),
                    Err(CapabilityFrameError::Close(_)) => ("close".into(), None),
                    Err(CapabilityFrameError::Refuse(_, f)) => (fault_name(f.fault).into(), None),
                },
            }
        } else {
            let mut conn = CoreConnection::new(core_abi(&w), 600_000, 8);
            if row.get("state").and_then(Value::as_str) != Some("fresh") {
                conn.bound = Some(Binding {
                    capability: "audio".into(),
                    generation: 7,
                });
                conn.manifest = Some(audio.clone());
            }
            for (id, s) in row.get("outstanding").and_then(Value::as_object).into_iter().flatten() {
                conn.outstanding.insert(id.clone(), sent_of(s.as_str().unwrap()));
            }
            let unacked = row.get("unacked").and_then(Value::as_object);
            for (id, seq) in row.get("streams").and_then(Value::as_object).into_iter().flatten() {
                let u = unacked.and_then(|u| u.get(id)).and_then(Value::as_u64).unwrap_or(0);
                conn.streams.open_at(id, seq.as_u64().unwrap(), u as usize);
            }
            let lookup = |h: &str| handles.get(h).cloned();
            let a = audio.clone();
            let manifest_of = move |_: &Binding| Some(a.clone());
            match conn.receive(&data, &HandleGate { handles: &lookup, manifests: &manifest_of }) {
                Ok(Received::Hello(h)) => ("accept".into(), Some(serde_json::to_value(&h.result).unwrap())),
                Ok(Received::Request(_)) => ("accept".into(), None),
                Ok(Received::Response { invalid: true, .. }) => ("backend_unavailable".into(), None),
                Ok(Received::Response { .. }) => ("accept".into(), None),
                Ok(Received::Discard) => ("discard".into(), None),
                Err(ReceiveError::Close(_)) => ("close".into(), None),
                Err(ReceiveError::Refuse(r)) => (fault_name(r.fault.fault).into(), None),
            }
        };
        assert_eq!(outcome, row["expected"].as_str().unwrap(), "{name}");
        if let Some(r) = row.get("result") {
            assert_eq!(value.as_ref(), Some(r), "{name}");
        }
    }
}

#[test]
fn encode_refuses_oversized_frames() {
    let big = json!({"protocol_version":1,"request_id":"r","operation":"event",
        "payload":{"topic":"org.ozma.x","major":1,"data":{"pad":"x".repeat(wire::MAX_FRAME_BYTES)}}});
    assert_eq!(wire::encode_frame(&big).unwrap_err().fault, Fault::ResourceExhausted);
}

fn parse(text: &str) -> RequestEnvelope {
    let Envelope::Request { protocol_version, request_id, operation, payload } = parse_envelope(text.as_bytes()).unwrap() else {
        panic!("not a request")
    };
    parse_request(&protocol_version, request_id, operation, payload).unwrap()
}

fn route_for_step(loaded: &[ManifestDocument], env: &RequestEnvelope, step: &Value) -> Option<ozma_capability::manifest::Route> {
    if let (Some(c), wire::Request::Http(p)) = (step.get("capability").and_then(Value::as_str), &env.request) {
        return loaded.iter().find(|d| d.manifest.id == c)?.manifest.route(&p.route).cloned();
    }
    route_for(loaded, env)
}

fn route_for(loaded: &[ManifestDocument], env: &RequestEnvelope) -> Option<ozma_capability::manifest::Route> {
    let wire::Request::Http(p) = &env.request else { return None };
    match resolve_in(loaded, None, p.method, &p.path) {
        Resolution::Route(Owner::Cap(c, r), _) => loaded.iter().find(|d| d.manifest.id == c)?.manifest.route(&r).cloned(),
        _ => None,
    }
}

fn run_submit(receipts: &mut Receipts, scope: &ReceiptScope, env: &RequestEnvelope, at: u64, count: &mut u64) -> (WireResult, bool) {
    match receipts.begin(scope, &env.request_id, env.digest(), at) {
        Begin::Run => {
            *count += 1;
            let r: WireResult = Ok(json!({"receipt": *count}));
            receipts.commit(scope, &env.request_id, env.digest(), r.clone(), at);
            (r, true)
        }
        Begin::Replay(r) => (r, false),
        Begin::Wait(_) => panic!("unexpected wait"),
    }
}

fn result_json(r: &WireResult) -> Value {
    wire::result_value(r)
}

#[test]
fn receipts() {
    let (Some(m), Some(w)) = (manifests(), wire_vectors()) else { return };
    let loaded: Vec<ManifestDocument> = docs(&m).iter().map(|(_, v)| doc(v).unwrap()).collect();
    let spec = &w["receipts"];
    let mut receipts = Receipts::new(spec["ttl_ms"].as_u64().unwrap());
    let mut count = 0;
    let scope = ReceiptScope::Instance("audio".into());
    for step in spec["steps"].as_array().unwrap() {
        let env = parse(step["text"].as_str().unwrap());
        let at = step["at"].as_u64().unwrap();
        let (r, executed) = if needs_receipt(env.operation(), route_for_step(&loaded, &env, step).as_ref()) {
            run_submit(&mut receipts, &scope, &env, at, &mut count)
        } else {
            count += 1;
            (Ok(json!({"receipt": count})), true)
        };
        assert_eq!((result_json(&r), executed), (step["result"].clone(), step["executed"].as_bool().unwrap()), "{}", step["name"]);
    }
}

#[test]
fn receipt_scopes() {
    let (Some(m), Some(w)) = (manifests(), wire_vectors()) else { return };
    let loaded: Vec<ManifestDocument> = docs(&m).iter().map(|(_, v)| doc(v).unwrap()).collect();
    let spec = &w["receipt_scopes"];
    let mut receipts = Receipts::new(spec["ttl_ms"].as_u64().unwrap());
    let mut count = 0;
    let instance = spec["instance"].as_str().unwrap();
    let mut conns: HashMap<String, u64> = HashMap::new();
    for step in spec["steps"].as_array().unwrap() {
        let env = parse(step["text"].as_str().unwrap());
        let n = conns.len() as u64 + 1;
        let conn = *conns.entry(step["connection"].as_str().unwrap().into()).or_insert(n);
        let (r, executed) = if needs_receipt(env.operation(), route_for_step(&loaded, &env, step).as_ref()) {
            let scope = receipt_scope(env.operation(), instance, conn);
            run_submit(&mut receipts, &scope, &env, step["at"].as_u64().unwrap(), &mut count)
        } else {
            count += 1;
            (Ok(json!({"receipt": count})), true)
        };
        assert_eq!((result_json(&r), executed), (step["result"].clone(), step["executed"].as_bool().unwrap()), "{}", step["name"]);
    }
}

fn receipt_steps(spec: &Value) {
    let mut receipts = Receipts::new(spec["ttl_ms"].as_u64().unwrap());
    let requests: HashMap<String, RequestEnvelope> = spec["requests"]
        .as_object()
        .unwrap()
        .iter()
        .map(|(k, v)| (k.clone(), parse(v.as_str().unwrap())))
        .collect();
    let scope = ReceiptScope::Instance("audio".into());
    for step in spec["steps"].as_array().unwrap() {
        let name = step["name"].as_str().unwrap();
        let env = &requests[step["request"].as_str().unwrap()];
        let at = step["at"].as_u64().unwrap();
        match step["op"].as_str().unwrap() {
            "begin" => {
                let b = receipts.begin(&scope, &env.request_id, env.digest(), at);
                let (label, r) = b.label();
                let got = json!([label, r.map(result_json)]);
                assert_eq!(got, step["expect"], "{name}");
            }
            "commit" => {
                let r = &step["result"];
                let result: WireResult = match (r.get("Ok"), r.get("Err")) {
                    (Some(v), _) => Ok(v.clone()),
                    (_, Some(e)) => Err(parse_fault(e.as_str().unwrap()).unwrap().into()),
                    _ => unreachable!(),
                };
                receipts.commit(&scope, &env.request_id, env.digest(), result, at);
            }
            "cancel" => receipts.cancel(&scope, &env.request_id, env.digest(), step["effect_started"].as_bool().unwrap(), at),
            "late" => assert_eq!(
                wire::is_late(&env.request, step["received_at"].as_u64().unwrap(), at),
                step["expect"].as_bool().unwrap(),
                "{name}"
            ),
            other => panic!("{other}"),
        }
    }
}

#[test]
fn deadlines() {
    let Some(w) = wire_vectors() else { return };
    let spec = &w["deadlines"];
    assert_eq!(wire::EVENT_TIMEOUT_MS, spec["event_timeout_ms"].as_u64().unwrap());
    assert_eq!(wire::REPLY_MARGIN_MS, spec["reply_margin_ms"].as_u64().unwrap());
    receipt_steps(spec);
}

#[test]
fn streamed_receipts() {
    let Some(w) = wire_vectors() else { return };
    let spec = &w["streamed_receipts"];
    receipt_steps(spec);
    let a = parse(spec["requests"]["streamed"].as_str().unwrap());
    let b = parse(spec["requests"]["streamed-other-length"].as_str().unwrap());
    assert_ne!(a.digest(), b.digest());
    let late = &spec["late_body"];
    let stream = late["stream"].as_str().unwrap();
    let mut sink = StreamReceiver::new(8);
    sink.open(stream);
    sink.drop_stream(stream);
    for frame in late["frames"].as_array().unwrap() {
        let mut p = frame.clone();
        p.as_object_mut().unwrap().remove("expect");
        p["stream"] = json!(stream);
        let payload: StreamPayload = serde_json::from_value(p).unwrap();
        let got = match sink.receive(&payload) {
            Ok(Disposition::Drop) => "drop".to_string(),
            Ok(Disposition::Consume) => "consume".to_string(),
            Err(f) => fault_name(f.fault).to_string(),
        };
        sink.consumed(stream);
        assert_eq!(got, frame["expect"].as_str().unwrap());
    }
}

#[test]
fn generation_fence() {
    let Some(w) = wire_vectors() else { return };
    fence_steps(&w["fence"]);
    let drain = &w["drain"];
    for row in drain["budgets"].as_array().unwrap() {
        assert_eq!(
            wire::drain_budget_ms(
                row["drain_timeout_ms"].as_u64().unwrap(),
                row["timeout_ms"].as_u64().unwrap(),
                drain["reply_margin_ms"].as_u64().unwrap()
            ),
            row["expect"].as_u64().unwrap()
        );
    }
    fence_steps(&drain["fence"]);
}

fn fence_steps(spec: &Value) {
    let mut fence = Fence::new(spec["generation"].as_u64().unwrap());
    let drain_ms = spec["drain_timeout_ms"].as_u64().unwrap();
    let lost = |ids: Vec<String>| Value::Object(ids.into_iter().map(|i| (i, json!("uncertain"))).collect());
    for step in spec["steps"].as_array().unwrap() {
        let at = step.get("at").and_then(Value::as_u64).unwrap_or(0);
        match step["op"].as_str().unwrap() {
            "dispatch" => assert_eq!(json!(fence.dispatch(step["request_id"].as_str().unwrap())), step["expect"]),
            "swap" => {
                let r = fence.swap(step["generation"].as_u64().unwrap(), at, drain_ms);
                assert_eq!(r.is_err(), step.get("expect") == Some(&json!("reject")), "{step}");
            }
            "expire" => assert_eq!(lost(fence.expire(at)), step["expect"]),
            "drained" => assert_eq!(lost(fence.drained()), step["expect"]),
            "reply" => {
                let v = fence.reply(step["generation"].as_u64().unwrap(), step["request_id"].as_str().unwrap(), at);
                let label = if v == FenceVerdict::Accept { "accept" } else { "discard" };
                assert_eq!(label, step["expect"].as_str().unwrap(), "{step}");
            }
            other => panic!("{other}"),
        }
    }
}

#[test]
fn lifecycle_order() {
    let Some(w) = wire_vectors() else { return };
    let spec = &w["lifecycle"];
    let mut l = Lifecycle::new(spec["generation"].as_u64().unwrap());
    for step in spec["steps"].as_array().unwrap() {
        let label = |r: Result<(), ozma_capability::FaultError>| match r {
            Ok(()) => "ok".to_string(),
            Err(f) => fault_name(f.fault).to_string(),
        };
        if step["op"] == "phase" {
            let phase: Phase = serde_json::from_value(step["phase"].clone()).unwrap();
            let r = l.apply(phase, step["generation"].as_u64().unwrap());
            assert_eq!(label(r), step["expect"].as_str().unwrap(), "{step}");
            if let Some(s) = step.get("state") {
                assert_eq!(l.state().as_str(), s.as_str().unwrap());
            }
        } else {
            let op = Operation::parse(step["operation"].as_str().unwrap()).unwrap();
            assert_eq!(label(l.admit(op)), step["expect"].as_str().unwrap(), "{step}");
        }
    }
}

#[test]
fn stream_acks() {
    let Some(w) = wire_vectors() else { return };
    let spec = &w["stream_acks"];
    for row in spec["routes"].as_array().unwrap() {
        let t = row["route"].get("timeout_ms").and_then(Value::as_u64).unwrap_or(ozma_capability::manifest::DEFAULT_ROUTE_TIMEOUT_MS);
        assert_eq!(t, row["expect"].as_u64().unwrap());
    }
    let mut sender = StreamSender::new(spec["window"].as_u64().unwrap() as usize, spec["ack_timeout_ms"].as_u64().unwrap());
    for step in spec["steps"].as_array().unwrap() {
        let at = step.get("at").and_then(Value::as_u64).unwrap_or(0);
        match step["op"].as_str().unwrap() {
            "send" => {
                let chunk: ChunkKind = serde_json::from_value(step["chunk"].clone()).unwrap();
                let got = match sender.send(chunk, at) {
                    StreamSend::Sent(s) => json!(s),
                    StreamSend::Blocked => json!("blocked"),
                };
                assert_eq!(got, step["expect"], "{step}");
            }
            "ack" => sender.ack(step["seq"].as_u64().unwrap()),
            "check" => {
                let got = if sender.abandoned(at) { "abandon" } else { "ok" };
                assert_eq!(got, step["expect"].as_str().unwrap(), "{step}");
            }
            other => panic!("{other}"),
        }
    }
}

#[test]
fn websocket_and_body_limit_and_handler_errors() {
    let (Some(m), Some(w)) = (manifests(), wire_vectors()) else { return };
    for row in w["websocket"]["messages"].as_array().unwrap() {
        let size = row["size"].as_u64().unwrap() as usize;
        let got = if wire::websocket_message_fits(size) {
            json!("send")
        } else {
            json!({"chunk": "close", "close_code": ozma_capability::streams::CLOSE_TOO_BIG})
        };
        assert_eq!(got, row["expect"]);
    }
    let audio = audio(&m);
    let route = audio.route(w["body_limit"]["route"].as_str().unwrap()).unwrap();
    for row in w["body_limit"]["cases"].as_array().unwrap() {
        let r = wire::body_limit_result(row["received_bytes"].as_u64().unwrap(), route.max_body_bytes);
        let got = r.map(|r| json!({"Ok": r})).unwrap_or(Value::Null);
        assert_eq!(got, row["expect"]);
    }
    assert!(!FAULTS.iter().any(|f| http_status(*f) == 413));
    for (op, expect) in w["handler_errors"].as_object().unwrap() {
        let r = wire::handler_error_result(Operation::parse(op).unwrap());
        assert_eq!(&result_json(&r), expect, "{op}");
    }
    // A WebSocket upgrade keeps no receipt.
    let loaded: Vec<ManifestDocument> = docs(&m).iter().map(|(_, v)| doc(v).unwrap()).collect();
    let step = w["receipt_scopes"]["steps"].as_array().unwrap().iter().find(|s| s["name"].as_str().unwrap().contains("websocket")).unwrap();
    let env = parse(step["text"].as_str().unwrap());
    assert!(!needs_receipt(Operation::Http, route_for(&loaded, &env).as_ref()));
}

#[test]
fn on_behalf_of() {
    let Some(w) = wire_vectors() else { return };
    let spec = &w["on_behalf_of"];
    let inflight: HashMap<String, InflightAuthority> = spec["inflight"]
        .as_object()
        .unwrap()
        .iter()
        .map(|(k, v)| {
            (
                k.clone(),
                InflightAuthority {
                    operation: Operation::parse(v["operation"].as_str().unwrap()).unwrap(),
                    generation: v["generation"].as_u64().unwrap(),
                    websocket: v.get("websocket").map(|w| w == "open"),
                    answered: v.get("answered").and_then(Value::as_bool).unwrap_or(false),
                    principal: v.get("principal").map(|p| serde_json::from_value(p.clone()).unwrap()),
                    scopes: v.get("scopes").map(|p| serde_json::from_value(p.clone()).unwrap()),
                    session: v.get("session").map(|p| serde_json::from_value(p.clone()).unwrap()),
                    auth_method: None,
                    deadline_ms: None,
                },
            )
        })
        .collect();
    let generation = spec["generation"].as_u64().unwrap();
    for case in spec["cases"].as_array().unwrap() {
        let id = case["request_id"].as_str().unwrap();
        let got = match check_on_behalf_of(inflight.get(id), id, generation) {
            Ok(d) => {
                let mut v = json!({"principal": d.principal, "scopes": d.scopes});
                if let Some(s) = d.session {
                    v["session"] = json!(s);
                }
                v
            }
            Err(f) => json!(fault_name(f.fault)),
        };
        assert_eq!(got, case["expect"], "{id}");
    }
}

#[test]
fn rpc_routing() {
    let (Some(m), Some(w)) = (manifests(), wire_vectors()) else { return };
    let spec = &w["rpc_routing"];
    let caller = doc(&m["manifests"][spec["caller"].as_str().unwrap()]).unwrap().manifest;
    for case in spec["cases"].as_array().unwrap() {
        let providers = case["providers"].clone();
        let lookup = move |c: &str, major: u32| {
            let p = providers.get(format!("{c}/{major}"))?;
            let state = match p["state"].as_str()? {
                "serving" => ProviderState::Serving,
                "draining" => ProviderState::Draining,
                _ => ProviderState::Registered,
            };
            Some((p["capability"].as_str()?.to_string(), state))
        };
        let p = &case["payload"];
        let got = match route_rpc(&caller, p["contract"].as_str().unwrap(), p["major"].as_u64().unwrap() as u32, p["method"].as_str().unwrap(), &lookup) {
            Ok(c) => c,
            Err(f) => fault_name(f.fault).to_string(),
        };
        assert_eq!(got, case["expect"].as_str().unwrap(), "{}", case["name"]);
    }
}

/// Launch-handle revocation: the host's handle table and connections.
#[test]
fn revocation() {
    let (Some(m), Some(w)) = (manifests(), wire_vectors()) else { return };
    let audio = audio(&m);
    let mut handles = handles(&w);
    let mut conns: HashMap<String, CoreConnection> = HashMap::new();
    for step in w["revocation"]["steps"].as_array().unwrap() {
        match step["op"].as_str().unwrap() {
            "connect" => {
                conns.insert(step["connection"].as_str().unwrap().into(), CoreConnection::new(core_abi(&w), 600_000, 8));
            }
            "issue" => {
                handles.insert(
                    step["handle"].as_str().unwrap().into(),
                    Binding {
                        capability: step["capability"].as_str().unwrap().into(),
                        generation: step["generation"].as_u64().unwrap(),
                    },
                );
            }
            "unregister" => {
                let b = Binding {
                    capability: step["capability"].as_str().unwrap().into(),
                    generation: step["generation"].as_u64().unwrap(),
                };
                handles.retain(|_, v| *v != b);
                for c in conns.values_mut() {
                    if c.bound.as_ref() == Some(&b) {
                        c.closed = true;
                    }
                }
            }
            "frame" => {
                let text = step["text"].as_str().unwrap();
                let mut data = (text.len() as u32).to_be_bytes().to_vec();
                data.extend_from_slice(text.as_bytes());
                let lookup = |h: &str| handles.get(h).cloned();
                let a = audio.clone();
                let manifest_of = move |_: &Binding| Some(a.clone());
                let conn = conns.get_mut(step["connection"].as_str().unwrap()).unwrap();
                let (outcome, generation) = match conn.receive(&data, &HandleGate { handles: &lookup, manifests: &manifest_of }) {
                    Ok(Received::Hello(h)) => ("accept".to_string(), Some(h.result.generation)),
                    Ok(_) => ("accept".to_string(), None),
                    Err(ReceiveError::Close(_)) => ("close".to_string(), None),
                    Err(ReceiveError::Refuse(r)) => (fault_name(r.fault.fault).to_string(), None),
                };
                assert_eq!(outcome, step["expect"].as_str().unwrap(), "{step}");
                if let Some(g) = step.get("generation") {
                    assert_eq!(generation, g.as_u64());
                }
            }
            other => panic!("{other}"),
        }
    }
}

#[test]
fn launch_environment() {
    let Some(w) = wire_vectors() else { return };
    let spec = &w["launch"];
    let mut env: BTreeMap<String, String> = serde_json::from_value(spec["environment"].clone()).unwrap();
    let (socket, handle) = wire::take_launch_variables(&mut env).unwrap();
    assert_eq!(socket, spec["expect"]["socket"].as_str().unwrap());
    assert_eq!(handle, spec["expect"]["launch_handle"].as_str().unwrap());
    assert_eq!(serde_json::to_value(&env).unwrap(), spec["expect"]["remaining"]);
    let mut missing: BTreeMap<String, String> = serde_json::from_value(spec["missing"]["environment"].clone()).unwrap();
    let e = wire::take_launch_variables(&mut missing).unwrap_err();
    assert_eq!(fault_name(e.fault), spec["missing"]["expect"].as_str().unwrap());
}

#[test]
fn body_close() {
    let Some(w) = wire_vectors() else { return };
    let spec = &w["body_close"];
    for case in spec["cases"].as_array().unwrap() {
        let end = wire::request_body_end(
            case["close_code"].as_u64().map(|c| c as u16),
            case["received_bytes"].as_u64().unwrap(),
            case["declared_bytes"].as_u64(),
        );
        let label = match end {
            wire::BodyEnd::Complete => "complete",
            wire::BodyEnd::TooLarge => "too_large",
            wire::BodyEnd::Aborted => "aborted",
        };
        assert_eq!(label, case["expect"].as_str().unwrap(), "{case}");
    }
    assert_eq!(spec["aborted_result"], json!({"Err": "uncertain"}));
    receipt_steps(spec);
}

#[test]
fn late_work() {
    let (Some(m), Some(w)) = (manifests(), wire_vectors()) else { return };
    let spec = &w["late_work"];
    let audio = audio(&m);
    assert_eq!(audio.drain_timeout_ms(), spec["drain_timeout_ms"].as_u64().unwrap());
    for check in spec["checks"].as_array().unwrap() {
        let env = parse(spec["requests"][check["request"].as_str().unwrap()].as_str().unwrap());
        let drain = check.get("drain_timeout_ms").unwrap_or(&spec["drain_timeout_ms"]).as_u64().unwrap();
        let got = match wire::late_work(&env.request, check["received_at"].as_u64().unwrap(), check["at"].as_u64().unwrap(), drain) {
            wire::LateWork::Reply => "reply",
            wire::LateWork::Finish => "finish",
            wire::LateWork::Cancel => "cancel",
        };
        assert_eq!(got, check["expect"].as_str().unwrap(), "{check}");
    }
    receipt_steps(spec);
}

/// The capability end's answer order: inbound checks (no receipt), receipt
/// lookup, then `unavailable` (receipt dropped). Runs the client runtime's
/// steps in the same order.
#[test]
fn inbound_order() {
    let (Some(m), Some(w)) = (manifests(), wire_vectors()) else { return };
    let spec = &w["inbound_order"];
    let manifest = doc(&m["manifests"][spec["capability"].as_str().unwrap()]).unwrap().manifest;
    let rules = Rules::default();
    let mut receipts = Receipts::new(spec["ttl_ms"].as_u64().unwrap());
    let scope = ReceiptScope::Instance(manifest.id.clone());
    for step in spec["steps"].as_array().unwrap() {
        let name = step["name"].as_str().unwrap();
        let text = step["text"].as_str().unwrap();
        let at = step["at"].as_u64().unwrap();
        let mut lifecycle = Lifecycle::new(spec["generation"].as_u64().unwrap());
        let path: &[Phase] = match step["state"].as_str().unwrap() {
            "registered" => &[Phase::Register],
            "serving" => &[Phase::Register, Phase::Serve],
            "draining" => &[Phase::Register, Phase::Serve, Phase::Drain],
            other => panic!("{other}"),
        };
        for p in path {
            lifecycle.apply(*p, lifecycle.generation()).unwrap();
        }
        let got: Value = match check_core_request(text.as_bytes(), &manifest, &rules, 0) {
            Err(CapabilityFrameError::Refuse(_, f)) => json!({"Err": fault_name(f.fault)}),
            Ok(Some(env)) => {
                let route = match &env.request {
                    wire::Request::Http(p) => manifest.route(&p.route).cloned(),
                    _ => None,
                };
                let receipted = needs_receipt(env.operation(), route.as_ref());
                let begun = receipted.then(|| receipts.begin(&scope, &env.request_id, env.digest(), at));
                match begun {
                    Some(Begin::Replay(r)) => result_json(&r),
                    Some(Begin::Wait(_)) => json!("wait"),
                    _ => match lifecycle.admit(env.operation()) {
                        Err(f) => {
                            if receipted {
                                receipts.cancel(&scope, &env.request_id, env.digest(), false, at);
                            }
                            json!({"Err": fault_name(f.fault)})
                        }
                        Ok(()) => {
                            // Run: the handler returns the args as the result.
                            if let wire::Request::Rpc(p) = &env.request {
                                receipts.commit(&scope, &env.request_id, env.digest(), Ok(Value::Object(p.args.clone())), at);
                            }
                            json!("run")
                        }
                    },
                }
            }
            other => panic!("{name}: {other:?}"),
        };
        assert_eq!(got, step["expect"], "{name}");
    }
}

#[test]
fn effect_signal() {
    let Some(w) = wire_vectors() else { return };
    for case in w["effect_signal"]["cases"].as_array().unwrap() {
        let signal = ozma_capability::capability::EffectSignal::default();
        let mut refused = None;
        for call in case["calls"].as_array().unwrap() {
            let call = call.as_str().unwrap();
            let r = match call {
                "invoke" => {
                    signal.invoke();
                    Ok(())
                }
                "no_effect_yet" => signal.no_effect_yet(),
                "effect_starting" => signal.effect_starting(),
                other => panic!("{other}"),
            };
            if r.is_err() {
                refused = Some(call.to_string());
            }
        }
        assert_eq!(signal.started(), case["started"].as_bool().unwrap(), "{case}");
        assert_eq!(refused.as_deref(), case.get("refused").and_then(Value::as_str), "{case}");
    }
}

#[test]
fn publish_checks_schema_before_declaration() {
    let (Some(m), Some(w)) = (manifests(), wire_vectors()) else { return };
    let audio = audio(&m);
    let handles = handles(&w);
    for (text, expect) in [
        (r#"{"protocol_version":1,"request_id":"ev-pub-9","operation":"event","payload":{"topic":"org.ozma.undeclared.*","major":1,"data":{}}}"#, Fault::InvalidRequest),
        (r#"{"protocol_version":1,"request_id":"ev-pub-9","operation":"event","payload":{"topic":"org.ozma.undeclared.thing","major":1,"data":{}}}"#, Fault::Denied),
    ] {
        let mut conn = CoreConnection::new(core_abi(&w), 600_000, 8);
        conn.bound = Some(Binding { capability: "audio".into(), generation: 7 });
        conn.manifest = Some(audio.clone());
        let lookup = |h: &str| handles.get(h).cloned();
        let a = audio.clone();
        let manifest_of = move |_: &Binding| Some(a.clone());
        let mut data = (text.len() as u32).to_be_bytes().to_vec();
        data.extend_from_slice(text.as_bytes());
        match conn.receive(&data, &HandleGate { handles: &lookup, manifests: &manifest_of }) {
            Err(ReceiveError::Refuse(r)) => assert_eq!(r.fault.fault, expect),
            other => panic!("{other:?}"),
        }
    }
}
