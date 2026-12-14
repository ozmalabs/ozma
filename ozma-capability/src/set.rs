// SPDX-License-Identifier: AGPL-3.0-only
//! Rules over a loaded set of manifests: ABI, one provider per contract
//! major, resolved requirements, no cycles, route ownership, one publisher
//! per topic and resolved subscriptions. An update is checked as a set.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::manifest::{validate_rules, Abi, Manifest, ManifestError, Method, Provided, TopicRef};
use crate::routes::{RouteMatcher, RouteShape};
use crate::topics::TopicMatcher;

/// A route the core serves itself. Without `methods` it reserves every
/// method; a core tail reserves its whole subtree.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReservedRoute {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub methods: Option<Vec<Method>>,
}

impl ReservedRoute {
    pub fn shape(&self) -> RouteShape<'_> {
        RouteShape {
            path: &self.path,
            methods: self.methods.as_deref(),
        }
    }
}

/// What the core itself serves: its ABI, contracts, topics and reserved
/// routes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CoreDescriptor {
    pub contract: Abi,
    pub contracts: Vec<Provided>,
    pub topics: Vec<TopicRef>,
    pub reserved_routes: Vec<ReservedRoute>,
}

impl CoreDescriptor {
    /// Parse a core table. The draft-1 `reserved_prefixes` form is refused.
    pub fn from_value(value: &Value) -> Result<Self, ManifestError> {
        if value.get("reserved_prefixes").is_some() {
            return Err(rule(
                "core reserved_prefixes is replaced by reserved_routes (path templates)",
            ));
        }
        let core: CoreDescriptor = serde_json::from_value(value.clone())
            .map_err(|e| ManifestError::Schema(e.to_string()))?;
        for r in &core.reserved_routes {
            if !crate::naming::valid_path_template(&r.path) {
                return Err(ManifestError::Schema(format!("core route path {}", r.path)));
            }
        }
        Ok(core)
    }
}

/// Local policy for `auth: none` routes:
/// `{"unauthenticated": {cap: {"write_routes": [ids]}}}`. A capability not
/// listed may expose none; a listed one may expose read routes and the
/// write routes listed by ID. The default is empty.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RoutePolicy {
    #[serde(default)]
    pub unauthenticated: BTreeMap<String, UnauthenticatedAllowance>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UnauthenticatedAllowance {
    #[serde(default)]
    pub write_routes: Vec<String>,
}

/// Check a manifest's `auth: none` routes against local policy.
pub fn check_route_policy(m: &Manifest, policy: &RoutePolicy) -> Result<(), ManifestError> {
    let allowed = policy.unauthenticated.get(&m.id);
    for route in m.routes.iter().filter(|r| r.is_unauthenticated()) {
        let Some(allowed) = allowed else {
            return Err(rule(format!(
                "{}: unauthenticated route {} is not allowed by local policy",
                m.id, route.id
            )));
        };
        if route.is_write_route() && !allowed.write_routes.contains(&route.id) {
            return Err(rule(format!(
                "{}: unauthenticated write route {} is not listed by local policy",
                m.id, route.id
            )));
        }
    }
    Ok(())
}

fn rule(msg: impl Into<String>) -> ManifestError {
    ManifestError::Rule(msg.into())
}

/// The rules engines and local policy a set check uses.
pub struct SetRules<'a> {
    pub routes: &'a dyn RouteMatcher,
    pub topics: &'a dyn TopicMatcher,
    pub policy: &'a RoutePolicy,
}

fn find_cycle(graph: &BTreeMap<String, BTreeSet<String>>) -> Option<Vec<String>> {
    #[derive(PartialEq)]
    enum Mark {
        Open,
        Done,
    }
    fn visit(
        node: &str,
        graph: &BTreeMap<String, BTreeSet<String>>,
        marks: &mut BTreeMap<String, Mark>,
        path: &mut Vec<String>,
    ) -> Option<Vec<String>> {
        marks.insert(node.to_string(), Mark::Open);
        path.push(node.to_string());
        for dep in graph.get(node).into_iter().flatten() {
            match marks.get(dep.as_str()) {
                Some(Mark::Open) => {
                    let start = path.iter().position(|p| p == dep).unwrap_or(0);
                    let mut cycle = path[start..].to_vec();
                    cycle.push(dep.clone());
                    return Some(cycle);
                }
                Some(Mark::Done) => {}
                None => {
                    if let Some(c) = visit(dep, graph, marks, path) {
                        return Some(c);
                    }
                }
            }
        }
        path.pop();
        marks.insert(node.to_string(), Mark::Done);
        None
    }
    let mut marks = BTreeMap::new();
    for node in graph.keys() {
        if !marks.contains_key(node.as_str()) {
            if let Some(c) = visit(node, graph, &mut marks, &mut Vec::new()) {
                return Some(c);
            }
        }
    }
    None
}

