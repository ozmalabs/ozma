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
        RouteShape::any(&self.path, self.methods.as_deref())
    }
}

/// What the core itself serves: its ABI, contracts, topics, reserved
/// routes and (ABI 1.1) its own host names, which no Host claim may cover.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CoreDescriptor {
    pub contract: Abi,
    pub contracts: Vec<Provided>,
    pub topics: Vec<TopicRef>,
    pub reserved_routes: Vec<ReservedRoute>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub hosts: Vec<String>,
}

/// Keys of a published core table (`capabilities/core/core.json`) that
/// document the core contract and are not part of the core table the set
/// rules use. [`CoreDescriptor::from_value`] ignores them, and any key
/// starting with `$`; every other unknown key is refused, so a misspelt
/// rule key cannot pass silently.
/// `local_policy` is the core's policy for its own reserved routes
/// (`set_cookie`, `set_cookie_insecure` of the core login routes), which
/// the set rules do not use.
pub const CORE_DOCUMENTATION_KEYS: [&str; 5] =
    ["a3_inventory_sha256", "routes", "extension_points", "fallback_routes", "local_policy"];

impl CoreDescriptor {
    /// Parse a core table, as the SDK vectors and `core.json` publish it:
    /// `contract`, `contracts`, `topics`, `reserved_routes` and optional
    /// `hosts`; documentation keys ([`CORE_DOCUMENTATION_KEYS`], `$...`) are
    /// ignored. The draft-1 `reserved_prefixes` form is refused.
    pub fn from_value(value: &Value) -> Result<Self, ManifestError> {
        if value.get("reserved_prefixes").is_some() {
            return Err(rule(
                "core reserved_prefixes is replaced by reserved_routes (path templates)",
            ));
        }
        let mut table = value.clone();
        if let Value::Object(map) = &mut table {
            map.retain(|k, _| !k.starts_with('$') && !CORE_DOCUMENTATION_KEYS.contains(&k.as_str()));
        }
        let core: CoreDescriptor = serde_json::from_value(table)
            .map_err(|e| ManifestError::Schema(e.to_string()))?;
        for h in &core.hosts {
            if !crate::naming::valid_host_pattern(h) || h.starts_with("*.") {
                return Err(ManifestError::Schema(format!("core host {h}")));
            }
        }
        for r in &core.reserved_routes {
            if !crate::naming::valid_path_template(&r.path) {
                return Err(ManifestError::Schema(format!("core route path {}", r.path)));
            }
        }
        Ok(core)
    }
}

/// Core-local policy (`local-policy.json`), every key of it:
///
/// * `unauthenticated`: `{cap: {"write_routes": [ids]}}`. A capability not
///   listed may expose no `auth: none` route; a listed one may expose read
///   routes and the write routes listed by ID.
/// * `host_leases`: `{cap: [lease ids]}`, the `host-network` and
///   `host-service` leases admitted (ABI 1.1).
/// * `host_routes`: `{cap: [host or *.suffix]}`, the Host claims admitted.
/// * `node_credentials`, `client_certificates`: `{cap: [route ids]}`,
///   transitional listings for 1.0 manifests; a 1.1 manifest declares route
///   `principals` and `client_cert` instead, and a listing of its routes is
///   refused.
/// * `browser_session`: `{cap: [route ids]}` authenticated by the browser
///   session cookie (each must require authentication).
/// * `set_cookie`: `{cap: [route ids]}` whose `set-cookie` the edge
///   forwards, for the names in `set_cookie_names` (`{cap: [names]}`).
/// * `cors`: allowed origins, credentials and preflight `max_age`.
///
/// `schema` and keys starting with `$` are documentation. Any other key is
/// refused when the policy is parsed. Listings for capabilities that are
/// not in the set are not checked (a deployment's policy may name
/// capabilities it has not loaded). The default is empty.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RoutePolicy {
    #[serde(default)]
    pub unauthenticated: BTreeMap<String, UnauthenticatedAllowance>,
    #[serde(default)]
    pub host_leases: BTreeMap<String, Vec<String>>,
    #[serde(default)]
    pub host_routes: BTreeMap<String, Vec<String>>,
    #[serde(default)]
    pub node_credentials: BTreeMap<String, Vec<String>>,
    #[serde(default)]
    pub client_certificates: BTreeMap<String, Vec<String>>,
    #[serde(default)]
    pub browser_session: BTreeMap<String, Vec<String>>,
    #[serde(default)]
    pub set_cookie: BTreeMap<String, Vec<String>>,
    #[serde(default)]
    pub set_cookie_names: BTreeMap<String, Vec<String>>,
    /// Revision 5: `set_cookie` routes that may set cookies without
    /// `Secure` on a request received over plain http.
    #[serde(default)]
    pub set_cookie_insecure: BTreeMap<String, Vec<String>>,
    /// Revision 5: each credential route (ABI 1.2) by ID.
    #[serde(default)]
    pub credential_routes: BTreeMap<String, Vec<String>>,
    /// Revision 7: each `browser_session: optional` route (ABI 1.4) by ID;
    /// for a manifest below 1.4 the inert interim form.
    #[serde(default)]
    pub browser_session_optional: BTreeMap<String, Vec<String>>,
    /// Revision 5: named egress profiles, destinations in host or range form.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub egress_profiles: Option<BTreeMap<String, Vec<crate::manifest::Egress>>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cors: Option<CorsPolicy>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub schema: Option<String>,
}

