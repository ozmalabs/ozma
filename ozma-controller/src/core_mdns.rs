// SPDX-License-Identifier: AGPL-3.0-only
//! Core mDNS (plan node C8, decision DISC-MDNS-CORE): the integrated core
//! runs the host's mDNS endpoint ([`ozma_controller_mdns`]) when
//! `--core-mdns` (`OZMA_CONTROLLER_CORE_MDNS`) is on:
//!
//! * the `_ozma._udp` node feed goes straight into the registry
//!   ([`RegistryFeed`]: `NodeRegistry::upsert` with `registration_source`
//!   `mdns`); stale nodes are evicted by the registry's NODE-LIVENESS sweep
//!   (two requery intervals, `OZMA_MDNS_REQUERY_INTERVAL`), a goodbye
//!   removes the node if it is still an mDNS node;
//! * the controller's `_ozma-ctrl._tcp` announcement is signed with the
//!   controller identity from the C4 key store ([`KeySigner`], scoped
//!   domain `ozma-controller-identity-v1/core/mdns-controller-ad`) and
//!   withdrawn at shutdown;
//! * `mdns.browse` (proposed core minor 6) answers one-shot browses and,
//!   with `watch`, browses a type continuously for the calling generation;
//!   each change is published on [`TOPIC_MDNS_SERVICE_CHANGED`].
//!
//! The legacy capability gets `--core-mdns` too: its launcher replaces
//! main.py's `DiscoveryService` socket work with calls to the core
//! (`ozma_legacy_capability.py`, `CoreMdnsShim`), so one responder runs.
//!
//! Environment (all optional): `OZMA_CORE_MDNS_INTERFACES` (comma-separated
//! IPv4 addresses to join on; default every IPv4 address, as zeroconf
//! `InterfaceChoice.All`), `OZMA_CORE_MDNS_IPV6` (`1`: also IPv6 on every
//! interface, or a comma-separated list of interface names), `OZMA_CORE_MDNS_ADDRESS`
//! (comma-separated announced addresses; default legacy `_get_local_ip`),
//! `OZMA_API_PUBLIC_ORIGIN` (advertised `api_origin`, HTTPS origin only),
//! `OZMA_NODE_PORT` (7331), `OZMA_MDNS_REQUERY_INTERVAL` (15 s).

use std::collections::{BTreeMap, BTreeSet};
use std::net::{IpAddr, Ipv4Addr};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use async_trait::async_trait;
use ozma_capability::host::Host;
use ozma_capability::{Fault, FaultError};
use ozma_controller_core::nodes::{NodeRegistration, NodeRegistry};
use ozma_controller_keystore::signing::{CoreKey, SignDomain};
use ozma_controller_keystore::KeyStore;
use ozma_controller_mdns::announce::{self, AdSigner};
use ozma_controller_mdns::{AnnounceConfig, BindOptions, MdnsConfig, MdnsService, NodeFeed};
use serde_json::{json, Map, Value};
use tracing::{info, warn};

pub const TOPIC_MDNS_SERVICE_CHANGED: &str = "org.ozma.controller.core.mdns.service_changed";
/// Watched service types per capability generation.
pub const MAX_WATCHES: usize = 8;
const DEFAULT_BROWSE_MS: u64 = 3000;

/// Where the core's mDNS listens and what it announces.
#[derive(Debug, Clone)]
pub struct MdnsSettings {
    pub config: MdnsConfig,
}

fn env(name: &str) -> Option<String> {
    std::env::var(name).ok().map(|v| v.trim().to_string()).filter(|v| !v.is_empty())
}

