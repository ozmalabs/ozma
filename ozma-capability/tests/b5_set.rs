// SPDX-License-Identifier: AGPL-3.0-only
//! B5 part 1: the core descriptor and all 25 generated manifests in the Rust
//! host under the crypto policy and local policy, and the Rust set rules
//! against the Python reference checker on the same sets.

mod b5_support;

use std::collections::BTreeMap;

use b5_support::*;
use ozma_capability::manifest::{Manifest, ManifestDocument};
use ozma_capability::set::{verify_set, CoreDescriptor, RoutePolicy, SetRules};
use ozma_capability::Rules;
use serde_json::{json, Value};

fn rust_verdict(docs: &[Value], core: &Value, policy: &Value) -> Result<Vec<String>, String> {
    let core = CoreDescriptor::from_value(core).map_err(|e| e.to_string())?;
    let policy = RoutePolicy::from_value(policy).map_err(|e| e.to_string())?;
    let parsed: Vec<Manifest> = docs
        .iter()
        .map(|d| ManifestDocument::from_value(d.clone()).map(|d| d.manifest).map_err(|e| e.to_string()))
        .collect::<Result<_, _>>()?;
    let refs: Vec<&Manifest> = parsed.iter().collect();
    let rules = Rules::default();
    let set_rules = SetRules { routes: &*rules.routes, topics: &*rules.topics, policy: &policy };
    verify_set(&refs, &core, &set_rules).map(|p| p.order).map_err(|e| e.to_string())
}

struct Case {
    name: &'static str,
    docs: Vec<Value>,
    core: Value,
    policy: Value,
}