/// Core-local CORS policy, applied only at the edge.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CorsPolicy {
    #[serde(default)]
    pub origins: Vec<String>,
    #[serde(default)]
    pub credentials: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_age: Option<u64>,
}

impl RoutePolicy {
    /// Parse a policy document; documentation keys (`$comment`, `schema`)
    /// are allowed, any other unknown key is refused.
    pub fn from_value(value: &Value) -> Result<Self, ManifestError> {
        let mut v = value.clone();
        if let Value::Object(map) = &mut v {
            map.retain(|k, _| !k.starts_with('$'));
        }
        serde_json::from_value(v).map_err(|e| ManifestError::Schema(format!("local policy: {e}")))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UnauthenticatedAllowance {
    #[serde(default)]
    pub write_routes: Vec<String>,
}

/// Whether every host a claim matches is matched by a policy pattern.
pub fn host_within(claim: &str, pattern: &str) -> bool {
    if claim == pattern {
        return true;
    }
    match pattern.strip_prefix('*') {
        Some(suffix) => claim.strip_prefix("*.").unwrap_or(claim).ends_with(suffix),
        None => false,
    }
}

/// Whether a request's Host (any case, port removed) matches a claim.
pub fn host_matches(pattern: &str, host: &str) -> bool {
    let mut host = host.to_ascii_lowercase();
    if host.starts_with('[') {
        if let Some(end) = host.find(']') {
            host.truncate(end + 1);
        }
    } else if host.matches(':').count() == 1 {
        if let Some((h, _)) = host.rsplit_once(':') {
            host = h.to_string();
        }
    }
    match pattern.strip_prefix('*') {
        Some(suffix) => host.ends_with(suffix) && host.len() > suffix.len(),
        None => host == pattern,
    }
}

/// The claim the edge hands `host` to: an exact name beats a wildcard and
/// a longer wildcard suffix a shorter one.
pub fn resolve_host<'a, O>(claims: &'a [(O, crate::manifest::HostRoute)], host: &str) -> Option<&'a (O, crate::manifest::HostRoute)> {
    claims
        .iter()
        .filter(|(_, c)| host_matches(&c.host, host))
        .max_by_key(|(_, c)| (!c.host.starts_with("*."), c.host.len()))
}

fn is_cookie_name(n: &str) -> bool {
    !n.is_empty() && n.bytes().all(|b| b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b))
}

fn is_origin(o: &str) -> bool {
    let Some((scheme, rest)) = o.split_once("://") else {
        return false;
    };
    matches!(scheme, "http" | "https") && !rest.is_empty() && !rest.contains('/') && !rest.contains(char::is_whitespace)
}

/// Check the policy's own shape (cookie names, CORS origins).
pub fn check_policy_document(policy: &RoutePolicy) -> Result<(), ManifestError> {
    for (cap, names) in &policy.set_cookie_names {
        if let Some(n) = names.iter().find(|n| !is_cookie_name(n)) {
            return Err(rule(format!("local policy set_cookie_names for {cap}: {n:?} is not a cookie name")));
        }
    }
    if let Some(c) = &policy.cors {
        if let Some(o) = c.origins.iter().find(|o| !is_origin(o)) {
            return Err(rule(format!("local policy cors: {o:?} is not an origin")));
        }
        if c.max_age.is_some_and(|a| a > 86_400) {
            return Err(rule("local policy cors max_age over 86400"));
        }
    }
    Ok(())
}

