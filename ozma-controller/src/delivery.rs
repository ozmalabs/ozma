// SPDX-License-Identifier: AGPL-3.0-only
//! Lease delivery: which leases a capability instance is granted, and how
//! the grant reaches the worker (plan node B6).
//!
//! [`plan`] turns the manifest's lease requests and core-local policy into
//! [`PlannedLease`]s: the host resource each lease takes in the core's
//! [`LeaseTable`](ozma_capability::leases::LeaseTable) and the grant record
//! in A4.4's shape ([`LeaseRecord`], `leaseGrant` in the wire schema).
//!
//! Transport. A4.4 (ABI 1.1) delivers the records in lifecycle `register`
//! (`leases`, with `epoch` on exclusive leases). The host and every worker
//! here negotiate ABI 1.0, where delivery is core-local, so this module is
//! the only place that knows how a grant travels today:
//!
//! * process workers: [`EnvGrant`] JSON in [`LEASES_ENV`] (P1's format,
//!   which `ozma-grid` and the Python workers parse); the epoch reaches
//!   them through the storage marker the core writes before each start;
//! * in-process: the same [`EnvGrant`] value.
//!
//! On a connection that negotiated ABI 1.1 the host delivers the grants in
//! `register` through [`ControllerLeases`] ([`register_leases`] gives the
//! records, with the epochs [`crate::selection::CapabilityManager`]
//! granted in the lease table). The environment variable is set only for
//! workers configured with `lease_delivery: environment` (1.0 workers);
//! an in-process generation gets its grant as a Rust value and speaks 1.0.
//! A lease that core-local policy withholds (`ports.<id> = false`) cannot
//! be delivered on 1.1, which grants every lease or none: such a worker is
//! refused at `register`.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use ozma_capability::fault::{Fault, FaultError};
use ozma_capability::host::{LeaseHolder, LeaseProvider};
use ozma_capability::leases::{LeaseTable, ResourceKey};
use ozma_capability::wire::{EgressDestination, LeaseGrant};
use ozma_capability::manifest::{LeaseKind, LeaseUse, Manifest};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::selection::CapabilitySettings;

/// The `address` of a port lease record that core-local policy withholds.
pub const WITHHELD_PORT: &str = "127.0.0.1:0";

/// Environment variable carrying the [`EnvGrant`] to a process worker (ABI 1.0).
pub const LEASES_ENV: &str = "OZMA_LEASES";

/// P1's grant format (`ozma_grid::LeaseGrant`), per manifest resource ID.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EnvGrant {
    pub capability: String,
    #[serde(default)]
    pub storage: BTreeMap<String, PathBuf>,
    #[serde(default)]
    pub settings: BTreeMap<String, String>,
    #[serde(default)]
    pub ports: BTreeMap<String, String>,
    #[serde(default)]
    pub egress: BTreeMap<String, EgressGrant>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EgressGrant {
    pub profile: String,
    /// `<ip>/<prefix>:<port>`, `<ip>:<port>` or `<host>:<port>`; port may be `*`.
    pub allow: Vec<String>,
}

/// A4.4 `leaseGrant` (ABI 1.1): `{id, kind}` with the field of its kind
/// and, on an exclusive lease, `epoch`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LeaseRecord {
    pub id: String,
    pub kind: LeaseKind,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub epoch: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<PathBuf>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub address: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub egress: Option<Vec<Value>>,
}

/// How the core-local configuration delivers a capability's grants to its
/// process workers (`capabilities.<id>.lease_delivery`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LeaseDelivery {
    /// ABI 1.1: in lifecycle `register` (default).
    #[default]
    Register,
    /// ABI 1.0 workers: P1's [`EnvGrant`] in [`LEASES_ENV`].
    Environment,
}

struct Planned {
    leases: Vec<PlannedLease>,
    delivery: LeaseDelivery,
}

/// The host's [`LeaseProvider`] in the controller. The capability manager
/// grants each lease to an implementation in the shared [`LeaseTable`]
/// (with a new epoch) before it starts it; at `register` this provider
/// turns the plan and the table's current epochs into `leaseGrant` records.
/// Release and fencing stay with the manager's switch procedure.
#[derive(Clone, Default)]
pub struct ControllerLeases {
    table: LeaseTable,
    plans: Arc<Mutex<BTreeMap<String, Planned>>>,
}

impl ControllerLeases {
    pub fn new(table: LeaseTable) -> Self {
        Self {
            table,
            plans: Arc::default(),
        }
    }

    pub fn set_plan(&self, capability: &str, leases: Vec<PlannedLease>, delivery: LeaseDelivery) {
        self.plans
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(capability.to_string(), Planned { leases, delivery });
    }
}

