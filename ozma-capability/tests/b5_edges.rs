// SPDX-License-Identifier: AGPL-3.0-only
//! B5 part 2: how every A2 edge (`callback-graph.json`) is expressed in the
//! generated contracts after the A2 resolutions and the GEN-2/GEN-3
//! decisions (`rpc_decisions`, `requires_remove`, `events.unsubscribe`,
//! core `operations`/`imports`/`unmapped`, extension points).
//!
//! The rules mirror `manifest_gen.py` (`required_methods`, `build_core`,
//! `build_capability`) and are checked against the manifests themselves:
//! an `rpc` expression needs the consumer's `requires` to allow the method
//! and the provider's schema to declare it; an event expression needs the
//! publisher to declare a topic the subscriber's subscriptions match.

mod b5_support;

use std::collections::BTreeMap;

use b5_support::*;
use serde_json::{json, Value};

/// Aggregator modules of the core (A2 `graph_excludes`).
const AGGREGATORS: [&str; 5] = ["api", "main", "mcp_server", "graphql_api", "gql"];

fn is_aggregator(module: &str) -> bool {
    AGGREGATORS.iter().any(|a| module == *a || module.starts_with(&format!("{a}.")))
}

/// `manifest_gen.py` `name_segment`.
fn name_segment(text: &str) -> String {
    let mut s = String::new();
    let mut last_sep = false;
    for ch in text.to_lowercase().chars() {
        if ch.is_ascii_lowercase() || ch.is_ascii_digit() || ch == '_' || ch == '-' {
            s.push(ch);
            last_sep = false;
        } else if !last_sep {
            s.push('_');
            last_sep = true;
        }
    }
    let s = s.trim_start_matches(['_', '-']).to_string();
    let mut out = String::new();
    for ch in s.chars() {
        if ch == '_' && out.ends_with('_') {
            continue;
        }
        out.push(ch);
    }
    let out = out.trim_end_matches('_').to_string();
    if out.is_empty() { "x".into() } else { out }
}

/// `manifest_gen.py` `topic_name`.
fn topic_name(producer: &str, legacy: &str) -> String {
    let mut parts: Vec<&str> = legacy.split('.').filter(|p| !p.is_empty()).collect();
    let wildcard = parts.last() == Some(&"*");
    if wildcard {
        parts.pop();
    }
    if parts.first().is_some_and(|p| name_segment(p) == name_segment(producer)) {
        parts.remove(0);
    }
    let mut segs = vec![contract_of(producer)];
    segs.extend(parts.iter().map(|p| name_segment(p)));
    if wildcard {
        segs.push("*".into());
    }
    segs.join(".")
}

/// `manifest_gen.py` `wire_method`.
fn wire_method(member: &str) -> String {
    let s: Vec<String> = member.split('.').filter(|p| !p.is_empty()).map(name_segment).collect();
    if s.is_empty() { "x".into() } else { s.join(".") }
}

fn legacy_list(spec: &Value) -> Vec<String> {
    match spec.get("legacy") {
        Some(Value::String(s)) if !s.is_empty() => vec![s.clone()],
        Some(Value::Array(a)) => a.iter().filter_map(Value::as_str).map(str::to_string).collect(),
        _ => Vec::new(),
    }
}

struct Model<'a> {
    inputs: &'a Inputs,
    core_ov: &'a Value,
    legacy_ops: BTreeMap<String, Vec<String>>,
    topic_core: BTreeMap<String, String>,
    points: Vec<String>,
    resolutions: BTreeMap<String, Value>,
}

#[derive(Debug, Clone)]
struct Expressed {
    /// rpc-method, rpc-contract, core-operation, core-import, event,
    /// core-relay, extension-point, dropped, intra-capability, not-expressible
    how: &'static str,
    detail: String,
}

fn ex(how: &'static str, detail: impl Into<String>) -> Expressed {
    Expressed { how, detail: detail.into() }
}

impl<'a> Model<'a> {
    fn new(inputs: &'a Inputs) -> Self {
        let core_ov = &inputs.overrides["core"];
        let mut legacy_ops: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for (m, spec) in core_ov["operations"].as_object().unwrap() {
            for sym in legacy_list(spec) {
                legacy_ops.entry(sym).or_default().push(m.clone());
            }
        }
        let mut topic_core = BTreeMap::new();
        for t in core_ov["topics"].as_array().unwrap() {
            for l in legacy_list(t) {
                topic_core.insert(l, t["topic"].as_str().unwrap().to_string());
            }
        }
        let points = core_ov["extension_points"]
            .as_array()
            .unwrap()
            .iter()
            .map(|x| x["id"].as_str().unwrap().to_string())
            .collect();
        let resolutions = inputs.graph["resolutions"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| (r["id"].as_str().unwrap().to_string(), r.clone()))
            .collect();
        Self { inputs, core_ov, legacy_ops, topic_core, points, resolutions }
    }

