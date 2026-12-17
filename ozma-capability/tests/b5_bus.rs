// SPDX-License-Identifier: AGPL-3.0-only
//! B5 part 3: the 25 capabilities as in-process stubs in one host. Every
//! `requires` pair and method is routed, every declared topic is published
//! and delivered, undeclared calls and publishes are denied by the host,
//! `on_behalf_of` carries exactly the edge's authority, and hot updates
//! fence generations.

mod b5_support;

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use b5_support::*;
use ozma_capability::client::CallOptions;
use ozma_capability::context::{Principal, PrincipalId, PrincipalKind, SessionId};
use ozma_capability::fault::Fault;
use ozma_capability::host::{Authenticated, CallBody, HttpCall, HttpOutcome, ReplyBody};
use ozma_capability::manifest::{Method, TopicRef};
use ozma_capability::scopes::Scope;
use serde_json::{json, Map, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::{mpsc, oneshot};

fn user(scopes: &[Scope]) -> Option<Authenticated> {
    Some(Authenticated {
        principal: Principal { kind: PrincipalKind::User, id: PrincipalId::new("alice").unwrap() },
        scopes: scopes.to_vec(),
        session: SessionId::new("sess-1"),
        auth_method: None,
    })
}

fn get(path: &str, auth: Option<Authenticated>) -> HttpCall {
    HttpCall {
        method: Method::Get,
        path: path.into(),
        query: String::new(),
        headers: vec![],
        body: CallBody::Empty,
        content_length: None,
        auth,
        request_id: None,
        upgrade: false,
        client_cert: None,
    }
}

async fn status_of(outcome: HttpOutcome) -> Result<(u16, Value), String> {
    match outcome {
        HttpOutcome::Response { status, body: ReplyBody::Bytes(b), .. } => {
            Ok((status, serde_json::from_slice(&b).unwrap_or(Value::Null)))
        }
        other => Err(format!("{other:?}")),
    }
}

fn args_for(fix: &Fixture, provider: &str, method: &str) -> Value {
    match fix.schemas.sample(provider, &format!("rpc.{method}.request")) {
        Some(v @ Value::Object(_)) => v,
        _ => json!({}),
    }
}

fn data_for(fix: &Fixture, topic: &str) -> Map<String, Value> {
    let owner = owner_of(topic).unwrap_or_default();
    match fix.schemas.sample(&owner, &format!("event.{topic}")) {
        Some(Value::Object(m)) => m,
        _ => Map::new(),
    }
}

fn str_list(v: &Value) -> Option<Vec<String>> {
    v.as_array().map(|a| a.iter().filter_map(Value::as_str).map(str::to_string).collect())
}

/// One call for every `requires[].methods` entry, and for a requirement
/// without a method list one call to a method the provider declares (or a
/// probe the provider answers `unsupported` when it declares none).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn every_required_method_routes() {
    init_tracing();
    let Some(fix) = Fixture::load(Options::default()).await else { return };
    let inputs = fix.inputs.clone();
    let mut rows = Vec::new();
    let mut failures = Vec::new();
    let mut per_cap: BTreeMap<String, (usize, usize)> = BTreeMap::new();
    let started = std::time::Instant::now();
    for caller in &inputs.caps {
        let client = fix.client(caller);
        for r in inputs.manifest(caller)["requires"].as_array().unwrap() {
            let contract = r["contract"].as_str().unwrap();
            let provider = inputs.provider_of(contract).expect("provider");
            let declared = inputs.methods(&provider);
            let (methods, kind) = match str_list(&r["methods"]) {
                Some(ms) => (ms, "requires-method"),
                None => match declared.first() {
                    Some(m) => (vec![m.clone()], "pair (all methods allowed)"),
                    None => (vec!["b5.probe".to_string()], "pair (provider declares no method)"),
                },
            };
            for method in methods {
                let before = fix.rec.rpc.lock().unwrap().len();
                let args = args_for(&fix, &provider, &method);
                let result = client.call(contract, 1, &method, args).await;
                let seen: Vec<RpcSeen> = fix.rec.rpc.lock().unwrap()[before..].to_vec();
                let schema_known = inputs.defs[&provider].contains_key(&format!("rpc.{method}.response"));
                let draft = inputs.defs[&provider].is_empty();
                let expect_ok = schema_known || draft;
                let response_valid = match &result {
                    Ok(v) => fix.schemas.check(&provider, &format!("rpc.{method}.response"), v).map(|r| r.is_ok()),
                    Err(_) => None,
                };
                let reached = seen.len() == 1 && seen[0].provider == provider && seen[0].caller == *caller && seen[0].method == method;
                let args_valid = seen.first().and_then(|s| s.args_valid.clone()).map(|r| r.is_ok());
                let ok = reached
                    && match (&result, expect_ok) {
                        (Ok(_), true) => response_valid != Some(false) && args_valid != Some(false),
                        (Err(e), false) => e.fault == Fault::Unsupported,
                        _ => false,
                    };
                let e = per_cap.entry(caller.clone()).or_default();
                e.0 += 1;
                e.1 += usize::from(ok);
                let row = json!({
                    "caller": caller, "provider": provider, "method": method, "kind": kind,
                    "result": match &result { Ok(_) => "ok".to_string(), Err(e) => format!("{:?}", e.fault) },
                    "reached_provider": reached, "args_schema_valid": args_valid, "response_schema_valid": response_valid,
                    "provider_schema": if draft { "inventory draft (no schema)" } else if schema_known { "declared" } else { "not declared" },
                    "ok": ok,
                });
                if !ok {
                    failures.push(row.clone());
                }
                rows.push(row);
            }
        }
    }
    let elapsed = started.elapsed();
    write_result("calls", &json!({
        "calls": rows.len(),
        "elapsed_ms": elapsed.as_millis() as u64,
        "per_capability": per_cap.iter().map(|(k, (n, ok))| (k.clone(), json!({"calls": n, "ok": ok}))).collect::<Map<_, _>>(),
        "failures": failures,
        "rows": rows,
    }));
    assert!(failures.is_empty(), "calls that did not route as expected: {failures:#?}");
}