/// Check a set of manifests against one core. Returns a dependency-first
/// load order and, per capability, the capabilities it depends on.
pub fn verify_set(
    manifests: &[&Manifest],
    core: &CoreDescriptor,
    rules: &SetRules<'_>,
) -> Result<LoadPlan, ManifestError> {
    for m in manifests {
        validate_rules(m, rules.routes)?;
    }
    let mut by_id = BTreeMap::new();
    for m in manifests {
        if by_id.insert(m.id.clone(), *m).is_some() {
            return Err(rule(format!("duplicate capability {}", m.id)));
        }
    }
    for m in manifests {
        if m.contract.major != core.contract.major || m.contract.minor > core.contract.minor {
            return Err(rule(format!(
                "{}: contract ABI {} is not served by core {}",
                m.id, m.contract, core.contract
            )));
        }
    }
    let mut providers: BTreeMap<(String, u32), (String, u32)> = core
        .contracts
        .iter()
        .map(|c| ((c.contract.clone(), c.major), ("core".to_string(), c.minor)))
        .collect();
    for m in manifests {
        for p in &m.provides {
            let key = (p.contract.clone(), p.major);
            if let Some((owner, _)) = providers.get(&key) {
                return Err(rule(format!(
                    "{}/{} is provided by both {owner} and {}",
                    p.contract, p.major, m.id
                )));
            }
            providers.insert(key, (m.id.clone(), p.minor));
        }
    }
    let mut graph: BTreeMap<String, BTreeSet<String>> =
        manifests.iter().map(|m| (m.id.clone(), BTreeSet::new())).collect();
    for m in manifests {
        for r in &m.requires {
            let Some((owner, minor)) = providers.get(&(r.contract.clone(), r.major)) else {
                return Err(rule(format!(
                    "{}: requires {}/{} with no provider",
                    m.id, r.contract, r.major
                )));
            };
            if *minor < r.min_minor {
                return Err(rule(format!(
                    "{}: requires {}/{}.{} but {owner} provides minor {minor}",
                    m.id, r.contract, r.major, r.min_minor
                )));
            }
            if owner != "core" {
                graph.entry(m.id.clone()).or_default().insert(owner.clone());
            }
        }
    }
    if let Some(cycle) = find_cycle(&graph) {
        return Err(rule(format!("dependency cycle: {}", cycle.join(" -> "))));
    }
    let reserved = &core.reserved_routes;
    for (i, a) in reserved.iter().enumerate() {
        for b in &reserved[i + 1..] {
            if rules.routes.conflict(a.shape(), b.shape()) {
                return Err(rule(format!(
                    "core routes {} and {} conflict",
                    a.path, b.path
                )));
            }
        }
    }
    let mut owned: Vec<(&str, &crate::manifest::Route)> = Vec::new();
    for m in manifests {
        check_route_policy(m, rules.policy)?;
        for route in &m.routes {
            for c in reserved {
                if rules.routes.core_conflict(c.shape(), route.shape()) {
                    return Err(rule(format!(
                        "{}: route {} {} conflicts with reserved core route {}",
                        m.id, route.id, route.path, c.path
                    )));
                }
            }
            for (owner, other) in &owned {
                if rules.routes.conflict(other.shape(), route.shape()) {
                    return Err(rule(format!(
                        "{}: route {} {} conflicts with route {} of {owner}",
                        m.id, route.id, route.path, other.id
                    )));
                }
            }
        }
        owned.extend(m.routes.iter().map(|r| (m.id.as_str(), r)));
    }
    let mut publishers: BTreeMap<TopicRef, String> = core
        .topics
        .iter()
        .map(|t| (t.clone(), "core".to_string()))
        .collect();
    for m in manifests {
        for t in &m.events.publish {
            if let Some(owner) = publishers.get(t) {
                return Err(rule(format!(
                    "topic {}/{} is published by both {owner} and {}",
                    t.topic, t.major, m.id
                )));
            }
            publishers.insert(t.clone(), m.id.clone());
        }
    }
    for m in manifests {
        for s in &m.events.subscribe {
            // A wildcard subscription is a pattern; it need not match a loaded topic.
            if !rules.topics.is_pattern(s) && !publishers.contains_key(s) {
                return Err(rule(format!(
                    "{}: subscribes to {}/{} with no publisher",
                    m.id, s.topic, s.major
                )));
            }
        }
    }
    let mut order = Vec::new();
    let mut done = BTreeSet::new();
    fn place(
        node: &str,
        graph: &BTreeMap<String, BTreeSet<String>>,
        done: &mut BTreeSet<String>,
        order: &mut Vec<String>,
    ) {
        if done.insert(node.to_string()) {
            for dep in graph.get(node).into_iter().flatten() {
                place(dep, graph, done, order);
            }
            order.push(node.to_string());
        }
    }
    for node in graph.keys() {
        place(node, &graph, &mut done, &mut order);
    }
    Ok(LoadPlan {
        order,
        depends_on: graph,
    })
}