/// `api_origin.parse_https_origin` (R-discovery `peers::parse_https_origin`):
/// an HTTPS origin without credentials, path, query or fragment.
pub fn parse_https_origin(value: &str) -> Option<String> {
    let text = value.trim();
    let (scheme, rest) = text.split_once("://")?;
    if !scheme.eq_ignore_ascii_case("https") {
        return None;
    }
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let (netloc, tail) = rest.split_at(end);
    if netloc.contains('@') || netloc.is_empty() {
        return None;
    }
    let (path, query_frag) = match tail.find(['?', '#']) {
        Some(i) => (&tail[..i], &tail[i..]),
        None => (tail, ""),
    };
    if query_frag.len() > 1 || (!path.is_empty() && path != "/") {
        return None;
    }
    let (host, port) = match netloc.strip_prefix('[') {
        Some(r) => {
            let close = r.find(']')?;
            (&r[..close], r[close + 1..].strip_prefix(':'))
        }
        None => match netloc.rsplit_once(':') {
            Some((h, p)) => (h, Some(p)),
            None => (netloc, None),
        },
    };
    if host.is_empty() {
        return None;
    }
    if let Some(p) = port {
        if !p.is_empty() && (!p.bytes().all(|b| b.is_ascii_digit()) || p.parse::<u32>().map_or(true, |n| n > 65535)) {
            return None;
        }
    }
    Some(text.trim_end_matches('/').to_string())
}

fn if_index(name: &str) -> anyhow::Result<u32> {
    let c = std::ffi::CString::new(name)?;
    // SAFETY: a NUL-terminated name; if_nametoindex only reads it.
    let i = unsafe { libc::if_nametoindex(c.as_ptr()) };
    if i == 0 {
        anyhow::bail!("OZMA_CORE_MDNS_IPV6: no interface {name}");
    }
    Ok(i)
}

impl MdnsSettings {
    /// From the environment; the API port is the edge's listen port.
    pub fn from_env(api_port: u16) -> anyhow::Result<Self> {
        let v4: Vec<Ipv4Addr> = match env("OZMA_CORE_MDNS_INTERFACES") {
            Some(list) => list
                .split(',')
                .map(|a| a.trim().parse().map_err(|e| anyhow::anyhow!("OZMA_CORE_MDNS_INTERFACES {a}: {e}")))
                .collect::<anyhow::Result<_>>()?,
            None => Vec::new(),
        };
        let v6 = match env("OZMA_CORE_MDNS_IPV6").as_deref() {
            None | Some("0" | "false" | "no" | "off") => None,
            Some("1" | "true" | "yes" | "on") => Some(Vec::new()),
            Some(names) => Some(names.split(',').map(|n| if_index(n.trim())).collect::<anyhow::Result<_>>()?),
        };
        let addresses: Vec<IpAddr> = match env("OZMA_CORE_MDNS_ADDRESS") {
            Some(list) => list
                .split(',')
                .map(|a| a.trim().parse().map_err(|e| anyhow::anyhow!("OZMA_CORE_MDNS_ADDRESS {a}: {e}")))
                .collect::<anyhow::Result<_>>()?,
            None => Vec::new(),
        };
        let api_origin = match env("OZMA_API_PUBLIC_ORIGIN") {
            Some(o) => parse_https_origin(&o).ok_or_else(|| {
                anyhow::anyhow!("OZMA_API_PUBLIC_ORIGIN must be an HTTPS origin without credentials, path, query, or fragment")
            })?,
            None => String::new(),
        };
        let requery = env("OZMA_MDNS_REQUERY_INTERVAL").and_then(|v| v.parse::<f64>().ok()).filter(|v| *v > 0.0).unwrap_or(15.0);
        let node_port = env("OZMA_NODE_PORT").and_then(|v| v.parse().ok()).unwrap_or(7331);
        Ok(Self {
            config: MdnsConfig {
                bind: BindOptions { v4: Some(v4), v6, port: ozma_controller_mdns::engine::PORT },
                requery_interval: Duration::from_secs_f64(requery),
                node_port,
                announce: Some(AnnounceConfig::new(api_port, api_origin, addresses)),
                ..Default::default()
            },
        })
    }
}

/// The node feed into the core registry.
pub struct RegistryFeed {
    pub registry: Arc<NodeRegistry>,
}

impl RegistryFeed {
    fn mdns_node(&self, id: &str) -> bool {
        self.registry.get(id).is_some_and(|n| n.source() == "mdns")
    }
}