/// One event for every declared topic (capabilities and core); each
/// subscriber whose subscriptions match receives it exactly once (wildcards
/// included; an exact plus a wildcard match is one delivery), nobody else
/// does, and the core's own relay receives every event once.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn every_topic_reaches_every_subscriber_once() {
    init_tracing();
    let Some(fix) = Fixture::load(Options::default()).await else { return };
    let inputs = fix.inputs.clone();
    let mut relay = fix.host.subscribe_local(TopicRef { topic: "org.ozma.controller.*".into(), major: 1 }, 4096);
    // Expected deliveries, from an independent reading of the manifests.
    let mut expected: BTreeMap<(String, String), usize> = BTreeMap::new();
    let mut topics: Vec<(String, String)> = Vec::new();
    for cap in inputs.caps.iter().map(String::as_str).chain(["core"]) {
        for t in inputs.publishes(cap) {
            for (sub, _) in inputs.subscribers_of(&t) {
                expected.insert((sub, t.clone()), 1);
            }
            topics.push((cap.to_string(), t));
        }
    }
    let mut publish_errors = Vec::new();
    for (publisher, topic) in &topics {
        let data = data_for(&fix, topic);
        let r = if publisher == "core" {
            fix.host.publish_core(topic, 1, data)
        } else {
            fix.client(publisher).publish(topic, 1, Value::Object(data)).await
        };
        if let Err(e) = r {
            publish_errors.push(format!("{publisher} {topic}: {e}"));
        }
    }
    let want = expected.len();
    let complete = fix.rec.wait_events(Duration::from_secs(20), |ev| ev.len() >= want).await;
    // Let any duplicate arrive before counting.
    tokio::time::sleep(Duration::from_millis(500)).await;
    let events = fix.rec.events_snapshot();
    let mut got: BTreeMap<(String, String), usize> = BTreeMap::new();
    for e in &events {
        *got.entry((e.subscriber.clone(), e.topic.clone())).or_default() += 1;
    }
    let missing: Vec<_> = expected.keys().filter(|k| !got.contains_key(*k)).cloned().collect();
    let duplicated: Vec<_> = got.iter().filter(|(_, n)| **n > 1).map(|(k, n)| (k.clone(), *n)).collect();
    let unexpected: Vec<_> = got.keys().filter(|k| !expected.contains_key(*k)).cloned().collect();
    // Publisher, schema and per-subscriber sequence checks.
    let mut bad_publisher = Vec::new();
    let mut invalid_data = Vec::new();
    let mut seq_gaps = Vec::new();
    let mut by_sub: BTreeMap<String, Vec<u64>> = BTreeMap::new();
    for e in &events {
        let owner = owner_of(&e.topic).unwrap();
        let want_pub = if owner == "core" { "core".to_string() } else { format!("{owner}@{}", fix.tickets[&owner].generation) };
        if e.publisher != want_pub {
            bad_publisher.push((e.topic.clone(), e.publisher.clone()));
        }
        if let Some(Err(err)) = &e.data_valid {
            invalid_data.push((e.topic.clone(), err.clone()));
        }
        if e.dropped.is_some() {
            seq_gaps.push((e.subscriber.clone(), format!("dropped {:?}", e.dropped)));
        }
        by_sub.entry(e.subscriber.clone()).or_default().push(e.seq);
    }
    for (sub, seqs) in &by_sub {
        if *seqs != (0..seqs.len() as u64).collect::<Vec<_>>() {
            seq_gaps.push((sub.clone(), format!("{seqs:?}")));
        }
    }
    let mut relay_got: BTreeMap<String, usize> = BTreeMap::new();
    while let Ok(e) = relay.try_recv() {
        *relay_got.entry(e.topic).or_default() += 1;
    }
    let relay_bad: Vec<_> = topics
        .iter()
        .filter(|(_, t)| relay_got.get(t) != Some(&1))
        .map(|(_, t)| (t.clone(), relay_got.get(t).copied().unwrap_or(0)))
        .collect();
    // Exact plus wildcard on the same subscriber.
    let double: Vec<Value> = expected
        .keys()
        .filter(|(s, t)| inputs.subscribers_of(t).get(s).copied().unwrap_or(0) > 1)
        .map(|(s, t)| json!({"subscriber": s, "topic": t, "matching_subscriptions": inputs.subscribers_of(t)[s], "deliveries": got.get(&(s.clone(), t.clone())).copied().unwrap_or(0)}))
        .collect();
    let mut per_sub: BTreeMap<String, Value> = BTreeMap::new();
    for cap in &inputs.caps {
        let exp = expected.keys().filter(|(s, _)| s == cap).count();
        let n = events.iter().filter(|e| &e.subscriber == cap).count();
        if exp > 0 || n > 0 {
            per_sub.insert(cap.clone(), json!({"expected": exp, "received": n, "subscriptions": inputs.subscriptions(cap)}));
        }
    }
    let per_pub: BTreeMap<String, usize> = topics.iter().fold(BTreeMap::new(), |mut m, (p, _)| {
        *m.entry(p.clone()).or_default() += 1;
        m
    });
    write_result("events", &json!({
        "topics_published": topics.len(),
        "per_publisher": per_pub,
        "deliveries_expected": want,
        "deliveries_received": events.len(),
        "complete_within_timeout": complete,
        "per_subscriber": per_sub,
        "exact_plus_wildcard": double,
        "relay": {"subscription": "org.ozma.controller.*", "topics": relay_got.len(), "bad": relay_bad},
        "publish_errors": publish_errors,
        "missing": missing, "duplicated": duplicated, "unexpected": unexpected,
        "bad_publisher": bad_publisher, "invalid_data": invalid_data, "sequence_issues": seq_gaps,
    }));
    assert!(publish_errors.is_empty(), "{publish_errors:?}");
    assert!(missing.is_empty(), "missing deliveries {missing:?}");
    assert!(duplicated.is_empty(), "duplicate deliveries {duplicated:?}");
    assert!(unexpected.is_empty(), "unexpected deliveries {unexpected:?}");
    assert!(bad_publisher.is_empty(), "{bad_publisher:?}");
    assert!(invalid_data.is_empty(), "{invalid_data:?}");
    assert!(seq_gaps.is_empty(), "{seq_gaps:?}");
    assert!(relay_bad.is_empty(), "core relay {relay_bad:?}");
    assert!(!double.is_empty(), "the set has an exact plus wildcard double match");
}