    fn ov(&self, cap: &str) -> &Value {
        &self.inputs.overrides[cap]
    }

    fn decisions(&self, cap: &str) -> &serde_json::Map<String, Value> {
        static EMPTY: std::sync::OnceLock<serde_json::Map<String, Value>> = std::sync::OnceLock::new();
        self.ov(cap)["rpc_decisions"].as_object().unwrap_or_else(|| EMPTY.get_or_init(Default::default))
    }

    fn provider_method(&self, provider: &str, symbol: &str) -> String {
        for (m, spec) in self.ov(provider)["rpc"].as_object().into_iter().flatten() {
            if legacy_list(spec).iter().any(|l| l == symbol) {
                return m.clone();
            }
        }
        wire_method(symbol)
    }

    /// Whether `consumer` may call `provider#method` and the provider
    /// declares it.
    fn rpc_allowed(&self, consumer: &str, provider: &str, method: &str) -> Result<String, String> {
        let Some(r) = self.inputs.requirement(consumer, provider) else {
            return Err(format!("{consumer} does not require {}", contract_of(provider)));
        };
        let listed = r.get("methods").and_then(Value::as_array);
        if let Some(ms) = listed {
            if !ms.iter().any(|m| m == method) {
                return Err(format!("{method} is not in {consumer}'s requires methods of {provider}"));
            }
        }
        let declared = self.inputs.methods(provider).contains(&method.to_string());
        if !declared && !self.inputs.defs[provider].is_empty() {
            return Err(format!("{provider} declares no method {method}"));
        }
        Ok(format!(
            "{}#{method}{}{}",
            contract_of(provider),
            if listed.is_some() { "" } else { " (requirement allows all methods)" },
            if declared { "" } else { " (provider schema is an inventory draft)" }
        ))
    }

    /// Classify a provider's `rpc_decisions` text.
    fn decision(&self, provider: &str, symbol: &str, text: &str) -> Expressed {
        let ticks: Vec<&str> = text.split('`').skip(1).step_by(2).collect();
        if let Some(p) = ticks.iter().find(|t| self.points.iter().any(|p| p == *t)) {
            return ex("extension-point", format!("{p}: {text}"));
        }
        let core_ops: Vec<&str> = ticks
            .iter()
            .copied()
            .filter(|t| self.core_ov["operations"].get(*t).is_some())
            .collect();
        if text.starts_with("Core-owned") && !core_ops.is_empty() {
            return ex("core-operation", format!("{}: {text}", core_ops.join(", ")));
        }
        let methods = self.inputs.methods(provider);
        let provider_ms: Vec<&str> = ticks.iter().copied().filter(|t| methods.iter().any(|m| m == t)).collect();
        if text.starts_with("Served by") && !provider_ms.is_empty() {
            return ex("rpc-method", format!("{} {}: {text}", contract_of(provider), provider_ms.join(", ")));
        }
        ex("dropped", format!("{provider} rpc_decisions[{symbol}]: {text}"))
    }