fn cases(inputs: &Inputs, signed: &Signed) -> Vec<Case> {
    let base: BTreeMap<String, Value> = signed.docs.iter().map(|(k, d)| (k.clone(), d.to_value())).collect();
    let core = inputs.core_table();
    let mut policy = inputs.local_policy.clone();
    policy.as_object_mut().unwrap().retain(|k, _| !k.starts_with('$') && k != "schema");
    let all = |m: &BTreeMap<String, Value>| m.values().cloned().collect::<Vec<_>>();
    let edit = |f: &dyn Fn(&mut BTreeMap<String, Value>)| {
        let mut m = base.clone();
        f(&mut m);
        all(&m)
    };
    let first_topic = |cap: &str| inputs.publishes(cap)[0].clone();
    let mut out = vec![Case { name: "full-set", docs: all(&base), core: core.clone(), policy: policy.clone() }];
    let mut push = |name: &'static str, docs: Vec<Value>| out.push(Case { name, docs, core: core.clone(), policy: policy.clone() });
    push("missing-provider", edit(&|m| {
        m.remove("automation");
    }));
    let audio_topic = first_topic("audio");
    push("duplicate-publisher", edit(&|m| {
        m.get_mut("automation").unwrap()["manifest"]["events"]["publish"]
            .as_array_mut()
            .unwrap()
            .push(json!({"topic": audio_topic, "major": 1}));
    }));
    push("exact-subscription-without-publisher", edit(&|m| {
        m.get_mut("cameras").unwrap()["manifest"]["events"]["subscribe"]
            .as_array_mut()
            .unwrap()
            .push(json!({"topic": "org.ozma.controller.audio.b5.nothing", "major": 1}));
    }));
    push("wildcard-subscription-without-publisher", edit(&|m| {
        m.get_mut("cameras").unwrap()["manifest"]["events"]["subscribe"]
            .as_array_mut()
            .unwrap()
            .push(json!({"topic": "org.ozma.controller.b5-nobody.*", "major": 1}));
    }));
    let alert_topic = inputs.publishes("observability").into_iter().find(|t| t.ends_with("alert.acknowledged")).unwrap();
    push("subscription-other-major", edit(&|m| {
        m.get_mut("cameras").unwrap()["manifest"]["events"]["subscribe"] = json!([{"topic": alert_topic, "major": 2}]);
    }));
    push("route-conflict-between-capabilities", edit(&|m| {
        let mut r = m["grid"]["manifest"]["routes"][0].clone();
        r["id"] = json!("b5.dup");
        m.get_mut("input").unwrap()["manifest"]["routes"].as_array_mut().unwrap().push(r);
    }));
    let reserved = inputs.core_json["reserved_routes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["methods"].as_array().is_some_and(|ms| ms.contains(&json!("GET"))))
        .unwrap()
        .clone();
    push("route-conflict-with-core", edit(&|m| {
        m.get_mut("grid").unwrap()["manifest"]["routes"].as_array_mut().unwrap().push(json!({
            "id": "b5.core", "path": reserved["path"], "methods": ["GET"], "scope": "read", "kind": "http"
        }));
    }));
    push("min-minor-too-high", edit(&|m| {
        m.get_mut("grid").unwrap()["manifest"]["requires"][0]["min_minor"] = json!(9);
    }));
    push("dependency-cycle", edit(&|m| {
        m.get_mut("automation").unwrap()["manifest"]["requires"]
            .as_array_mut()
            .unwrap()
            .push(json!({"contract": "org.ozma.controller.broadcast", "major": 1, "min_minor": 0}));
    }));
    push("abi-minor-newer-than-core", edit(&|m| {
        m.get_mut("grid").unwrap()["manifest"]["contract"]["minor"] = json!(5);
    }));
    push("duplicate-provider", edit(&|m| {
        m.get_mut("input").unwrap()["manifest"]["provides"]
            .as_array_mut()
            .unwrap()
            .push(json!({"contract": "org.ozma.controller.audio", "major": 1, "minor": 0}));
    }));
    push("requires-own-contract", edit(&|m| {
        m.get_mut("grid").unwrap()["manifest"]["requires"]
            .as_array_mut()
            .unwrap()
            .push(json!({"contract": "org.ozma.controller.grid", "major": 1, "min_minor": 0}));
    }));
    push("wildcard-publication", edit(&|m| {
        m.get_mut("grid").unwrap()["manifest"]["events"]["publish"]
            .as_array_mut()
            .unwrap()
            .push(json!({"topic": "org.ozma.controller.grid.*", "major": 1}));
    }));
    push("requires-empty-methods", edit(&|m| {
        m.get_mut("grid").unwrap()["manifest"]["requires"][0]["methods"] = json!([]);
    }));
    push("requires-unknown-provider-major", edit(&|m| {
        m.get_mut("grid").unwrap()["manifest"]["requires"][0]["major"] = json!(2);
    }));
    let mut docs = all(&base);
    docs.push(base["grid"].clone());
    push("duplicate-capability", docs);
    let mut no_remote = policy.clone();
    no_remote["unauthenticated"].as_object_mut().unwrap().remove("remote-access");
    out.push(Case { name: "auth-none-capability-not-in-policy", docs: all(&base), core: core.clone(), policy: no_remote });
    // The live listing less one of its routes (B1.2: since GEN-7 the
    // logout route is the core's, so a fixed list would name a route the
    // manifest no longer has).
    let mut fewer = policy.clone();
    if let Some(Value::Array(ids)) = fewer["unauthenticated"]["identity-services"].get_mut("write_routes") {
        ids.pop();
    }
    out.push(Case { name: "auth-none-write-route-not-listed", docs: all(&base), core: core.clone(), policy: fewer });
    let mut legacy_core = core.clone();
    legacy_core["reserved_prefixes"] = json!(["/api/v1/auth"]);
    out.push(Case { name: "core-reserved-prefixes", docs: all(&base), core: legacy_core, policy: policy.clone() });
    let mut core_conflict = core.clone();
    core_conflict["reserved_routes"].as_array_mut().unwrap().push(json!({"id": "b5.again", "path": reserved["path"], "methods": ["GET"]}));
    out.push(Case { name: "core-routes-conflict", docs: all(&base), core: core_conflict, policy: policy.clone() });
    let mut core_topic = core.clone();
    core_topic["topics"].as_array_mut().unwrap().push(json!({"topic": first_topic("network-services"), "major": 1}));
    out.push(Case { name: "topic-published-by-core-and-capability", docs: all(&base), core: core_topic, policy });
    out
}

/// The full set: every manifest verifies under the crypto policy, the Rust
/// set rules pass, the host admits and activates all 25 one by one, and the
/// Rust and Python checkers agree on the full set and on perturbed sets.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn full_set_admits_and_rust_python_agree() {
    init_tracing();
    let (Some(inputs), Some(signed)) = (inputs(), signed()) else { return };
    assert_eq!(inputs.caps.len(), 25, "25 capabilities: {:?}", inputs.caps);
    for (cap, verdict) in &signed.python_admit {
        assert_eq!(verdict, "ok", "Python admit of {cap}");
    }
    // Signatures: every signed copy verifies; a tampered copy and an
    // unsigned source do not.
    let trusted = verifier();
    for (cap, doc) in &signed.docs {
        trusted.verify(doc).unwrap_or_else(|e| panic!("{cap}: {e}"));
        let mut tampered = doc.clone();
        tampered.raw_manifest["version"] = json!("9.9.9-tampered");
        assert!(trusted.verify(&tampered).is_err(), "{cap}: tampered copy verifies");
        let mut unsigned = doc.clone();
        unsigned.signatures.clear();
        assert!(trusted.verify(&unsigned).is_err(), "{cap}: unsigned copy verifies");
    }

    // Rust and Python verdicts.
    let cases = cases(&inputs, &signed);
    let python = run_python(&json!({
        "op": "verify_sets",
        "sets": cases.iter().map(|c| json!({"name": c.name, "docs": c.docs, "core": c.core, "policy": c.policy})).collect::<Vec<_>>(),
    }));
    let mut rows = Vec::new();
    let mut mismatches = Vec::new();
    for c in &cases {
        let rust = rust_verdict(&c.docs, &c.core, &c.policy);
        let py = python.as_ref().ok().map(|p| p["verdicts"][c.name].clone());
        let py_ok = py.as_ref().and_then(|v| v["ok"].as_bool());
        if let Some(py_ok) = py_ok {
            if py_ok != rust.is_ok() {
                mismatches.push(c.name);
            }
        }
        let same_order = match (&rust, &py) {
            (Ok(order), Some(p)) if p["ok"] == true => Some(serde_json::to_value(order).unwrap() == p["order"]),
            _ => None,
        };
        rows.push(json!({
            "case": c.name,
            "rust": match &rust { Ok(_) => json!("ok"), Err(e) => json!(e) },
            "python": py.as_ref().map(|p| if p["ok"] == true { json!("ok") } else { p["error"].clone() }),
            "agree": py_ok.map(|p| p == rust.is_ok()),
            "same_load_order": same_order,
        }));
    }
    let full = rust_verdict(&cases[0].docs, &cases[0].core, &cases[0].policy).expect("Rust verify_set on the full set");

    // The host: admit and activate all 25 one by one with stubs attached.
    let fixture = Fixture::load(Options::default()).await.expect("fixture");
    for cap in &inputs.caps {
        assert!(fixture.host.active_generation(cap).is_some(), "{cap} serving");
        fixture.host.reverify(&fixture.docs[cap]).unwrap();
    }
    // Admission one by one needs every exact-subscription publisher before
    // its subscriber, which the dependency-first load order does not give.
    let plan_order_admits = {
        let mut config = ozma_capability::HostConfig::new(inputs.core_descriptor());
        config.route_policy = inputs.route_policy();
        let host = ozma_capability::Host::new(config, verifier(), std::sync::Arc::new(ozma_capability::host::NoCoreService));
        full.iter().map(|cap| host.admit(&signed.docs[cap]).map_err(|e| format!("{cap}: {e}"))).find_map(Result::err)
    };

    write_result("set", &json!({
        "capabilities": inputs.caps,
        "signer": signed.signer,
        "python_available": python.is_ok(),
        "python_error": python.as_ref().err(),
        "python_admit": signed.python_admit,
        "rust_load_order": full,
        "admission_order": fixture.order,
        "plan_order_one_by_one": plan_order_admits.clone().map_or(json!("ok"), Value::String),
        "cases": rows,
        "mismatches": mismatches,
        "input_digests": inputs.digests,
    }));
    if python.is_err() {
        eprintln!("NOTE: Python checker unavailable; Rust verdicts only");
    }
    assert!(mismatches.is_empty(), "Rust and Python set verdicts differ: {mismatches:?}");
}