/// Calls outside `requires` (and outside `requires[].methods`) and publishes
/// outside `events.publish` are denied by the host. The stubs' SDK runs with
/// widened manifests, so it refuses nothing locally: every denial here is the
/// core's, and no provider or subscriber sees the request.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn undeclared_calls_and_publishes_are_denied() {
    init_tracing();
    let Some(fix) = Fixture::load(Options::default()).await else { return };
    let inputs = fix.inputs.clone();
    let mut relay = fix.host.subscribe_local(TopicRef { topic: "org.ozma.controller.*".into(), major: 1 }, 4096);
    let mut checked = BTreeMap::<&str, usize>::new();
    let mut wrong = Vec::new();
    let all_contracts: Vec<String> = std::iter::once("core".to_string()).chain(inputs.caps.iter().cloned()).collect();
    for cap in &inputs.caps {
        let client = fix.client(cap);
        // Contracts not required (other than its own).
        for dep in &all_contracts {
            if dep == cap || inputs.requirement(cap, dep).is_some() {
                continue;
            }
            let method = inputs.methods(dep).first().cloned().unwrap_or_else(|| "b5.probe".into());
            let r = client.call(&contract_of(dep), 1, &method, args_for(&fix, dep, &method)).await;
            *checked.entry("contract not required").or_default() += 1;
            if r.as_ref().err().map(|e| e.fault) != Some(Fault::Denied) {
                wrong.push(format!("{cap} -> {dep}#{method}: {r:?}"));
            }
        }
        // Methods outside a requirement's list.
        for r in inputs.manifest(cap)["requires"].as_array().unwrap() {
            let Some(listed) = str_list(&r["methods"]) else { continue };
            let dep = inputs.provider_of(r["contract"].as_str().unwrap()).unwrap();
            let method = inputs
                .methods(&dep)
                .into_iter()
                .find(|m| !listed.contains(m))
                .unwrap_or_else(|| "b5.undeclared".into());
            let res = client.call(&contract_of(&dep), 1, &method, args_for(&fix, &dep, &method)).await;
            *checked.entry("method not in requires.methods").or_default() += 1;
            if res.as_ref().err().map(|e| e.fault) != Some(Fault::Denied) {
                wrong.push(format!("{cap} -> {dep}#{method}: {res:?}"));
            }
        }
        // A topic another publisher owns, a core topic, and an unknown topic.
        let foreign = inputs.caps.iter().filter(|o| *o != cap).find_map(|o| inputs.publishes(o).first().cloned());
        let candidates = [foreign, inputs.core_topics().first().cloned(), Some(sentinel_topic(cap))];
        for t in candidates.into_iter().flatten() {
            let res = client.publish(&t, 1, json!({})).await;
            *checked.entry("publish not in events.publish").or_default() += 1;
            if res.as_ref().err().map(|e| e.fault) != Some(Fault::Denied) {
                wrong.push(format!("{cap} publish {t}: {res:?}"));
            }
        }
        // A publication under the wrong major.
        if let Some(t) = inputs.publishes(cap).first() {
            let res = client.publish(t, 2, json!({})).await;
            *checked.entry("publish under another major").or_default() += 1;
            if res.as_ref().err().map(|e| e.fault) != Some(Fault::Denied) {
                wrong.push(format!("{cap} publish {t}/2: {res:?}"));
            }
        }
    }
    // The core's own publish is limited to its topics.
    let core_denied = fix.host.publish_core(&inputs.publishes("audio")[0], 1, Map::new()).is_err();
    tokio::time::sleep(Duration::from_millis(500)).await;
    let leaked_rpc = fix.rec.rpc_snapshot().len();
    let leaked_events = fix.rec.events_snapshot().len();
    let relay_leaked = relay.try_recv().is_ok();
    write_result("denials", &json!({
        "checked": checked, "wrong": wrong, "core_publish_of_capability_topic_denied": core_denied,
        "provider_saw": leaked_rpc, "subscribers_saw": leaked_events, "relay_saw": relay_leaked,
    }));
    assert!(wrong.is_empty(), "{wrong:#?}");
    assert!(core_denied);
    assert_eq!((leaked_rpc, leaked_events, relay_leaked), (0, 0, false));
}

/// A capability with an authenticated read route without path parameters,
/// a non-core provider method it requires, and core methods it requires.
struct OboTarget {
    cap: String,
    path: String,
    provider: String,
    method: String,
    core_method: String,
}

fn obo_target(inputs: &Inputs) -> OboTarget {
    for cap in &inputs.caps {
        let m = inputs.manifest(cap);
        let route = m["routes"].as_array().unwrap().iter().find(|r| {
            r.get("auth").is_none_or(|a| a != "none")
                && r["scope"] == "read"
                && r["kind"] == "http"
                && !r["path"].as_str().unwrap().contains('{')
                && r["methods"].as_array().unwrap().contains(&json!("GET"))
        });
        let Some(route) = route else { continue };
        let Some(core_method) = inputs.requirement(cap, "core").and_then(|r| str_list(&r["methods"])).and_then(|ms| ms.first().cloned()) else {
            continue;
        };
        for r in m["requires"].as_array().unwrap() {
            let provider = inputs.provider_of(r["contract"].as_str().unwrap()).unwrap();
            if provider == "core" {
                continue;
            }
            let declared = inputs.methods(&provider);
            if let Some(method) = str_list(&r["methods"]).and_then(|ms| ms.into_iter().find(|x| declared.contains(x))) {
                if inputs.requirement(&provider, "core").and_then(|r| str_list(&r["methods"])).is_some_and(|ms| !ms.is_empty()) {
                    return OboTarget { cap: cap.clone(), path: route["path"].as_str().unwrap().into(), provider, method, core_method };
                }
            }
        }
    }
    panic!("no capability fits the on_behalf_of scenario");
}

fn spec(contract: &str, method: &str, args: Value, obo: bool) -> CallSpec {
    CallSpec { contract: contract.into(), method: method.into(), args, on_behalf_of: obo }
}