/// Check a manifest against every key of local policy that names it.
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
    if let Some(allowed) = policy.unauthenticated.get(&m.id) {
        for id in &allowed.write_routes {
            match m.route(id) {
                Some(r) if r.is_unauthenticated() => {}
                Some(_) => {
                    return Err(rule(format!(
                        "{}: local policy unauthenticated lists route {id}, which requires authentication",
                        m.id
                    )))
                }
                None => return Err(rule(format!("{}: local policy unauthenticated names unknown route {id}", m.id))),
            }
        }
    }
    let route_ids: BTreeSet<&str> = m.routes.iter().map(|r| r.id.as_str()).collect();
    for (key, field, listing) in [
        ("node_credentials", "principals", &policy.node_credentials),
        ("client_certificates", "client_cert", &policy.client_certificates),
    ] {
        let Some(ids) = listing.get(&m.id) else { continue };
        if m.contract.minor >= 1 {
            // Revision 4: route principals and client_cert replace the
            // core-local listings for 1.1 manifests.
            let listed: BTreeSet<&str> = ids.iter().map(String::as_str).filter(|i| route_ids.contains(i)).collect();
            if !listed.is_empty() {
                return Err(rule(format!(
                    "{}: local policy {key} lists {}; an ABI 1.1 manifest declares route {field} instead",
                    m.id,
                    listed.into_iter().collect::<Vec<_>>().join(", ")
                )));
            }
        }
        if let Some(id) = ids.iter().find(|i| !route_ids.contains(i.as_str())) {
            return Err(rule(format!("{}: local policy {key} names unknown route {id}", m.id)));
        }
    }
    if let Some(ids) = policy.browser_session.get(&m.id) {
        for id in ids {
            match m.route(id) {
                Some(r) if !r.is_unauthenticated() => {}
                Some(_) => {
                    return Err(rule(format!(
                        "{}: local policy browser_session lists route {id}, which must require authentication",
                        m.id
                    )))
                }
                None => return Err(rule(format!("{}: local policy browser_session names unknown route {id}", m.id))),
            }
        }
    }
    if let Some(ids) = policy.set_cookie.get(&m.id) {
        for id in ids {
            match m.route(id) {
                Some(r) if r.kind == crate::manifest::RouteKind::Http => {}
                Some(_) => return Err(rule(format!("{}: local policy set_cookie lists websocket route {id}", m.id))),
                None => return Err(rule(format!("{}: local policy set_cookie names unknown route {id}", m.id))),
            }
        }
    }
    if let Some(ids) = policy.set_cookie_insecure.get(&m.id) {
        let listed = policy.set_cookie.get(&m.id);
        for id in ids {
            if m.route(id).is_none() {
                return Err(rule(format!("{}: local policy set_cookie_insecure names unknown route {id}", m.id)));
            }
            if !listed.is_some_and(|l| l.contains(id)) {
                return Err(rule(format!(
                    "{}: local policy set_cookie_insecure lists route {id}, which set_cookie does not list",
                    m.id
                )));
            }
        }
    }
    let listed: BTreeSet<&str> =
        policy.credential_routes.get(&m.id).into_iter().flatten().map(String::as_str).collect();
    for route in m.routes.iter().filter(|r| r.credential.is_some()) {
        if !listed.contains(route.id.as_str()) {
            return Err(rule(format!(
                "{}: credential route {} is not listed by local policy credential_routes",
                m.id, route.id
            )));
        }
    }
    let listed: BTreeSet<&str> =
        policy.browser_session_optional.get(&m.id).into_iter().flatten().map(String::as_str).collect();
    for route in m.routes.iter().filter(|r| r.optional_session()) {
        if !listed.contains(route.id.as_str()) {
            return Err(rule(format!(
                "{}: browser_session optional route {} is not listed by local policy browser_session_optional",
                m.id, route.id
            )));
        }
    }
    if m.contract.minor >= 4 {
        let fields: BTreeSet<&str> = m.routes.iter().filter(|r| r.optional_session()).map(|r| r.id.as_str()).collect();
        let stray: Vec<&str> = listed.difference(&fields).copied().collect();
        if !stray.is_empty() {
            return Err(rule(format!(
                "{}: local policy browser_session_optional lists {}; an ABI 1.4 manifest declares route browser_session instead",
                m.id,
                stray.join(", ")
            )));
        }
    }
    if policy.egress_profiles.is_some() {
        for lease in m.resources.iter().filter(|l| l.kind == crate::manifest::LeaseKind::Network) {
            resolve_egress(m, lease, policy)?;
        }
    }
    let leases = policy.host_leases.get(&m.id);
    for lease in m.resources.iter().filter(|l| l.kind.is_host_provider()) {
        if !leases.is_some_and(|ls| ls.contains(&lease.id)) {
            return Err(rule(format!(
                "{}: {} lease {} is not admitted by local policy",
                m.id,
                lease.kind.as_str(),
                lease.id
            )));
        }
    }
    for id in leases.into_iter().flatten() {
        if !m.resources.iter().any(|l| &l.id == id && l.kind.is_host_provider()) {
            return Err(rule(format!("{}: local policy host_leases names {id}, which is not a host-provider lease", m.id)));
        }
    }
    let patterns = policy.host_routes.get(&m.id).map(Vec::as_slice).unwrap_or(&[]);
    for claim in m.host_routes() {
        if !patterns.iter().any(|p| host_within(&claim.host, p)) {
            return Err(rule(format!(
                "{}: host route {} claims {}, which local policy does not allow",
                m.id, claim.id, claim.host
            )));
        }
    }
    Ok(())
}