    fn classify(&self, e: &Value) -> Expressed {
        let s = |k: &str| e[k].as_str().unwrap_or("").to_string();
        let (producer, consumer, kind) = (s("producer"), s("consumer"), s("kind"));
        let proposed = s("proposed");
        let symbol = match e["symbol"].as_str() {
            Some(x) if !x.is_empty() => x.to_string(),
            _ => proposed.split_once('#').map(|(_, m)| m.to_string()).unwrap_or_default(),
        };
        let legacy_topic = s("topic");
        if producer == consumer {
            return ex("intra-capability", format!("{producer} ({} -> {}) after the A3 split", s("consumer_module"), s("producer_module")));
        }
        let hard = kind == "rpc" || kind == "shared-state";
        // 1. A provider's reviewed decision on the symbol (GEN-2/GEN-3).
        if hard && producer != "core" {
            if let Some(text) = self.decisions(&producer).get(&symbol).and_then(Value::as_str) {
                return self.decision(&producer, &symbol, text);
            }
        }
        // 2. A2 resolutions.
        if let Some(rid) = e["resolution"].as_str() {
            let r = &self.resolutions[rid];
            match r["action"].as_str().unwrap() {
                "event" => {
                    // The calling side publishes, the called side subscribes.
                    let (publisher, subscriber) = (consumer.as_str(), producer.as_str());
                    let hits: Vec<String> = self
                        .inputs
                        .publishes(publisher)
                        .into_iter()
                        .filter(|t| self.inputs.subscriptions(subscriber).iter().any(|sub| topic_matches(sub, t)))
                        .collect();
                    if !hits.is_empty() {
                        return ex("event", format!("{rid}: {subscriber} subscribes to {} topic(s) of {publisher}, e.g. {}", hits.len(), hits[0]));
                    }
                    // The resolution was superseded by a decision on a
                    // sibling edge of the same resolution and pair.
                    let sibling = self.inputs.graph["edges"].as_array().unwrap().iter().find_map(|o| {
                        (o["resolution"] == rid && o["producer"] == producer.as_str() && o["consumer"] == consumer.as_str())
                            .then(|| self.decisions(&producer).get(o["symbol"].as_str().unwrap_or("")).and_then(Value::as_str))
                            .flatten()
                            .map(|t| (o["symbol"].as_str().unwrap_or("").to_string(), t.to_string()))
                    });
                    return match sibling {
                        Some((sym, text)) => {
                            let d = self.decision(&producer, &sym, &text);
                            ex(d.how, format!("{rid} superseded by {producer} rpc_decisions[{sym}] (same pair): {}", d.detail))
                        }
                        None => ex("not-expressible", format!("{rid}: {subscriber} subscribes to no topic of {publisher}")),
                    };
                }
                "core" => {
                    if consumer != "core" && producer != "core" {
                        let method = self.provider_method(&producer, &symbol);
                        if let Ok(d) = self.rpc_allowed(&consumer, &producer, &method) {
                            return ex("rpc-method", format!("{rid}: {d} (the provider calls the core focus operations)"));
                        }
                    }
                    let detail = r["detail"].as_str().unwrap_or("");
                    let ops: Vec<String> = self
                        .core_ov["operations"]
                        .as_object()
                        .unwrap()
                        .keys()
                        .filter(|op| detail.contains(&format!("#{op}")) || detail.contains(&format!("`{op}`")))
                        .cloned()
                        .collect();
                    if consumer != "core" {
                        let req = self.inputs.requirement(&consumer, "core");
                        let listed: Vec<String> = req
                            .and_then(|r| r["methods"].as_array())
                            .map(|a| a.iter().filter_map(Value::as_str).map(str::to_string).collect())
                            .unwrap_or_default();
                        let used: Vec<&String> = ops.iter().filter(|o| listed.contains(o)).collect();
                        if !used.is_empty() {
                            return ex("core-operation", format!("{rid}: {consumer} requires core {}", used.iter().map(|s| s.as_str()).collect::<Vec<_>>().join(", ")));
                        }
                        return ex("not-expressible", format!("{rid}: {consumer} requires none of core {ops:?}"));
                    }
                    return ex("core-operation", format!("{rid}: core-owned ({})", r["summary"].as_str().unwrap_or("")));
                }
                "contract" => {
                    return ex("dropped", format!("{rid}: {}", r["summary"].as_str().unwrap_or("")));
                }
                other => return ex("not-expressible", format!("{rid}: unexpected action {other}")),
            }
        }
        match kind.as_str() {
            "event" => self.event(&producer, &consumer, &legacy_topic, &symbol),
            "rpc" | "shared-state" if producer == "core" => {
                if let Some(ops) = self.legacy_ops.get(&symbol) {
                    let listed = self.inputs.requirement(&consumer, "core").and_then(|r| r["methods"].as_array()).cloned();
                    let ok = listed.as_ref().is_none_or(|ms| ops.iter().any(|o| ms.contains(&json!(o))));
                    if ok {
                        return ex("core-operation", ops.join(", "));
                    }
                    return ex("not-expressible", format!("core {ops:?} not in {consumer}'s requires methods"));
                }
                if let Some(text) = self.core_ov["unmapped"].get(&symbol).and_then(Value::as_str) {
                    return ex("dropped", format!("core unmapped[{symbol}]: {text}"));
                }
                ex("not-expressible", format!("core symbol {symbol} has no operation or decision"))
            }
            "rpc" | "shared-state" => {
                if consumer == "core" {
                    return ex("not-expressible", format!("the core would call {producer}#{symbol}"));
                }
                let method = self.provider_method(&producer, &symbol);
                match self.rpc_allowed(&consumer, &producer, &method) {
                    Ok(d) => ex("rpc-method", d),
                    Err(why) => match self.ov(&consumer)["requires_remove"].get(&producer).and_then(Value::as_str) {
                        Some(reason) => ex("dropped", format!("{consumer} requires_remove[{producer}]: {reason}")),
                        None => ex("not-expressible", why),
                    },
                }
            }
            "import" if producer == "core" => {
                let module = proposed.split_once('#').map(|(_, m)| m).unwrap_or("").split('.').next().unwrap_or("");
                match self.core_ov["imports"].get(module).and_then(Value::as_str) {
                    Some(text) => ex("core-import", format!("{module}: {text}")),
                    None => ex("not-expressible", format!("core module {module} has no import replacement")),
                }
            }
            "import" => {
                if consumer == "core" && is_aggregator(&s("consumer_module")) {
                    return ex(
                        "dropped",
                        format!(
                            "aggregator import in {} (A2 graph_excludes): the core's aggregators read the capability registry (`capabilities.list`) and relay events; the core never imports or calls a capability",
                            s("consumer_module")
                        ),
                    );
                }
                if self.inputs.requirement(&consumer, &producer).is_some() {
                    return ex("rpc-contract", format!("{consumer} requires {} (type import; served through the provider's contract)", contract_of(&producer)));
                }
                match self.ov(&consumer)["requires_remove"].get(&producer).and_then(Value::as_str) {
                    Some(reason) => ex("dropped", format!("{consumer} requires_remove[{producer}]: {reason}")),
                    None => ex("not-expressible", format!("{consumer} imports from {producer} but does not require it")),
                }
            }
            other => ex("not-expressible", format!("unknown kind {other}")),
        }
    }