/// `on_behalf_of` copies the edge's principal, granted scopes (unexpanded)
/// and session; a call without it carries none; it chains through a
/// delegated `rpc`; it is denied for an event, for an `rpc` without a
/// principal, for an `auth: none` route and once the request is answered.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn on_behalf_of_carries_exactly_the_edge_authority() {
    init_tracing();
    let Some(fix) = Fixture::load(Options::default()).await else { return };
    let inputs = fix.inputs.clone();
    let t = obo_target(&inputs);
    let a = fix.stubs[&t.cap].clone();
    let p = fix.stubs[&t.provider].clone();
    let p_contract = contract_of(&t.provider);
    let p_args = args_for(&fix, &t.provider, &t.method);
    let core_args = args_for(&fix, "core", &t.core_method);
    let p_core_method = str_list(&inputs.requirement(&t.provider, "core").unwrap()["methods"]).unwrap()[0].clone();
    *a.http_plan.lock().unwrap() = vec![
        spec(&p_contract, &t.method, p_args.clone(), true),
        spec(&p_contract, &t.method, p_args.clone(), false),
        spec(&contract_of("core"), &t.core_method, core_args.clone(), true),
    ];
    // The provider passes the delegated authority on to the core.
    *p.rpc_plan.lock().unwrap() = vec![spec(&contract_of("core"), &p_core_method, args_for(&fix, "core", &p_core_method), true)];
    let mut report = Vec::new();
    for scopes in [vec![Scope::Read], vec![Scope::Admin], vec![Scope::Read, Scope::Write]] {
        fix.rec.clear();
        a.results.lock().unwrap().clear();
        p.results.lock().unwrap().clear();
        let (status, _) = status_of(fix.host.http(get(&t.path, user(&scopes))).await).await.unwrap();
        assert_eq!(status, 200);
        let seen = fix.rec.rpc_snapshot();
        let at_p: Vec<&RpcSeen> = seen.iter().filter(|s| s.provider == t.provider && s.caller == t.cap).collect();
        assert_eq!(at_p.len(), 2, "two calls reached {}: {seen:#?}", t.provider);
        assert_eq!(at_p[0].principal.as_deref(), Some("alice"));
        assert_eq!(at_p[0].scopes.as_deref(), Some(&scopes[..]), "scopes copied unexpanded");
        assert_eq!(at_p[0].session.as_deref(), Some("sess-1"));
        assert_eq!((at_p[1].principal.as_deref(), at_p[1].scopes.as_ref()), (None, None), "no on_behalf_of, no principal");
        let at_core: Vec<&RpcSeen> = seen.iter().filter(|s| s.provider == "core").collect();
        let from_a = at_core.iter().find(|s| s.caller == t.cap).expect("A's delegated core call");
        let from_p: Vec<&&RpcSeen> = at_core.iter().filter(|s| s.caller == t.provider).collect();
        assert_eq!((from_a.principal.as_deref(), from_a.scopes.as_deref()), (Some("alice"), Some(&scopes[..])));
        // The provider's chained calls: the delegated rpc carries alice on;
        // the undelegated one is denied (an rpc without a principal).
        let p_results = p.results.lock().unwrap().clone();
        assert_eq!(p_results.len(), 2, "{p_results:?}");
        assert!(p_results[0].1.is_ok(), "chained call on behalf of a delegated rpc: {:?}", p_results[0]);
        assert_eq!(p_results[1].1.as_ref().err(), Some(&Fault::Denied), "on behalf of an rpc without a principal");
        assert_eq!(from_p.len(), 1);
        assert_eq!((from_p[0].principal.as_deref(), from_p[0].scopes.as_deref()), (Some("alice"), Some(&scopes[..])));
        report.push(json!({"scopes": scopes, "provider_saw": at_p[0].scopes, "core_saw_via_provider": from_p[0].scopes}));
    }
    *p.rpc_plan.lock().unwrap() = vec![];
    *a.http_plan.lock().unwrap() = vec![];

    // Late: naming the request after its answer.
    *a.http_late.lock().unwrap() = Some(spec(&p_contract, &t.method, p_args.clone(), true));
    a.results.lock().unwrap().clear();
    status_of(fix.host.http(get(&t.path, user(&[Scope::Read]))).await).await.unwrap();
    tokio::time::sleep(Duration::from_millis(400)).await;
    *a.http_late.lock().unwrap() = None;
    let late = a.results.lock().unwrap().clone();
    assert_eq!(late.last().map(|r| r.1.clone().err()), Some(Some(Fault::Denied)), "{late:?}");

    // An event delivery carries no principal.
    let (sub, topic) = inputs
        .caps
        .iter()
        .find_map(|c| {
            let core_m = inputs.requirement(c, "core").and_then(|r| str_list(&r["methods"])).and_then(|m| m.first().cloned())?;
            let topic = inputs.caps.iter().chain(std::iter::once(&"core".to_string())).flat_map(|p| inputs.publishes(p)).find(|tp| inputs.subscribers_of(tp).contains_key(c))?;
            Some(((c.clone(), core_m), topic))
        })
        .unwrap();
    let s = fix.stubs[&sub.0].clone();
    *s.event_plan.lock().unwrap() = vec![spec(&contract_of("core"), &sub.1, args_for(&fix, "core", &sub.1), true)];
    s.results.lock().unwrap().clear();
    let owner = owner_of(&topic).unwrap();
    if owner == "core" {
        fix.host.publish_core(&topic, 1, data_for(&fix, &topic)).unwrap();
    } else {
        fix.client(&owner).publish(&topic, 1, Value::Object(data_for(&fix, &topic))).await.unwrap();
    }
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while s.results.lock().unwrap().is_empty() && tokio::time::Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    *s.event_plan.lock().unwrap() = vec![];
    let ev = s.results.lock().unwrap().clone();
    assert_eq!(ev.first().map(|r| r.1.clone().err()), Some(Some(Fault::Denied)), "on behalf of an event: {ev:?}");

    // An auth: none route has no principal to act for.
    let none = inputs
        .caps
        .iter()
        .find_map(|c| {
            let core_m = inputs.requirement(c, "core").and_then(|r| str_list(&r["methods"])).and_then(|m| m.first().cloned())?;
            let route = inputs.manifest(c)["routes"].as_array().unwrap().iter().find(|r| {
                r["auth"] == "none" && r["kind"] == "http" && !r["path"].as_str().unwrap().contains('{') && r["methods"].as_array().unwrap().contains(&json!("GET"))
            })?;
            Some((c.clone(), core_m, route["path"].as_str().unwrap().to_string()))
        })
        .unwrap();
    let n = fix.stubs[&none.0].clone();
    *n.http_plan.lock().unwrap() = vec![spec(&contract_of("core"), &none.1, args_for(&fix, "core", &none.1), true)];
    n.results.lock().unwrap().clear();
    let (status, _) = status_of(fix.host.http(get(&none.2, None)).await).await.unwrap();
    assert_eq!(status, 200);
    let nr = n.results.lock().unwrap().clone();
    assert_eq!(nr.first().map(|r| r.1.clone().err()), Some(Some(Fault::Denied)), "on behalf of an auth none request: {nr:?}");

    write_result("on-behalf-of", &json!({
        "capability": t.cap, "route": t.path, "provider": t.provider, "method": t.method,
        "core_method": t.core_method, "chained_core_method": p_core_method,
        "scope_cases": report,
        "late_after_answer": format!("{:?}", late.last().map(|r| r.1.clone())),
        "event_delivery": {"subscriber": sub.0, "topic": topic, "result": format!("{:?}", ev.first().map(|r| r.1.clone()))},
        "auth_none_route": {"capability": none.0, "path": none.2, "result": format!("{:?}", nr.first().map(|r| r.1.clone()))},
    }));
}

// ---------------------------------------------------------------------------
// A hand-written wire peer, so the host's own on_behalf_of checks are reached
// with request IDs the Rust SDK would refuse to send.

struct RawPeer {
    out: mpsc::UnboundedSender<Value>,
    inbound: tokio::sync::Mutex<mpsc::UnboundedReceiver<Value>>,
    pending: Arc<Mutex<BTreeMap<String, oneshot::Sender<Value>>>>,
    held_drain: Arc<Mutex<Option<String>>>,
    next: AtomicU64,
}

impl RawPeer {
    async fn connect(socket: &std::path::Path, handle: &str, hold_drain: bool) -> Arc<RawPeer> {
        let stream = tokio::net::UnixStream::connect(socket).await.unwrap();
        let (mut rd, mut wr) = stream.into_split();
        let (out, mut out_rx) = mpsc::unbounded_channel::<Value>();
        tokio::spawn(async move {
            while let Some(v) = out_rx.recv().await {
                let b = serde_json::to_vec(&v).unwrap();
                if wr.write_all(&(b.len() as u32).to_be_bytes()).await.is_err() || wr.write_all(&b).await.is_err() {
                    return;
                }
            }
        });
        let (in_tx, in_rx) = mpsc::unbounded_channel();
        let pending: Arc<Mutex<BTreeMap<String, oneshot::Sender<Value>>>> = Arc::default();
        let held_drain: Arc<Mutex<Option<String>>> = Arc::default();
        let (p, h, o) = (pending.clone(), held_drain.clone(), out.clone());
        tokio::spawn(async move {
            loop {
                let mut len = [0u8; 4];
                if rd.read_exact(&mut len).await.is_err() {
                    return;
                }
                let mut b = vec![0u8; u32::from_be_bytes(len) as usize];
                if rd.read_exact(&mut b).await.is_err() {
                    return;
                }
                let f: Value = serde_json::from_slice(&b).unwrap();
                let rid = f["request_id"].as_str().unwrap_or("").to_string();
                if f.get("result").is_some() {
                    if let Some(tx) = p.lock().unwrap().remove(&rid) {
                        let _ = tx.send(f["result"].clone());
                    }
                    continue;
                }
                if f["operation"] == "lifecycle" {
                    let phase = f["payload"]["phase"].as_str().unwrap_or("");
                    if phase == "drain" && hold_drain {
                        *h.lock().unwrap() = Some(rid);
                        continue;
                    }
                    let ok = if phase == "health" { json!({"healthy": true}) } else { json!({}) };
                    let _ = o.send(json!({"protocol_version": 1, "request_id": rid, "result": {"Ok": ok}}));
                    continue;
                }
                let _ = in_tx.send(f);
            }
        });
        let peer = Arc::new(RawPeer { out, inbound: tokio::sync::Mutex::new(in_rx), pending, held_drain, next: AtomicU64::new(1) });
        let hello = peer
            .request("hello", json!({"contract": {"major": 1, "minor": 1}, "launch_handle": handle}))
            .await;
        assert!(hello["Ok"]["generation"].is_u64(), "hello: {hello}");
        peer
    }

