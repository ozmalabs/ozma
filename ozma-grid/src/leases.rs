// SPDX-License-Identifier: AGPL-3.0-only
//! The leases the core grants a grid instance, and how the grid uses them.
//!
//! The capability contract (A4.3) declares leases in the manifest but has no
//! record that delivers a granted lease to a worker. Until it does, the
//! controller hands the grant over core-locally (P1):
//!
//! * process workers: JSON in the environment variable [`LEASES_ENV`], which
//!   the worker removes at start;
//! * in-process: the same [`LeaseGrant`] value.
//!
//! The exclusive `storage` lease is fenced with a marker file
//! ([`MARKER_FILE`]) in the leased directory. The core writes the marker,
//! with a new epoch, before it starts the next owner; an owner reads the
//! epoch once at start and checks it before every write, so a stale owner
//! cannot overwrite the next owner's state. The `setting` lease is read
//! through the core's `settings.get`. The `network` lease carries the
//! resolved egress profile; with the native process backend nothing
//! enforces it below the worker (no network isolation), so the worker
//! checks every destination itself.

use std::net::IpAddr;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// Environment variable carrying the [`LeaseGrant`] JSON to a process worker.
pub const LEASES_ENV: &str = "OZMA_LEASES";
/// Fencing marker in the leased storage directory.
pub const MARKER_FILE: &str = ".ozma-lease.json";

/// What the core granted, per manifest resource ID.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LeaseGrant {
    pub capability: String,
    /// `storage` leases: resource ID → directory.
    #[serde(default)]
    pub storage: std::collections::BTreeMap<String, PathBuf>,
    /// `setting` leases: resource ID → settings name (keys `<name>` and `<name>.*`).
    #[serde(default)]
    pub settings: std::collections::BTreeMap<String, String>,
    /// `port` leases granted: resource ID → port name (`udp:5353`).
    #[serde(default)]
    pub ports: std::collections::BTreeMap<String, String>,
    /// `network` leases: resource ID → resolved egress profile.
    #[serde(default)]
    pub egress: std::collections::BTreeMap<String, EgressGrant>,
}

/// A resolved egress profile: destinations the holder may connect to.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EgressGrant {
    pub profile: String,
    /// `<ip>/<prefix>:<port>`, `<ip>:<port>` or `<hostname>:<port>`; the
    /// port may be `*`.
    pub allow: Vec<String>,
}

impl EgressGrant {
    /// Whether `host:port` is allowed. Hostnames match literally (the
    /// worker connects to the resolved addresses only if one of them, or
    /// the name itself, is allowed).
    pub fn allows(&self, host: &str, port: u16, resolved: &[IpAddr]) -> bool {
        self.allow.iter().any(|rule| {
            let Some((dest, p)) = rule.rsplit_once(':') else {
                return false;
            };
            if p != "*" && p.parse::<u16>().ok() != Some(port) {
                return false;
            }
            if let Some((net, prefix)) = dest.split_once('/') {
                let (Ok(net), Ok(prefix)) = (net.parse::<IpAddr>(), prefix.parse::<u8>()) else {
                    return false;
                };
                let literal = host.parse::<IpAddr>().ok();
                return literal.iter().chain(resolved).any(|ip| in_net(*ip, net, prefix));
            }
            if let Ok(ip) = dest.parse::<IpAddr>() {
                return host.parse::<IpAddr>().ok() == Some(ip) || resolved.contains(&ip);
            }
            dest.eq_ignore_ascii_case(host)
        })
    }
}

fn in_net(ip: IpAddr, net: IpAddr, prefix: u8) -> bool {
    match (ip, net) {
        (IpAddr::V4(a), IpAddr::V4(n)) if prefix <= 32 => {
            let mask = if prefix == 0 { 0 } else { u32::MAX << (32 - prefix) };
            u32::from(a) & mask == u32::from(n) & mask
        }
        (IpAddr::V6(a), IpAddr::V6(n)) if prefix <= 128 => {
            let mask = if prefix == 0 { 0 } else { u128::MAX << (128 - prefix) };
            u128::from(a) & mask == u128::from(n) & mask
        }
        _ => false,
    }
}

/// The fencing marker the core writes into a storage lease.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LeaseMarker {
    pub capability: String,
    pub resource: String,
    /// Which implementation holds the lease (`legacy`, `python`, `rust`).
    pub holder: String,
    pub epoch: u64,
}