/// A verified set: dependency-first order and the dependency graph.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoadPlan {
    pub order: Vec<String>,
    pub depends_on: BTreeMap<String, BTreeSet<String>>,
}

/// Admit a staged update only if the set with it replacing its predecessor
/// still verifies.
pub fn check_update(
    loaded: &[&Manifest],
    new: &Manifest,
    core: &CoreDescriptor,
    rules: &SetRules<'_>,
) -> Result<LoadPlan, ManifestError> {
    if !loaded.iter().any(|m| m.id == new.id) {
        return Err(rule(format!("{} is not loaded", new.id)));
    }
    let set: Vec<&Manifest> = loaded
        .iter()
        .map(|m| if m.id == new.id { new } else { *m })
        .collect();
    verify_set(&set, core, rules)
}

/// The manifest's dispatch names a template in an
/// `org.ozma.service-dispatch/1` document whose instance key and resources
/// match its lease requests. The dispatch document itself is not validated
/// here (that is the service-dispatch checker's job).
pub fn check_dispatch(m: &Manifest, dispatch_doc: &Value) -> Result<(), ManifestError> {
    let templates = dispatch_doc
        .get("templates")
        .and_then(Value::as_array)
        .ok_or_else(|| rule("dispatch document has no templates"))?;
    let template = templates
        .iter()
        .find(|t| {
            t.get("id").and_then(Value::as_str) == Some(&m.dispatch.template.id)
                && t.get("revision").and_then(Value::as_str) == Some(&m.dispatch.template.revision)
        })
        .ok_or_else(|| {
            rule(format!(
                "{}: dispatch template {}@{} not found",
                m.id, m.dispatch.template.id, m.dispatch.template.revision
            ))
        })?;
    let key = serde_json::to_value(m.dispatch.instance_key).unwrap_or(Value::Null);
    if template.get("instanceKey") != Some(&key) {
        return Err(rule(format!(
            "{}: dispatch instance_key differs from its template",
            m.id
        )));
    }
    let want: BTreeMap<String, (Value, Value, Value)> = m
        .resources
        .iter()
        .map(|r| {
            (
                r.id.clone(),
                (
                    serde_json::to_value(r.use_).unwrap_or(Value::Null),
                    serde_json::to_value(r.share_within).unwrap_or(Value::Null),
                    serde_json::to_value(r.access).unwrap_or(Value::Null),
                ),
            )
        })
        .collect();
    let have: BTreeMap<String, (Value, Value, Value)> = template
        .get("resources")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .map(|r| {
            let get = |k: &str| r.get(k).cloned().unwrap_or(Value::Null);
            (
                r.get("id").and_then(Value::as_str).unwrap_or("").to_string(),
                (get("use"), get("shareWithin"), get("access")),
            )
        })
        .collect();
    if want != have {
        return Err(rule(format!(
            "{}: template resources differ from manifest lease requests",
            m.id
        )));
    }
    Ok(())
}