    fn event(&self, producer: &str, consumer: &str, legacy: &str, symbol: &str) -> Expressed {
        if producer == "core" {
            if let Some(text) = self.core_ov["unmapped"].get(legacy).and_then(Value::as_str) {
                return ex("dropped", format!("core unmapped[{legacy}]: {text}"));
            }
            // `core_subscriptions` in manifest_gen.py.
            let (l, sym) = if symbol.contains('*') && !legacy.contains('*') { (symbol, legacy) } else { (legacy, symbol) };
            let names: Vec<String> = if !l.contains('*') {
                self.topic_core.get(l).cloned().into_iter().collect()
            } else {
                let pattern = topic_name("core", l);
                let mut v = vec![pattern.clone()];
                if let Some(c) = self.topic_core.get(sym) {
                    if !topic_matches(&pattern, c) {
                        v.push(c.clone());
                    }
                }
                v
            };
            if names.is_empty() {
                return ex("not-expressible", format!("core topic {legacy} has no mapping"));
            }
            let unsub = &self.ov(consumer)["events"]["unsubscribe"];
            let subs = self.inputs.subscriptions(consumer);
            let mut how = Vec::new();
            for n in &names {
                if subs.contains(n) {
                    how.push(n.clone());
                } else if let Some(reason) = unsub.get(n).and_then(Value::as_str) {
                    // Replaced by another subscription that still covers the topics.
                    let covered = self.inputs.core_topics().iter().filter(|t| topic_matches(n, t)).all(|t| subs.iter().any(|s| topic_matches(s, t)));
                    if !covered {
                        return ex("not-expressible", format!("{consumer} unsubscribed {n} and nothing covers it"));
                    }
                    how.push(format!("{n} (replaced: {reason})"));
                } else {
                    return ex("not-expressible", format!("{consumer} does not subscribe to {n}"));
                }
            }
            let concrete: Vec<String> = self
                .inputs
                .core_topics()
                .into_iter()
                .filter(|t| names.iter().any(|n| topic_matches(n, t)))
                .collect();
            if concrete.is_empty() {
                return ex("not-expressible", format!("no core topic matches {names:?}"));
            }
            return ex("event", format!("core publishes {} topic(s); {consumer} subscribes {}", concrete.len(), how.join(", ")));
        }
        if consumer == "core" {
            if legacy == "*" {
                let n = self.inputs.publishes(producer).len();
                if n == 0 {
                    return ex(
                        "not-expressible",
                        format!("{producer} puts events on state.events (A2 `{symbol}`) but declares no publication"),
                    );
                }
                return ex("core-relay", format!("core relays all {n} topics {producer} publishes to the UI event stream"));
            }
            let name = topic_name(producer, legacy);
            let hits: Vec<String> = self.inputs.publishes(producer).into_iter().filter(|t| topic_matches(&name, t)).collect();
            if hits.is_empty() {
                return ex("not-expressible", format!("{producer} does not publish {name}"));
            }
            return ex("core-relay", format!("core relays {} to the UI event stream", hits.join(", ")));
        }
        let name = topic_name(producer, legacy);
        if let Some(reason) = self.ov(consumer)["events"]["unsubscribe"].get(&name).and_then(Value::as_str) {
            return ex("dropped", format!("{consumer} events.unsubscribe[{name}]: {reason}"));
        }
        let published = self.inputs.publishes(producer).contains(&name);
        let subscribed = self.inputs.subscriptions(consumer).iter().any(|s| topic_matches(s, &name));
        if published && subscribed {
            ex("event", format!("{producer} publishes {name}; {consumer} subscribes"))
        } else {
            ex("not-expressible", format!("{name}: published={published} subscribed={subscribed}"))
        }
    }
}