impl LeaseMarker {
    pub fn read(dir: &Path) -> std::io::Result<Self> {
        let text = std::fs::read(dir.join(MARKER_FILE))?;
        serde_json::from_slice(&text).map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))
    }

    /// Write atomically (temporary file, fsync, rename, directory fsync), mode 0600.
    pub fn write(&self, dir: &Path) -> std::io::Result<()> {
        crate::store::write_atomic(dir, MARKER_FILE, &serde_json::to_vec(self)?, true)
    }
}

impl LeaseGrant {
    /// Read and remove [`LEASES_ENV`].
    pub fn take_from_environment() -> anyhow::Result<Self> {
        Self::take_optional_from_environment()?.ok_or_else(|| anyhow::anyhow!("{LEASES_ENV} is not set"))
    }

    /// The grant in [`LEASES_ENV`] if the core delivers it there (ABI 1.0
    /// workers), removing the variable; `None` when it delivers the grant in
    /// `register` instead (ABI 1.1).
    pub fn take_optional_from_environment() -> anyhow::Result<Option<Self>> {
        let Ok(text) = std::env::var(LEASES_ENV) else {
            return Ok(None);
        };
        std::env::remove_var(LEASES_ENV);
        serde_json::from_str(&text).map(Some).map_err(|e| anyhow::anyhow!("{LEASES_ENV}: {e}"))
    }

    /// The grant from the `register` lease records (ABI 1.1), in this
    /// crate's form. Port leases keep their record address; an egress
    /// destination becomes an `<host>:<port>` rule.
    pub fn from_records(capability: &str, records: &[ozma_capability::wire::LeaseGrant]) -> Self {
        use ozma_capability::manifest::LeaseKind;
        let mut g = Self {
            capability: capability.into(),
            ..Self::default()
        };
        for r in records {
            match r.kind {
                LeaseKind::Storage => {
                    if let Some(p) = &r.path {
                        g.storage.insert(r.id.clone(), PathBuf::from(p));
                    }
                }
                LeaseKind::Setting => {
                    if let Some(n) = &r.name {
                        g.settings.insert(r.id.clone(), n.clone());
                    }
                }
                LeaseKind::Port => {
                    // `<host>:0` is a port the core withholds (no port).
                    if let Some(a) = r.address.as_ref().filter(|a| !a.ends_with(":0")) {
                        g.ports.insert(r.id.clone(), a.clone());
                    }
                }
                LeaseKind::Network => {
                    let allow = r
                        .egress
                        .iter()
                        .flatten()
                        .flat_map(egress_rules)
                        .collect();
                    g.egress.insert(r.id.clone(), EgressGrant { profile: String::new(), allow });
                }
                _ => {}
            }
        }
        g
    }
}

/// The allow rules of one granted destination: `host:port`, or for an
/// ABI 1.2 range `cidr:port` per listed port (`cidr:*` for every port).
fn egress_rules(d: &ozma_capability::wire::EgressDestination) -> Vec<String> {
    use ozma_capability::manifest::PortSpec;
    match (&d.host, d.port, &d.cidr) {
        (Some(h), Some(p), _) => vec![format!("{h}:{p}")],
        (_, _, Some(c)) => d
            .ports
            .iter()
            .flatten()
            .flat_map(|p| match *p {
                PortSpec::Range(r) if r.from <= 1 && r.to >= 65535 => vec![format!("{c}:*")],
                PortSpec::Range(r) => (r.from..=r.to).map(|p| format!("{c}:{p}")).collect(),
                PortSpec::One(p) => vec![format!("{c}:{p}")],
            })
            .collect(),
        _ => Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn egress_rules() {
        let g = EgressGrant {
            profile: "grid-desks".into(),
            allow: vec!["192.0.2.0/24:7380".into(), "desk.example:*".into(), "2001:db8::1:7380".into()],
        };
        assert!(g.allows("192.0.2.10", 7380, &[]));
        assert!(!g.allows("192.0.2.10", 7381, &[]));
        assert!(!g.allows("198.51.100.1", 7380, &[]));
        assert!(g.allows("desk.example", 9, &[]));
        assert!(g.allows("name", 7380, &["192.0.2.77".parse().unwrap()]));
        assert!(g.allows("2001:db8::1", 7380, &[]));
        assert!(!EgressGrant::default().allows("192.0.2.10", 7380, &[]));
    }
}