    /// Write a request frame now; the receiver yields its result.
    fn send(&self, operation: &str, payload: Value) -> oneshot::Receiver<Value> {
        let rid = format!("raw-{}", self.next.fetch_add(1, Ordering::SeqCst));
        let (tx, rx) = oneshot::channel();
        self.pending.lock().unwrap().insert(rid.clone(), tx);
        self.out
            .send(json!({"protocol_version": 1, "request_id": rid, "operation": operation, "payload": payload}))
            .unwrap();
        rx
    }

    async fn request(&self, operation: &str, payload: Value) -> Value {
        let rx = self.send(operation, payload);
        tokio::time::timeout(Duration::from_secs(10), rx).await.expect("reply").unwrap()
    }

    async fn rpc(&self, contract: &str, method: &str, args: &Value, obo: Option<&str>) -> Result<Value, String> {
        let mut payload = json!({"contract": contract, "major": 1, "method": method, "args": args, "timeout_ms": 5000});
        if let Some(o) = obo {
            payload["on_behalf_of"] = json!(o);
        }
        let r = self.request("rpc", payload).await;
        match (r.get("Ok"), r.get("Err")) {
            (Some(v), _) => Ok(v.clone()),
            (_, Some(e)) => Err(e.as_str().unwrap_or("?").to_string()),
            _ => Err(format!("{r}")),
        }
    }

    async fn next_inbound(&self) -> Value {
        tokio::time::timeout(Duration::from_secs(10), self.inbound.lock().await.recv()).await.expect("inbound").unwrap()
    }

    fn answer(&self, request_id: &str, ok: Value) {
        let _ = self.out.send(json!({"protocol_version": 1, "request_id": request_id, "result": {"Ok": ok}}));
    }

    fn release_drain(&self) {
        if let Some(rid) = self.held_drain.lock().unwrap().take() {
            self.answer(&rid, json!({}));
        }
    }
}

/// The host's own checks on `on_behalf_of`, reached with a raw wire peer:
/// a request in flight on the caller's generation is accepted, while a
/// fabricated ID, a request in flight on another generation of the same
/// capability, and a request already answered are denied.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn on_behalf_of_is_checked_by_the_host_per_generation() {
    init_tracing();
    let Some(probe) = inputs() else { return };
    let target = obo_target(&probe).cap;
    let patched = target.clone();
    let options = Options {
        patch: Some(Box::new(move |cap, m| {
            if cap == patched {
                allow_overlap(m);
            }
        })),
        ..Default::default()
    };
    let Some(fix) = Fixture::load(options).await else { return };
    let inputs = fix.inputs.clone();
    let t = obo_target(&inputs);
    assert_eq!(t.cap, target);
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("b5.sock");
    fix.host.serve_unix(&socket).unwrap();
    let p_contract = contract_of(&t.provider);
    let p_args = args_for(&fix, &t.provider, &t.method);

    // Generation 2 of the capability is a raw peer; it keeps drain pending
    // so its in-flight request stays in flight after generation 3 serves.
    let t2 = fix.host.admit(&fix.next_version(&t.cap, "1.0.1", allow_overlap)).unwrap();
    let host = fix.host.clone();
    let tk = t2.clone();
    let activation = tokio::spawn(async move { host.activate(&tk).await });
    let g2 = RawPeer::connect(&socket, &t2.launch_handle, true).await;
    activation.await.unwrap().unwrap();
    assert_eq!(fix.host.active_generation(&t.cap), Some(t2.generation));

    let host = fix.host.clone();
    let path = t.path.clone();
    let edge = tokio::spawn(async move { host.http(get(&path, user(&[Scope::Read]))).await });
    let http = g2.next_inbound().await;
    assert_eq!(http["operation"], "http");
    let held = http["request_id"].as_str().unwrap().to_string();

    let mut rows = Vec::new();
    fn check(rows: &mut Vec<Value>, what: &str, r: &Result<Value, String>, want_ok: Option<bool>) {
        rows.push(json!({"case": what, "result": match r { Ok(_) => "ok".to_string(), Err(e) => e.clone() }}));
        if let Some(want_ok) = want_ok {
            assert_eq!(r.is_ok(), want_ok, "{what}: {r:?}");
            if !want_ok {
                assert_eq!(r.as_ref().unwrap_err(), "denied", "{what}");
            }
        }
    }
    fix.rec.clear();
    let r = g2.rpc(&p_contract, &t.method, &p_args, Some(&held)).await;
    check(&mut rows, "in flight on the caller's generation", &r, Some(true));
    let seen = fix.rec.rpc_snapshot();
    assert_eq!(seen.last().map(|s| (s.principal.clone(), s.scopes.clone())), Some((Some("alice".into()), Some(vec![Scope::Read]))));
    check(&mut rows, "fabricated request ID", &g2.rpc(&p_contract, &t.method, &p_args, Some("never-sent-1")).await, Some(false));
    let undeclared = inputs.methods(&t.provider).into_iter().find(|m| {
        !str_list(&inputs.requirement(&t.cap, &t.provider).unwrap()["methods"]).unwrap().contains(m)
    });
    if let Some(m) = undeclared {
        check(&mut rows, "in flight, but a method outside requires", &g2.rpc(&p_contract, &m, &json!({}), Some(&held)).await, Some(false));
    }

    // Generation 3 serves; generation 2 drains with the request still held.
    let t3 = fix.host.admit(&fix.next_version(&t.cap, "1.0.2", allow_overlap)).unwrap();
    let host = fix.host.clone();
    let tk = t3.clone();
    let activation = tokio::spawn(async move { host.activate(&tk).await });
    let g3 = RawPeer::connect(&socket, &t3.launch_handle, false).await;
    activation.await.unwrap().unwrap();
    assert_eq!(fix.host.active_generation(&t.cap), Some(t3.generation));
    check(&mut rows, "in flight on another generation of the same capability", &g3.rpc(&p_contract, &t.method, &p_args, Some(&held)).await, Some(false));
    let draining = g2.rpc(&p_contract, &t.method, &p_args, Some(&held)).await;
    check(&mut rows, "caller draining, request still in flight on it", &draining, None);
    // Answer, then name it again.
    g2.answer(&held, json!({"status": 200, "headers": [["content-type", "application/json"]], "body_b64": "e30="}));
    let (status, _) = status_of(edge.await.unwrap()).await.unwrap();
    assert_eq!(status, 200);
    check(&mut rows, "already answered", &g2.rpc(&p_contract, &t.method, &p_args, Some(&held)).await, Some(false));
    g2.release_drain();
    write_result("on-behalf-of-host", &json!({"capability": t.cap, "generations": [t2.generation, t3.generation], "cases": rows}));
}