/// Edges A2 records whose expression the generated contracts do not give,
/// with what the contracts say instead. A change here is a finding.
///
/// B1.2 (live set at contract minor 4, GEN-7): besides B5's cameras edge,
/// media imports four video-streams symbols without requiring
/// video-streams, and identity-services' `auth.public_key` and
/// `users.authenticate` edges reach core methods
/// (`identity.public_keys`, `users.authenticate`) its requires methods do
/// not list. Both are capability-set findings, not host behaviour; the
/// host denies such a call at run time.
///
/// INT-2 (live set regenerated 2026-12-15 20:41, core contract minor 5):
/// media now requires video-streams and identity-services lists
/// `identity.public_keys`, so five of those findings are gone. The
/// identity-services `users.authenticate` edge stays: minor 5 moved
/// `users.authenticate` to remote-access and media (IDS-SESSION-OWNER),
/// identity-services creates sessions with `sessions.create` instead.
const KNOWN_NOT_EXPRESSIBLE: [(&str, &str, &str); 2] = [
    ("cameras", "core", "event_queue=state.events"),
    ("core", "identity-services", "users.authenticate"),
];

#[test]
fn every_a2_edge_is_accounted_for() {
    let Some(inputs) = inputs() else { return };
    let model = Model::new(&inputs);
    let edges = inputs.graph["edges"].as_array().unwrap();
    let mut rows = Vec::new();
    let mut by_kind: BTreeMap<String, BTreeMap<String, usize>> = BTreeMap::new();
    let mut by_cap: BTreeMap<String, BTreeMap<String, usize>> = BTreeMap::new();
    let mut not_expressible = Vec::new();
    for e in edges {
        let x = model.classify(e);
        let kind = e["kind"].as_str().unwrap().to_string();
        *by_kind.entry(kind.clone()).or_default().entry(x.how.to_string()).or_default() += 1;
        for side in ["producer", "consumer"] {
            let cap = e[side].as_str().unwrap().to_string();
            *by_cap.entry(cap).or_default().entry(format!("{side}:{kind}")).or_default() += 1;
        }
        if x.how == "not-expressible" {
            not_expressible.push(json!({
                "producer": e["producer"], "consumer": e["consumer"], "kind": e["kind"],
                "symbol": e["symbol"], "topic": e["topic"], "source": e["source"], "why": x.detail,
            }));
        }
        rows.push(json!({
            "producer": e["producer"], "consumer": e["consumer"], "kind": e["kind"], "symbol": e["symbol"],
            "topic": e["topic"], "source": e["source"], "resolution": e["resolution"],
            "how": x.how, "detail": x.detail,
        }));
    }
    let mut how_totals: BTreeMap<String, usize> = BTreeMap::new();
    for m in by_kind.values() {
        for (k, v) in m {
            *how_totals.entry(k.clone()).or_default() += v;
        }
    }
    write_result("edges", &json!({
        "edges": edges.len(),
        "by_kind": by_kind,
        "by_how": how_totals,
        "by_capability": by_cap,
        "not_expressible": not_expressible,
        "plan_edges_dropped": inputs.graph["plan_edges_dropped"],
        "rows": rows,
    }));
    assert_eq!(rows.len(), edges.len(), "every edge classified");
    let found: Vec<(String, String, String)> = not_expressible
        .iter()
        .map(|n| {
            (
                n["producer"].as_str().unwrap().to_string(),
                n["consumer"].as_str().unwrap().to_string(),
                n["symbol"].as_str().unwrap().to_string(),
            )
        })
        .collect();
    let known: Vec<(String, String, String)> =
        KNOWN_NOT_EXPRESSIBLE.iter().map(|(a, b, c)| (a.to_string(), b.to_string(), c.to_string())).collect();
    assert_eq!(found, known, "edges not expressible changed: {not_expressible:#?}");
}