/// The destinations a `network` lease is granted: its own, or its profile's
/// from local policy `egress_profiles`. A profile without a definition is
/// refused when the policy defines profiles; one that resolves to a range
/// needs an ABI 1.2 manifest, since only a 1.2 connection carries a range.
pub fn resolve_egress(
    m: &Manifest,
    lease: &crate::manifest::Lease,
    policy: &RoutePolicy,
) -> Result<Vec<crate::manifest::Egress>, ManifestError> {
    let Some(egress) = &lease.egress else { return Ok(Vec::new()) };
    let Some(profile) = &egress.profile else { return Ok(vec![egress.clone()]) };
    let Some(destinations) = policy.egress_profiles.as_ref().and_then(|p| p.get(profile)) else {
        return Err(rule(format!(
            "{}: lease {} egress profile {profile} is not defined by local policy",
            m.id, lease.id
        )));
    };
    for d in destinations {
        if d.profile.is_some() || !crate::manifest::valid_egress_shape(d) {
            return Err(rule(format!("local policy egress profile {profile}: a destination is a host form or a range")));
        }
        if d.is_range() {
            crate::manifest::check_egress_range(&format!("egress profile {profile}"), d)?;
            if m.contract.minor < 2 {
                return Err(rule(format!(
                    "{}: lease {} egress profile {profile} resolves to a range, which needs contract ABI 1.2",
                    m.id, lease.id
                )));
            }
        }
    }
    Ok(destinations.clone())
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
    let mut object_types: BTreeMap<String, String> = BTreeMap::new();
    for m in manifests {
        for obj in m.objects.iter().flatten() {
            if let Some(owner) = object_types.insert(obj.type_.clone(), m.id.clone()) {
                return Err(rule(format!(
                    "object type {} is declared by both {owner} and {}",
                    obj.type_, m.id
                )));
            }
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
    check_policy_document(rules.policy)?;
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
    let mut claimed: BTreeMap<&str, &str> = BTreeMap::new();
    for m in manifests {
        for claim in m.host_routes() {
            if let Some(h) = core.hosts.iter().find(|h| host_matches(&claim.host, h)) {
                return Err(rule(format!(
                    "{}: host route {} claims controller host {h}",
                    m.id, claim.id
                )));
            }
            if let Some(other) = claimed.insert(&claim.host, &m.id) {
                return Err(rule(format!(
                    "{}: host route {} {} is also claimed by {other}",
                    m.id, claim.id, claim.host
                )));
            }
        }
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