impl LeaseProvider for ControllerLeases {
    fn grant(&self, h: &LeaseHolder<'_>, _overlap: bool) -> Result<Vec<LeaseGrant>, FaultError> {
        let plans = self.plans.lock().unwrap_or_else(|e| e.into_inner());
        let Some(plan) = plans.get(h.capability) else {
            if h.manifest.resources.is_empty() {
                return Ok(Vec::new());
            }
            return Err(FaultError::new(Fault::Unavailable, format!("{} has no lease plan", h.capability)));
        };
        if h.minor < 1 {
            // ABI 1.0: delivery is core-local (in-process values, or the
            // environment for workers configured for it).
            if plan.delivery == LeaseDelivery::Register && !plan.leases.is_empty() {
                tracing::info!(capability = h.capability, generation = h.generation, "ABI 1.0 generation: leases delivered core-locally, not in register");
            }
            return Ok(Vec::new());
        }
        // A port lease core-local policy withholds (`ports.<id> = false`)
        // still needs a record, since ABI 1.1 delivers every lease: it gets
        // the address `127.0.0.1:0` (no port), which the workers read as
        // "not granted" (partial grants are an open A4.5 question). Any
        // other lease without a plan cannot be granted.
        let mut withheld = Vec::new();
        for r in h.manifest.resources.iter().filter(|r| !plan.leases.iter().any(|l| l.id == r.id)) {
            if r.kind != LeaseKind::Port {
                return Err(FaultError::new(
                    Fault::Unavailable,
                    format!("lease {} of {} has no grant; ABI 1.1 delivers every lease", r.id, h.capability),
                ));
            }
            let mut g = LeaseGrant::new(r.id.clone(), r.kind);
            g.address = Some(WITHHELD_PORT.into());
            g.epoch = (r.use_ == LeaseUse::Exclusive).then_some(1);
            withheld.push(g);
        }
        let epochs: BTreeMap<ResourceKey, u64> = plan.leases.iter().map(|l| (l.key.clone(), self.table.epoch(&l.key))).collect();
        // Ranges only for a capability that declares ABI 1.2 (a 1.0 or 1.1
        // manifest's code expects host destinations, whatever minor its SDK
        // negotiates); its other rules keep the environment delivery.
        let ranges = h.minor >= 2 && h.manifest.contract.minor >= 2;
        let (records, unexpressible) = register_leases(&plan.leases, &epochs, ranges);
        if !unexpressible.is_empty() {
            tracing::warn!(capability = h.capability, ?unexpressible, "egress rules with no A4.4 record form are not delivered");
        }
        let mut out: Vec<LeaseGrant> = records
            .into_iter()
            .map(|r| record_to_grant(r, &plan.leases))
            .collect::<Result<_, _>>()?;
        out.extend(withheld);
        Ok(out)
    }

    fn release(&self, _capability: &str, _generation: u64) {}
}

fn record_to_grant(r: LeaseRecord, plan: &[PlannedLease]) -> Result<LeaseGrant, FaultError> {
    let mut g = LeaseGrant::new(r.id.clone(), r.kind);
    g.epoch = r.epoch.map(|e| e.max(1));
    g.path = r.path.map(|p| p.display().to_string());
    g.address = r.address;
    g.egress = r
        .egress
        .map(|e| e.into_iter().filter_map(|d| serde_json::from_value::<EgressDestination>(d).ok()).collect());
    match r.kind {
        LeaseKind::Secret | LeaseKind::HostNetwork | LeaseKind::HostService => {
            // An opaque handle for the provider's operations.
            let name = plan.iter().find(|l| l.id == r.id).map(|l| l.key.name.clone()).unwrap_or_default();
            let hex: String = name.bytes().map(|b| format!("{b:02x}")).collect();
            g.handle = Some(format!("lease-{hex}").chars().take(256).collect());
        }
        LeaseKind::Device => g.path = r.name.map(|n| format!("/dev/{n}")),
        _ => g.name = r.name,
    }
    if g.handle.as_ref().is_some_and(|h| h.len() < 16) {
        g.handle = g.handle.map(|h| format!("{h:-<16}"));
    }
    Ok(g)
}

/// One lease of an instance.
#[derive(Debug, Clone)]
pub struct PlannedLease {
    pub id: String,
    pub kind: LeaseKind,
    pub use_: LeaseUse,
    /// The host resource in the lease table.
    pub key: ResourceKey,
    /// Storage directory, settings name, port, or the egress rules.
    pub value: LeaseValue,
}

#[derive(Debug, Clone)]
pub enum LeaseValue {
    Storage(PathBuf),
    Setting(String),
    Port(String),
    Egress(EgressGrant),
    /// A kind this core does not deliver yet (device, secret): planned so
    /// the table records it, absent from the P1 transport.
    Other(String),
}