/// Generation fencing under a hot update of a provider in the middle of
/// calls: a call that finishes within the drain budget keeps its answer
/// from the old generation, a call held past it resolves `uncertain` (the
/// late answer is discarded), its exact retry re-runs on the new
/// generation, new calls go to the new generation at once and no call fails
/// across the swap; fencing the serving generation makes its outstanding
/// calls `uncertain` and later ones `unavailable` until a new one serves.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn hot_update_fences_provider_generations() {
    init_tracing();
    let Some(inputs) = inputs() else { return };
    // Caller and provider from the set: the first requirement on a non-core
    // provider method the provider declares.
    let (caller, provider, method) = inputs
        .caps
        .iter()
        .find_map(|c| {
            inputs.manifest(c)["requires"].as_array().unwrap().iter().find_map(|r| {
                let p = inputs.provider_of(r["contract"].as_str().unwrap())?;
                let declared = inputs.methods(&p);
                let m = str_list(&r["methods"])?.into_iter().find(|m| declared.contains(m))?;
                (p != "core").then(|| (c.clone(), p, m))
            })
        })
        .unwrap();
    const DRAIN_MS: u64 = 400;
    let target = provider.clone();
    let options = Options {
        patch: Some(Box::new(move |cap, m| {
            if cap == target {
                m["lifecycle"] = json!({"drain_timeout_ms": DRAIN_MS});
                allow_overlap(m);
            }
        })),
        ..Default::default()
    };
    let Some(fix) = Fixture::load(options).await else { return };
    let contract = contract_of(&provider);
    let args = args_for(&fix, &provider, &method);
    let client = fix.client(&caller);
    let g1 = fix.tickets[&provider].generation;
    let old = fix.stubs[&provider].clone();
    // First call finishes inside the drain budget, second one does not.
    old.delays.lock().unwrap().extend([200, 3000]);
    let (c, a) = (client.clone(), args.clone());
    let (ct, m) = (contract.clone(), method.clone());
    let at_provider = |n: usize| {
        let rec = fix.rec.clone();
        let p = provider.clone();
        async move {
            let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
            while rec.rpc_snapshot().iter().filter(|s| s.provider == p).count() < n && tokio::time::Instant::now() < deadline {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        }
    };
    let finishing = tokio::spawn(async move { c.call(&ct, 1, &m, a).await });
    // The delays are taken in arrival order: start the second call once
    // the first has reached the provider.
    at_provider(1).await;
    let (c, a) = (client.clone(), args.clone());
    let (ct, m) = (contract.clone(), method.clone());
    let held = tokio::spawn(async move {
        let r = c
            .call_with(&ct, 1, &m, a, CallOptions { request_id: Some("b5-held-1".into()), ..Default::default() })
            .await;
        (r, std::time::Instant::now())
    });
    at_provider(2).await;
    // Background calls across the swap.
    let stop = Arc::new(AtomicBool::new(false));
    let (c, a, s) = (client.clone(), args.clone(), stop.clone());
    let (ct, m) = (contract.clone(), method.clone());
    let background = tokio::spawn(async move {
        let (mut ok, mut failed) = (0u64, Vec::new());
        while !s.load(Ordering::SeqCst) {
            match c.call(&ct, 1, &m, a.clone()).await {
                Ok(_) => ok += 1,
                Err(e) => failed.push(format!("{:?}", e.fault)),
            }
        }
        (ok, failed)
    });

    let doc2 = fix.next_version(&provider, "1.0.1", |m| {
        m["lifecycle"] = json!({"drain_timeout_ms": DRAIN_MS});
        allow_overlap(m);
    });
    let t2 = fix.host.admit(&doc2).unwrap();
    let new = Stub::new(&provider, &format!("{provider}@{}", t2.generation), fix.schemas.clone(), fix.rec.clone());
    attach(&fix.host, &inputs, &t2, new.clone());
    let activation = fix.host.activate(&t2).await.unwrap();
    let swapped = std::time::Instant::now();
    assert_eq!(
        activation,
        ozma_capability::host::Activation::Serving { generation: t2.generation, replaced: Some(g1), unavailable_ms: None }
    );
    // Calls planned after the swap go to the new generation; let the
    // background calls dispatched before it settle first.
    tokio::time::sleep(Duration::from_millis(100)).await;
    stop.store(true, Ordering::SeqCst);
    let (background_ok, background_failed) = background.await.unwrap();
    fix.rec.clear();
    let (_, rid) = client
        .call_with(&contract, 1, &method, args.clone(), CallOptions { request_id: Some("b5-after-swap".into()), ..Default::default() })
        .await
        .unwrap();
    let mine: Vec<String> = fix.rec.rpc_snapshot().iter().filter(|s| s.provider == provider).map(|s| s.tag.clone()).collect();
    assert_eq!(mine, vec![new.tag.clone()], "new calls go to the new generation ({rid})");

    let finishing = finishing.await.unwrap();
    assert!(finishing.is_ok(), "in flight within the drain budget: {finishing:?}");
    let (held_result, held_done) = held.await.unwrap();
    let held_after = held_done.saturating_duration_since(swapped);
    assert_eq!(held_result.as_ref().err().map(|e| e.fault), Some(Fault::Uncertain), "held past drain: {held_result:?}");
    assert!(held_after < Duration::from_millis(DRAIN_MS + 1000), "fenced at the drain budget after the swap, not the handler's 3 s: {held_after:?}");
    // The old generation's late answer is discarded; the exact retry runs
    // on the new generation.
    tokio::time::sleep(Duration::from_millis(200)).await;
    fix.rec.clear();
    let retry = client
        .call_with(&contract, 1, &method, args.clone(), CallOptions { request_id: Some("b5-held-1".into()), ..Default::default() })
        .await;
    assert!(retry.is_ok(), "{retry:?}");
    let retry_at = fix.rec.rpc_snapshot().iter().find(|s| s.provider == provider).map(|s| s.tag.clone());
    assert_eq!(retry_at, Some(new.tag.clone()), "retry after uncertain re-runs on the new generation");
    tokio::time::sleep(Duration::from_millis(DRAIN_MS + 500)).await;
    assert!(!fix.host.handle_valid(&fix.tickets[&provider].launch_handle), "old launch handle revoked");
    assert_eq!(
        fix.host.phase(&provider, g1),
        Some(ozma_capability::host::GenerationPhase::Unregistered)
    );

    // Fence the serving generation mid-call (worker lost).
    new.delays.lock().unwrap().push_back(3000);
    let (c, a) = (client.clone(), args.clone());
    let (ct, m) = (contract.clone(), method.clone());
    let inflight = tokio::spawn(async move { c.call(&ct, 1, &m, a).await });
    tokio::time::sleep(Duration::from_millis(100)).await;
    let fenced = fix.host.fence_generation(&provider, t2.generation);
    let inflight = inflight.await.unwrap();
    assert_eq!(inflight.as_ref().err().map(|e| e.fault), Some(Fault::Uncertain), "{inflight:?}");
    let after_fence = client.call(&contract, 1, &method, args.clone()).await;
    assert_eq!(after_fence.as_ref().err().map(|e| e.fault), Some(Fault::Unavailable), "{after_fence:?}");
    // A new generation serves again.
    let t3 = fix.host.admit(&fix.next_version(&provider, "1.0.2", allow_overlap)).unwrap();
    let third = Stub::new(&provider, &format!("{provider}@{}", t3.generation), fix.schemas.clone(), fix.rec.clone());
    attach(&fix.host, &inputs, &t3, third.clone());
    fix.host.activate(&t3).await.unwrap();
    fix.rec.clear();
    client.call(&contract, 1, &method, args.clone()).await.unwrap();
    assert_eq!(fix.rec.rpc_snapshot().last().map(|s| s.tag.clone()), Some(third.tag.clone()));
    write_result("fencing", &json!({
        "caller": caller, "provider": provider, "method": method,
        "generations": [g1, t2.generation, t3.generation],
        "drain_timeout_ms": DRAIN_MS,
        "in_flight_within_drain": "ok from the old generation",
        "held_past_drain": format!("{:?} {} ms after the swap (handler sleeps 3000 ms)", held_result.err().map(|e| e.fault), held_after.as_millis()),
        "retry_same_request_id": format!("ok on {}", new.tag),
        "background_calls_across_swap": {"ok": background_ok, "failed": background_failed},
        "fenced_request_ids": fenced.len(),
        "after_fence": "unavailable",
    }));
    assert!(background_failed.is_empty(), "calls failed across the swap: {background_failed:?}");
}