/// A set the set rules accept but the host cannot admit one manifest at a
/// time: two capabilities each subscribing exactly to the other's topic.
/// `verify_set` has no rule against it, while `Host::admit` checks the
/// loaded set plus the newcomer, so whichever comes first has a subscription
/// without a publisher. `Host::admit_set` (B1.1) admits the pair at once,
/// activates both and delivers each one's event to the other.
#[tokio::test]
async fn mutual_exact_subscriptions_need_set_admission() {
    init_tracing();
    let (Some(inputs), Some(_)) = (inputs(), signed()) else { return };
    let mk = |id: &str, other: &str| {
        json!({"schema": "org.ozma.controller-capability/1", "manifest": {
            "id": id, "version": "1.0.0", "contract": {"major": 1, "minor": 0},
            "implementation": "rust-inproc", "origin": {"kind": "in-tree"}, "entrypoint": id,
            "provides": [], "requires": [{"contract": "org.ozma.controller.core", "major": 1, "min_minor": 0, "methods": ["nodes.list"]}],
            "routes": [],
            "events": {"publish": [{"topic": format!("org.ozma.controller.{id}.ping"), "major": 1}],
                       "subscribe": [{"topic": format!("org.ozma.controller.{other}.ping"), "major": 1}]},
            "resources": [],
            "dispatch": {"template": {"id": format!("controller.{id}"), "revision": "1"}, "instance_key": "singleton"}
        }})
    };
    let a = sign_rust(&mk("b5-ping", "b5-pong"));
    let b = sign_rust(&mk("b5-pong", "b5-ping"));
    let docs = vec![a.to_value(), b.to_value()];
    let set_ok = rust_verdict(&docs, &inputs.core_table(), &inputs.local_policy);
    assert!(set_ok.is_ok(), "{set_ok:?}");
    let mut one_by_one = Vec::new();
    for (first, second) in [(&a, &b), (&b, &a)] {
        let host = ozma_capability::Host::new(
            ozma_capability::HostConfig::new(inputs.core_descriptor()),
            verifier(),
            std::sync::Arc::new(ozma_capability::host::NoCoreService),
        );
        let r1 = host.admit(first).map(|_| ()).map_err(|e| e.to_string());
        let r2 = host.admit(second).map(|_| ()).map_err(|e| e.to_string());
        one_by_one.push(json!({"first": first.id(), "first_admit": format!("{r1:?}"), "second_admit": format!("{r2:?}")}));
        assert!(r1.is_err(), "the first of a mutual pair has no publisher yet");
    }
    // Set admission: both at once, in any order.
    let host = ozma_capability::Host::new(
        ozma_capability::HostConfig::new(inputs.core_descriptor()),
        verifier(),
        std::sync::Arc::new(ozma_capability::host::NoCoreService),
    );
    let tickets = host.admit_set(&[b.clone(), a.clone()]).expect("set admission");
    assert_eq!(tickets.len(), 2);
    struct Ping(tokio::sync::mpsc::UnboundedSender<String>);
    #[async_trait::async_trait]
    impl ozma_capability::Capability for Ping {
        async fn event(
            &self,
            e: ozma_capability::EventDelivery,
            _cx: ozma_capability::Cx,
        ) -> Result<(), ozma_capability::HandlerError> {
            let _ = self.0.send(e.topic);
            Ok(())
        }
    }
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let mut conns = Vec::new();
    for t in &tickets {
        conns.push(host.connect_in_process(t, std::sync::Arc::new(Ping(tx.clone()))).await.unwrap());
        host.activate(t).await.unwrap();
    }
    for c in &conns {
        let me = c.capability.clone();
        c.core.publish(&format!("org.ozma.controller.{me}.ping"), 1, json!({})).await.unwrap();
    }
    let mut got = vec![
        tokio::time::timeout(std::time::Duration::from_secs(5), rx.recv()).await.unwrap().unwrap(),
        tokio::time::timeout(std::time::Duration::from_secs(5), rx.recv()).await.unwrap().unwrap(),
    ];
    got.sort();
    assert_eq!(got, ["org.ozma.controller.b5-ping.ping", "org.ozma.controller.b5-pong.ping"]);
    // Nothing is admitted when the set fails as a whole.
    let lonely = sign_rust(&mk("b5-lonely", "b5-nobody"));
    assert!(host.admit_set(&[lonely]).is_err());
    write_result("set-gap", &json!({"verify_set": "ok", "one_by_one": one_by_one, "admit_set": "both admitted and delivering"}));
}