/// `udp:5353 (mDNS multicast, ...)` → `udp:5353`: manifests label ports in
/// free text; the first word is the port.
fn port_name(name: &str) -> String {
    name.split_whitespace().next().unwrap_or(name).to_string()
}

/// The leases of `manifest` under `settings`; `storage` maps each storage
/// resource ID to its directory. Port leases that policy withholds
/// (`ports.<id> = false`, P1's `mdns: false`) are not granted.
pub fn plan(manifest: &Manifest, settings: &CapabilitySettings, storage: &BTreeMap<String, PathBuf>) -> Vec<PlannedLease> {
    let mut out = Vec::new();
    for r in &manifest.resources {
        let (key, value) = match r.kind {
            LeaseKind::Storage => {
                let Some(dir) = storage.get(&r.id) else { continue };
                (ResourceKey::new(r.kind, dir.display().to_string()), LeaseValue::Storage(dir.clone()))
            }
            LeaseKind::Setting => (ResourceKey::new(r.kind, r.name.clone()), LeaseValue::Setting(r.name.clone())),
            LeaseKind::Port => {
                if settings.ports.get(&r.id) == Some(&false) {
                    continue;
                }
                let p = port_name(&r.name);
                (ResourceKey::new(r.kind, p.clone()), LeaseValue::Port(p))
            }
            LeaseKind::Network => {
                let profile = r
                    .egress
                    .as_ref()
                    .and_then(|e| serde_json::to_value(e).ok())
                    .and_then(|v| v.get("profile").and_then(Value::as_str).map(str::to_string))
                    .unwrap_or_default();
                // Without a profile in policy: every destination, as the
                // legacy controller (no egress policy) does.
                // The core node gateway (C7) is the core's own loopback
                // listener, whatever the deployment's policy names.
                let gateway = (profile == crate::node_gateway::GATEWAY_PROFILE)
                    .then(crate::node_gateway::gateway_addr)
                    .flatten()
                    .map(|a| vec![format!("{}/32:{}", a.ip(), a.port())]);
                let allow = gateway.or_else(|| settings.egress.get(&profile).cloned()).unwrap_or_else(|| vec!["0.0.0.0/0:*".into(), "::/0:*".into()]);
                (
                    ResourceKey::new(r.kind, format!("{}/{}", manifest.id, r.id)),
                    LeaseValue::Egress(EgressGrant { profile, allow }),
                )
            }
            _ => (ResourceKey::new(r.kind, r.name.clone()), LeaseValue::Other(r.name.clone())),
        };
        out.push(PlannedLease {
            id: r.id.clone(),
            kind: r.kind,
            use_: r.use_,
            key,
            value,
        });
    }
    out
}

/// The P1 transport of `leases`.
pub fn env_grant(capability: &str, leases: &[PlannedLease]) -> EnvGrant {
    let mut g = EnvGrant {
        capability: capability.into(),
        ..Default::default()
    };
    for l in leases {
        match &l.value {
            LeaseValue::Storage(d) => {
                g.storage.insert(l.id.clone(), d.clone());
            }
            LeaseValue::Setting(n) => {
                g.settings.insert(l.id.clone(), n.clone());
            }
            LeaseValue::Port(p) => {
                g.ports.insert(l.id.clone(), p.clone());
            }
            LeaseValue::Egress(e) => {
                g.egress.insert(l.id.clone(), e.clone());
            }
            LeaseValue::Other(_) => {}
        }
    }
    g
}

/// The A4.4 `register` `leases` for `leases` at `epochs` (exclusive
/// resources → current epoch). Returns the records and the egress rules
/// the records cannot express. Without `ranges` (a connection below ABI
/// 1.2) `egress` lists resolved `{protocol, host, port}` destinations, so a
/// CIDR wider than one address or a wildcard port has no record form; with
/// `ranges` (ABI 1.2) a CIDR is a range `{protocol, cidr, ports}` (a
/// wildcard port is every port), and only a DNS name with a wildcard port
/// has none.
pub fn register_leases(
    leases: &[PlannedLease],
    epochs: &BTreeMap<ResourceKey, u64>,
    ranges: bool,
) -> (Vec<LeaseRecord>, Vec<String>) {
    let mut records = Vec::new();
    let mut unexpressible = Vec::new();
    for l in leases {
        let mut r = LeaseRecord {
            id: l.id.clone(),
            kind: l.kind,
            epoch: (l.use_ == LeaseUse::Exclusive).then(|| epochs.get(&l.key).copied().unwrap_or(0)),
            path: None,
            name: None,
            address: None,
            egress: None,
        };
        match &l.value {
            LeaseValue::Storage(d) => r.path = Some(d.clone()),
            LeaseValue::Setting(n) => r.name = Some(n.clone()),
            LeaseValue::Port(p) => {
                let port = p.rsplit(':').next().unwrap_or(p);
                r.address = Some(format!("0.0.0.0:{port}"));
            }
            LeaseValue::Egress(e) => {
                let mut dests = Vec::new();
                for rule in &e.allow {
                    if ranges {
                        if let Some(d) = range_record(rule) {
                            dests.push(d);
                            continue;
                        }
                    }
                    let parsed = rule.rsplit_once(':').and_then(|(dest, port)| {
                        let port: u16 = port.parse().ok()?;
                        let host = match dest.split_once('/') {
                            Some((ip, "32")) if ip.parse::<std::net::Ipv4Addr>().is_ok() => ip,
                            Some((ip, "128")) if ip.parse::<std::net::Ipv6Addr>().is_ok() => ip,
                            Some(_) => return None,
                            None => dest,
                        };
                        Some(json!({"protocol": "tcp", "host": host, "port": port}))
                    });
                    match parsed {
                        Some(d) => dests.push(d),
                        None => unexpressible.push(format!("{}: {rule}", l.id)),
                    }
                }
                r.egress = Some(dests);
            }
            LeaseValue::Other(n) => r.name = Some(n.clone()),
        }
        records.push(r);
    }
    (records, unexpressible)
}