// ---------------------------------------------------------------------------
// Load

use async_trait::async_trait;
use ozma_capability::capability::{Capability, Cx, EventDelivery, HandlerError, RpcRequest};
use ozma_capability::wire::Phase;

/// A subscriber that checks per-publisher order and counts deliveries.
#[derive(Default)]
struct LoadSub {
    core: Mutex<Option<ozma_capability::CoreClient>>,
    received: AtomicU64,
    dropped: AtomicU64,
    out_of_order: AtomicU64,
    last: Mutex<BTreeMap<String, i64>>,
    seq_next: AtomicU64,
    seq_errors: AtomicU64,
}

#[async_trait]
impl Capability for LoadSub {
    async fn lifecycle(&self, _phase: Phase, cx: &Cx) -> Result<Option<String>, HandlerError> {
        self.core.lock().unwrap().get_or_insert_with(|| cx.core.clone());
        Ok(None)
    }

    async fn rpc(&self, request: RpcRequest, _cx: Cx) -> Result<Value, HandlerError> {
        Ok(Value::Object(request.args))
    }

    async fn event(&self, event: EventDelivery, _cx: Cx) -> Result<(), HandlerError> {
        let lost = event.context.dropped.unwrap_or(0);
        self.dropped.fetch_add(lost, Ordering::SeqCst);
        let n = event.data["n"].as_i64().unwrap_or(-1);
        let mut last = self.last.lock().unwrap();
        let prev = last.entry(event.topic.clone()).or_insert(-1);
        // Strictly increasing per publisher; gaps (drops, reported on the
        // next delivery of any topic) are checked by the accounting.
        if n <= *prev {
            self.out_of_order.fetch_add(1, Ordering::SeqCst);
        }
        *prev = n;
        if event.context.seq != self.seq_next.fetch_add(1, Ordering::SeqCst) {
            self.seq_errors.fetch_add(1, Ordering::SeqCst);
        }
        self.received.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }
}

fn load_manifest(id: &str, publish: &[String], subscribe: &[String], provides: bool, requires: Option<&str>) -> Value {
    let mut requires_v = vec![json!({"contract": "org.ozma.controller.core", "major": 1, "min_minor": 0, "methods": ["nodes.list"]})];
    if let Some(r) = requires {
        requires_v.push(json!({"contract": r, "major": 1, "min_minor": 0, "methods": ["echo"]}));
    }
    json!({"schema": "org.ozma.controller-capability/1", "manifest": {
        "id": id, "version": "1.0.0", "contract": {"major": 1, "minor": 0},
        "implementation": "rust-inproc", "origin": {"kind": "in-tree"}, "entrypoint": id,
        "provides": if provides { json!([{"contract": contract_of(id), "major": 1, "minor": 0}]) } else { json!([]) },
        "requires": requires_v, "routes": [],
        "events": {
            "publish": publish.iter().map(|t| json!({"topic": t, "major": 1})).collect::<Vec<_>>(),
            "subscribe": subscribe.iter().map(|t| json!({"topic": t, "major": 1})).collect::<Vec<_>>(),
        },
        "resources": [],
        "dispatch": {"template": {"id": format!("controller.{id}"), "revision": "1"}, "instance_key": "singleton"},
        "lifecycle": {"drain_timeout_ms": 500}
    }})
}

enum Publisher {
    Sdk(ozma_capability::CoreClient),
    Raw(Arc<RawPeer>),
}

struct LoadRun {
    publishers: usize,
    subscribers: usize,
    events_per_publisher: usize,
    window: usize,
    queue: usize,
}