#[async_trait]
impl NodeFeed for RegistryFeed {
    async fn upsert(&self, registration: Value) -> Result<(), String> {
        let mut reg = NodeRegistration::from_contract(&registration)?;
        reg.node.direct_registered = false;
        reg.node.registration_source = "mdns".into();
        let r = self.registry.clone();
        tokio::task::spawn_blocking(move || r.upsert(reg))
            .await
            .map_err(|e| e.to_string())?
            .map(|_| ())
            .map_err(|e| format!("registry: {} {}", e.status, e.body))
    }

    async fn remove(&self, node_id: &str) {
        // Only a node this feed's source still owns: a node that registered
        // directly since keeps its registration.
        if !self.mdns_node(node_id) {
            return;
        }
        let (r, id) = (self.registry.clone(), node_id.to_string());
        match tokio::task::spawn_blocking(move || r.remove(&id, false)).await {
            Ok(Ok(_)) => info!("Node offline (mDNS goodbye): {node_id}"),
            Ok(Err(e)) => warn!(status = e.status, "mDNS node removal of {node_id} not recorded"),
            Err(e) => warn!("mDNS node removal of {node_id}: {e}"),
        }
    }

    fn holds(&self, node_id: &str) -> bool {
        self.mdns_node(node_id)
    }
}

/// Signs the announcement with the controller identity (C4). The key store
/// re-reads `mesh_registry.json` when it changes, so a key main.py creates
/// on a first start, or a restored one, is picked up.
pub struct KeySigner {
    keys: Arc<KeyStore>,
}

impl KeySigner {
    pub fn new(keys: Arc<KeyStore>) -> Self {
        Self { keys }
    }

    /// The key store's domain for the announcement.
    pub fn domain(payload: &[u8]) -> SignDomain {
        SignDomain::Scoped {
            capability: announce::SIGN_CAPABILITY.into(),
            label: announce::SIGN_LABEL.into(),
            payload: payload.to_vec(),
        }
    }
}

impl AdSigner for KeySigner {
    fn public_key(&self) -> Option<[u8; 32]> {
        self.keys.public_key(CoreKey::ControllerIdentity)
    }

    fn sign(&self, public: &[u8; 32], payload: &[u8]) -> Result<[u8; 64], String> {
        let s = self.keys.sign(&Self::domain(payload)).map_err(|e| e.to_string())?;
        if s.key_id != announce::key_id(public) {
            return Err("the controller identity key changed".into());
        }
        Ok(s.signature)
    }
}

/// The running core mDNS.
pub struct CoreMdns {
    pub service: Arc<MdnsService>,
    host: Arc<OnceLock<Host>>,
    /// (capability, generation) → watched service types.
    watches: Mutex<BTreeMap<(String, u64), BTreeSet<String>>>,
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// A service type as the core keys it: lower case, with the trailing dot.
fn normalise(service_type: &str) -> String {
    let t = service_type.to_ascii_lowercase();
    if t.ends_with('.') {
        t
    } else {
        format!("{t}.")
    }
}

impl CoreMdns {
    /// Bind, announce and feed the registry; publish watched changes once
    /// the host exists.
    pub async fn start(
        settings: MdnsSettings,
        registry: Arc<NodeRegistry>,
        keys: Arc<KeyStore>,
        host: Arc<OnceLock<Host>>,
    ) -> anyhow::Result<Arc<Self>> {
        let signer = KeySigner::new(keys);
        if signer.public_key().is_none() {
            info!("core mDNS: no controller identity key yet; the announcement waits for it (main.py creates it on a first start)");
        }
        let signer: Option<Arc<dyn AdSigner>> = Some(Arc::new(signer));
        let feed: Arc<dyn NodeFeed> = Arc::new(RegistryFeed { registry });
        let service = MdnsService::start(settings.config.clone(), Some(feed), signer)
            .await
            .map_err(|e| anyhow::anyhow!("core mDNS on UDP {}: {e}", settings.config.bind.port))?;
        info!(
            v4 = ?service.engine().v4_interfaces(), v6 = ?service.engine().v6_interfaces(),
            instance = ?service.announcement().map(|a| a.instance),
            "core mDNS serving: node feed, signed controller announcement, mdns.browse"
        );
        let me = Arc::new(Self { service, host, watches: Mutex::new(BTreeMap::new()) });
        let mut rx = me.service.changes();
        let weak = Arc::downgrade(&me);
        tokio::spawn(async move {
            loop {
                let ch = match rx.recv().await {
                    Ok(c) => c,
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(n)) => {
                        warn!(lost = n, "mdns.service_changed: changes lost");
                        continue;
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => return,
                };
                let Some(me) = weak.upgrade() else { return };
                if let Some(h) = me.host.get() {
                    if let Err(e) = h.publish_core(TOPIC_MDNS_SERVICE_CHANGED, 1, ch.to_json()) {
                        warn!(%e, "mdns.service_changed not published");
                    }
                }
            }
        });
        Ok(me)
    }