/// An allow rule `cidr:port` or `cidr:*` as an ABI 1.2 range record, if it
/// is one (a network with host bits zero).
fn range_record(rule: &str) -> Option<Value> {
    let (dest, port) = rule.rsplit_once(':')?;
    let (_, _) = dest.split_once('/')?;
    ozma_capability::manifest::Cidr::parse(dest).ok()?;
    let ports = match port {
        "*" => json!([{"from": 1, "to": 65535}]),
        p => json!([p.parse::<u16>().ok().filter(|p| *p >= 1)?]),
    };
    Some(json!({"protocol": "tcp", "cidr": dest, "ports": ports}))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog::descriptor;

    #[test]
    fn grid_plan_matches_p1() {
        let d = descriptor("grid").unwrap();
        let m = d.reference().unwrap().manifest;
        let mut s = CapabilitySettings::default();
        let storage = BTreeMap::from([("state".to_string(), PathBuf::from("/x"))]);
        let g = env_grant("grid", &plan(&m, &s, &storage));
        assert_eq!(g.storage["state"], PathBuf::from("/x"));
        assert_eq!(g.settings["settings"], "grid");
        assert_eq!(g.ports["mdns"], "udp:5353");
        assert_eq!(g.egress["desk-health"].profile, "grid-desks");
        // The format ozma-grid parses.
        let p1: ozma_grid::LeaseGrant = serde_json::from_value(serde_json::to_value(&g).unwrap()).unwrap();
        assert!(p1.egress["desk-health"].allows("198.51.100.7", 7380, &[]));
        s.ports.insert("mdns".into(), false);
        s.egress.insert("grid-desks".into(), vec!["192.0.2.10/32:7380".into(), "192.0.2.0/24:7380".into()]);
        let planned = plan(&m, &s, &storage);
        let g = env_grant("grid", &planned);
        assert!(!g.ports.contains_key("mdns"));
        let epochs = BTreeMap::from([(planned[0].key.clone(), 7)]);
        let (records, rest) = register_leases(&planned, &epochs, false);
        let v = serde_json::to_value(&records).unwrap();
        assert_eq!(v[0], json!({"id": "state", "kind": "storage", "epoch": 7, "path": "/x"}));
        assert_eq!(v[1], json!({"id": "settings", "kind": "setting", "epoch": 0, "name": "grid"}));
        assert_eq!(v[2]["egress"], json!([{"protocol": "tcp", "host": "192.0.2.10", "port": 7380}]));
        assert_eq!(rest, vec!["desk-health: 192.0.2.0/24:7380".to_string()]);
        // ABI 1.2: the range has a record form.
        let (records, rest) = register_leases(&planned, &epochs, true);
        let v = serde_json::to_value(&records).unwrap();
        assert_eq!(
            v[2]["egress"],
            json!([{"protocol": "tcp", "cidr": "192.0.2.10/32", "ports": [7380]}, {"protocol": "tcp", "cidr": "192.0.2.0/24", "ports": [7380]}])
        );
        assert!(rest.is_empty());
    }

    #[test]
    fn discovery_port_label() {
        let d = descriptor("discovery").unwrap();
        let m = d.reference().unwrap().manifest;
        let storage = BTreeMap::from([("state".to_string(), PathBuf::from("/d"))]);
        let p = plan(&m, &CapabilitySettings::default(), &storage);
        let mdns = p.iter().find(|l| l.id == "mdns").unwrap();
        assert_eq!(mdns.key, ResourceKey::new(LeaseKind::Port, "udp:5353"));
        assert_eq!(mdns.use_, LeaseUse::Shared);
    }
}