async fn fan_out(run: &LoadRun) -> Value {
    let inputs = inputs().unwrap();
    let mut config = ozma_capability::HostConfig::new(inputs.core_descriptor());
    config.event_queue = run.queue;
    let host = ozma_capability::Host::new(config, verifier(), Arc::new(ozma_capability::host::NoCoreService));
    let topics: Vec<String> = (0..run.publishers).map(|p| format!("org.ozma.controller.b5-pub-{p}.tick")).collect();
    // Publishers: the Rust SDK awaiting each publish (`window` 1), or a raw
    // wire peer writing `window` event frames back to back before reading
    // their acknowledgements (the SDK gives concurrent publishes no order).
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("load.sock");
    host.serve_unix(&socket).unwrap();
    let mut pubs = Vec::new();
    for (p, topic) in topics.iter().enumerate() {
        let t = host.admit(&sign_rust(&load_manifest(&format!("b5-pub-{p}"), std::slice::from_ref(topic), &[], false, None))).unwrap();
        if run.window == 1 {
            let cap = Arc::new(LoadSub::default());
            host.attach_in_process(&t, cap.clone());
            host.activate(&t).await.unwrap();
            pubs.push(Publisher::Sdk(cap.core.lock().unwrap().clone().unwrap()));
        } else {
            let h = host.clone();
            let tk = t.clone();
            let activation = tokio::spawn(async move { h.activate(&tk).await });
            let peer = RawPeer::connect(&socket, &t.launch_handle, false).await;
            activation.await.unwrap().unwrap();
            pubs.push(Publisher::Raw(peer));
        }
    }
    let mut subs = Vec::new();
    for s in 0..run.subscribers {
        // Half subscribe by wildcard only, half exactly plus a wildcard
        // matching the same topics (one delivery each).
        let subscribe = if s % 2 == 0 {
            vec!["org.ozma.controller.*".to_string()]
        } else {
            let mut v = topics.clone();
            v.push("org.ozma.controller.*".into());
            v
        };
        let t = host.admit(&sign_rust(&load_manifest(&format!("b5-sub-{s}"), &[], &subscribe, false, None))).unwrap();
        let cap = Arc::new(LoadSub::default());
        host.attach_in_process(&t, cap.clone());
        host.activate(&t).await.unwrap();
        subs.push(cap);
    }
    let total = (run.publishers * run.events_per_publisher) as u64;
    let started = std::time::Instant::now();
    let mut tasks = Vec::new();
    for (p, client) in pubs.into_iter().enumerate() {
        let topic = topics[p].clone();
        let (n, window) = (run.events_per_publisher, run.window);
        tasks.push(tokio::spawn(async move {
            let mut errors = 0u64;
            match client {
                Publisher::Sdk(c) => {
                    for k in 0..n {
                        errors += u64::from(c.publish(&topic, 1, json!({"n": k})).await.is_err());
                    }
                }
                Publisher::Raw(peer) => {
                    let mut i = 0;
                    while i < n {
                        let acks: Vec<_> = (i..(i + window).min(n))
                            .map(|k| peer.send("event", json!({"topic": topic, "major": 1, "data": {"n": k}})))
                            .collect();
                        for a in acks {
                            let r = tokio::time::timeout(Duration::from_secs(30), a).await;
                            errors += u64::from(!matches!(r, Ok(Ok(ref v)) if v.get("Ok").is_some()));
                        }
                        i += window;
                    }
                }
            }
            errors
        }));
    }
    let mut publish_errors = 0;
    for t in tasks {
        publish_errors += t.await.unwrap();
    }
    let published = started.elapsed();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(120);
    loop {
        let done = subs.iter().all(|s| s.received.load(Ordering::SeqCst) + s.dropped.load(Ordering::SeqCst) >= total);
        if done || tokio::time::Instant::now() > deadline {
            break;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    let delivered = started.elapsed();
    tokio::time::sleep(Duration::from_millis(200)).await;
    let received: u64 = subs.iter().map(|s| s.received.load(Ordering::SeqCst)).sum();
    let dropped: u64 = subs.iter().map(|s| s.dropped.load(Ordering::SeqCst)).sum();
    let out_of_order: u64 = subs.iter().map(|s| s.out_of_order.load(Ordering::SeqCst)).sum();
    let seq_errors: u64 = subs.iter().map(|s| s.seq_errors.load(Ordering::SeqCst)).sum();
    let accounted = subs
        .iter()
        .all(|s| s.received.load(Ordering::SeqCst) + s.dropped.load(Ordering::SeqCst) == total);
    json!({
        "publishers": run.publishers, "subscribers": run.subscribers,
        "events_per_publisher": run.events_per_publisher, "publish_window": run.window, "event_queue": run.queue,
        "events_published": total, "publish_errors": publish_errors,
        "deliveries_expected": total * run.subscribers as u64, "deliveries_received": received,
        "dropped_reported": dropped, "accounted": accounted,
        "out_of_order": out_of_order, "seq_errors": seq_errors,
        "publish_ms": published.as_millis() as u64, "deliver_ms": delivered.as_millis() as u64,
        "events_per_s": (total as f64 / published.as_secs_f64()).round(),
        "deliveries_per_s": (received as f64 / delivered.as_secs_f64()).round(),
    })
}

fn env_usize(name: &str, default: usize) -> usize {
    std::env::var(name).ok().and_then(|v| v.parse().ok()).unwrap_or(default)
}

/// N events from P publishers to M subscribers: with a queue that holds the
/// backlog nothing is lost and every subscriber sees each publisher's
/// events in order; with the default queue (256) an overload drops the
/// oldest and every loss is reported through `dropped`.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn fan_out_under_load() {
    init_tracing();
    let (Some(_), Some(_)) = (inputs(), signed()) else { return };
    let n = env_usize("B5_LOAD_EVENTS", 2000);
    let base = LoadRun {
        publishers: env_usize("B5_LOAD_PUBLISHERS", 4),
        subscribers: env_usize("B5_LOAD_SUBSCRIBERS", 16),
        events_per_publisher: n,
        window: 64,
        queue: 0,
    };
    let sequential = fan_out(&LoadRun { window: 1, queue: base.publishers * n, ..base }).await;
    let pipelined = fan_out(&LoadRun { queue: base.publishers * n, ..base }).await;
    let overload = fan_out(&LoadRun { queue: 256, ..base }).await;
    write_result("load-events", &json!({"sequential": sequential, "pipelined": pipelined, "default_queue": overload}));
    for (name, r) in [("sequential", &sequential), ("pipelined", &pipelined)] {
        assert_eq!(r["publish_errors"], 0, "{name}: {r}");
        assert_eq!(r["deliveries_received"], r["deliveries_expected"], "{name}: no loss: {r}");
        assert_eq!(r["dropped_reported"], 0, "{name}: {r}");
        assert_eq!(r["out_of_order"], 0, "{name}: per-publisher order: {r}");
        assert_eq!(r["seq_errors"], 0, "{name}: {r}");
    }
    assert_eq!(overload["accounted"], true, "every loss reported through dropped: {overload}");
    assert_eq!(overload["out_of_order"], 0, "{overload}");
}

/// In-process RPC throughput through the host: one caller sequentially and
/// sixteen callers concurrently against one provider.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn rpc_throughput() {
    init_tracing();
    let (Some(inputs), Some(_)) = (inputs(), signed()) else { return };
    let calls = env_usize("B5_LOAD_CALLS", 2000);
    let host = ozma_capability::Host::new(
        ozma_capability::HostConfig::new(inputs.core_descriptor()),
        verifier(),
        Arc::new(ozma_capability::host::NoCoreService),
    );
    let t = host.admit(&sign_rust(&load_manifest("b5-echo", &[], &[], true, None))).unwrap();
    host.attach_in_process(&t, Arc::new(LoadSub::default()));
    host.activate(&t).await.unwrap();
    let mut clients = Vec::new();
    for c in 0..16 {
        let t = host
            .admit(&sign_rust(&load_manifest(&format!("b5-caller-{c}"), &[], &[], false, Some("org.ozma.controller.b5-echo"))))
            .unwrap();
        let cap = Arc::new(LoadSub::default());
        host.attach_in_process(&t, cap.clone());
        host.activate(&t).await.unwrap();
        clients.push(cap.core.lock().unwrap().clone().unwrap());
    }
    let started = std::time::Instant::now();
    for i in 0..calls {
        clients[0].call("org.ozma.controller.b5-echo", 1, "echo", json!({"i": i})).await.unwrap();
    }
    let seq = started.elapsed();
    let started = std::time::Instant::now();
    let per = calls / 4;
    let mut tasks = Vec::new();
    for c in clients.into_iter() {
        tasks.push(tokio::spawn(async move {
            for i in 0..per {
                c.call("org.ozma.controller.b5-echo", 1, "echo", json!({"i": i})).await.unwrap();
            }
        }));
    }
    for t in tasks {
        t.await.unwrap();
    }
    let conc = started.elapsed();
    let result = json!({
        "sequential": {"calls": calls, "ms": seq.as_millis() as u64, "rpc_per_s": (calls as f64 / seq.as_secs_f64()).round()},
        "concurrent_16": {"calls": per * 16, "ms": conc.as_millis() as u64, "rpc_per_s": ((per * 16) as f64 / conc.as_secs_f64()).round()},
    });
    write_result("load-rpc", &result);
}