    fn apply_watches(&self) {
        let all: BTreeSet<String> = lock(&self.watches).values().flatten().cloned().collect();
        self.service.set_watched(&all);
    }

    /// `mdns.browse`.
    pub async fn browse(&self, capability: &str, generation: u64, args: &Map<String, Value>) -> Result<Value, FaultError> {
        let stype = normalise(args.get("service_type").and_then(Value::as_str).unwrap_or_default());
        let window = Duration::from_millis(args.get("timeout_ms").and_then(Value::as_u64).unwrap_or(DEFAULT_BROWSE_MS));
        let watching = if args.get("watch").and_then(Value::as_bool) == Some(true) {
            let mut w = lock(&self.watches);
            let mine = w.entry((capability.to_string(), generation)).or_default();
            if !mine.contains(&stype) && mine.len() >= MAX_WATCHES {
                return Err(FaultError::new(Fault::ResourceExhausted, format!("at most {MAX_WATCHES} watched service types per generation")));
            }
            mine.insert(stype.clone());
            let list = mine.iter().cloned().collect::<Vec<_>>();
            drop(w);
            self.apply_watches();
            Some(list)
        } else {
            None
        };
        let services: Vec<Value> = self
            .service
            .browse(&stype, window)
            .await
            .iter()
            .map(|r| Value::Object(ozma_controller_mdns::service_json(r)))
            .collect();
        let mut out = json!({"services": services});
        if let Some(w) = watching {
            out["watching"] = json!(w);
        }
        Ok(out)
    }

    /// Drop the watches of generations that stopped serving.
    pub fn sweep(&self) {
        let Some(host) = self.host.get() else { return };
        let changed = {
            let mut w = lock(&self.watches);
            let before = w.len();
            w.retain(|(c, g), _| host.serving_manifest(c, *g).is_some());
            w.len() != before
        };
        if changed {
            self.apply_watches();
        }
    }

    /// Withdraw the announcement (goodbyes) and close the endpoint.
    pub async fn stop(&self) {
        self.service.stop().await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn origins_as_api_origin_py() {
        assert_eq!(parse_https_origin("https://peer-b.example:8443/").as_deref(), Some("https://peer-b.example:8443"));
        assert_eq!(parse_https_origin(" HTTPS://x.example ").as_deref(), Some("HTTPS://x.example"));
        assert_eq!(parse_https_origin("http://not-tls.example"), None);
        assert_eq!(parse_https_origin("https://u:p@x.example"), None);
        assert_eq!(parse_https_origin("https://x.example/path"), None);
        assert_eq!(parse_https_origin("https://x.example?q=1"), None);
        assert_eq!(parse_https_origin("https://x.example:99999"), None);
        assert_eq!(parse_https_origin("https://:443"), None);
        assert_eq!(parse_https_origin("https://[::1]:8443").as_deref(), Some("https://[::1]:8443"));
    }

    #[test]
    fn service_types_are_normalised() {
        assert_eq!(normalise("_Ozma-Ctrl._tcp.local"), "_ozma-ctrl._tcp.local.");
        assert_eq!(normalise("_ozma._udp.local."), "_ozma._udp.local.");
    }
}
