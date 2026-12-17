// SPDX-License-Identifier: AGPL-3.0-only
//! Core mDNS (plan node C8, decision DISC-MDNS-CORE), moved from
//! R-discovery's `mdns` module (`ozma-discovery/src/mdns/`, branch
//! `controller-migration/r-discovery` at `a4f028cb7`).
//!
//! One [`MdnsService`] per host owns the UDP 5353 endpoint
//! ([`engine::Engine`]: IPv4, optionally IPv6) and its record cache
//! ([`cache::Cache`]), and runs:
//!
//! * the node feed: browse `_ozma._udp`, resolve each instance, hand the
//!   `nodeRegistration` legacy `DiscoveryService._resolve_and_add` builds
//!   ([`nodes::registration`]) to a [`NodeFeed`] (the core's registry, source
//!   `mdns`), remove it on a goodbye, and every requery interval re-resolve
//!   the nodes it registered that the registry still holds (legacy
//!   `_requery_all`; stale eviction is the registry's, NODE-LIVENESS);
//! * the controller announcement on `_ozma-ctrl._tcp`, signed with the
//!   controller identity through an [`announce::AdSigner`];
//! * one-shot browses ([`MdnsService::browse`], `mdns.browse`) and
//!   continuous ones ([`MdnsService::set_watched`], whose changes come out
//!   of [`MdnsService::changes`] for `mdns.service_changed`).
//!
//! Peer verification, the peer table and the `peer.*` topics are not here:
//! they stay in the discovery capability, on top of the browse interface.
//! The core's own announcements are left out of every browse answer and
//! change.

pub mod announce;
pub mod cache;
pub mod dns;
pub mod engine;
pub mod nodes;

use std::collections::{BTreeSet, HashMap};
use std::net::{IpAddr, Ipv4Addr};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use serde_json::{json, Map, Value};
use tokio::sync::broadcast;
use tokio::task::JoinHandle;

pub use announce::{AdSigner, Announcement};
pub use cache::{BrowseEvent, Resolved};
pub use engine::{BindOptions, Engine, Service};

pub const NODE_SERVICE_TYPE: &str = "_ozma._udp.local.";
/// `AsyncServiceInfo.async_request(timeout=3000)`.
pub const RESOLVE_TIMEOUT: Duration = Duration::from_secs(3);
/// At most this many services in one browse answer.
pub const MAX_BROWSE_SERVICES: usize = 256;

/// Where the node feed puts nodes (the core's registry).
#[async_trait]
pub trait NodeFeed: Send + Sync {
    /// Register or refresh a node (`nodeRegistration`, source `mdns`).
    async fn upsert(&self, registration: Value) -> Result<(), String>;
    /// The node's announcement went away; remove it if this feed registered it.
    async fn remove(&self, node_id: &str);
    /// Whether the registry still holds the node as an mDNS node.
    fn holds(&self, node_id: &str) -> bool;
}

/// What the controller announces, besides the identity key.
#[derive(Debug, Clone)]
pub struct AnnounceConfig {
    pub api_port: u16,
    /// `OZMA_API_PUBLIC_ORIGIN`, validated (empty: not advertised).
    pub api_origin: String,
    /// The A/AAAA addresses; empty: legacy `_get_local_ip`.
    pub addresses: Vec<IpAddr>,
    /// How long to wait for the controller identity key before announcing
    /// legacy's unsigned fallback (`ozma-controller`). On a first start
    /// main.py creates the key (`pairing.MeshCA`) after the core started.
    pub key_wait: Duration,
}

impl AnnounceConfig {
    pub fn new(api_port: u16, api_origin: String, addresses: Vec<IpAddr>) -> Self {
        Self { api_port, api_origin, addresses, key_wait: KEY_WAIT }
    }
}

/// [`AnnounceConfig::key_wait`] by default.
pub const KEY_WAIT: Duration = Duration::from_secs(120);
/// How often the announcement checks the identity key (first start, rotation).
pub const KEY_POLL: Duration = Duration::from_secs(2);

/// Configuration.
#[derive(Debug, Clone)]
pub struct MdnsConfig {
    pub bind: BindOptions,
    /// `Config.mdns_service_type`.
    pub node_service_type: String,
    /// `Config.mdns_requery_interval` (15 s).
    pub requery_interval: Duration,
    /// `Config.node_port`, for node announcements with port 0.
    pub node_port: u16,
    pub resolve_timeout: Duration,
    /// Announce this controller.
    pub announce: Option<AnnounceConfig>,
}

impl Default for MdnsConfig {
    fn default() -> Self {
        Self {
            bind: BindOptions::default(),
            node_service_type: NODE_SERVICE_TYPE.into(),
            requery_interval: Duration::from_secs(15),
            node_port: 7331,
            resolve_timeout: RESOLVE_TIMEOUT,
            announce: None,
        }
    }
}

/// `mdns.service_changed`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Change {
    Added,
    Updated,
    Removed,
}

impl Change {
    pub fn as_str(&self) -> &'static str {
        match self {
            Change::Added => "added",
            Change::Updated => "updated",
            Change::Removed => "removed",
        }
    }
}

/// One change of a continuously browsed service type.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServiceChange {
    pub service_type: String,
    pub instance: String,
    pub change: Change,
    /// The resolved service (added, updated; absent when it did not resolve).
    pub service: Option<Resolved>,
}

impl ServiceChange {
    /// The `mdns.service_changed` payload.
    pub fn to_json(&self) -> Map<String, Value> {
        let mut m = Map::new();
        m.insert("service_type".into(), json!(self.service_type));
        m.insert("instance".into(), json!(self.instance));
        m.insert("change".into(), json!(self.change.as_str()));
        if let Some(s) = &self.service {
            m.insert("service".into(), Value::Object(service_json(s)));
        }
        m
    }
}

/// A resolved service as `mdns.browse` and `mdns.service_changed` give it:
/// `{instance, host, port, addresses, txt}`; `txt` maps each key to its
/// value (UTF-8, invalid sequences replaced) or `null` for a key without
/// `=`, the first occurrence of a key winning (zeroconf `properties`).
pub fn service_json(r: &Resolved) -> Map<String, Value> {
    let mut txt = Map::new();
    for (k, v) in dns::txt_properties(&r.txt) {
        let k = String::from_utf8_lossy(&k).into_owned();
        if txt.contains_key(&k) {
            continue;
        }
        txt.insert(k, v.map(|v| json!(String::from_utf8_lossy(&v))).unwrap_or(Value::Null));
    }
    let mut m = Map::new();
    m.insert("instance".into(), json!(r.instance));
    m.insert("host".into(), json!(r.target));
    m.insert("port".into(), json!(r.port));
    m.insert("addresses".into(), json!(r.addresses.iter().map(IpAddr::to_string).collect::<Vec<_>>()));
    m.insert("txt".into(), Value::Object(txt));
    m
}

/// `_get_local_ip`: the source address towards 8.8.8.8 (no packet is
/// sent), else 127.0.0.1.
pub fn local_ip() -> Ipv4Addr {
    let probe = || -> std::io::Result<Ipv4Addr> {
        let s = std::net::UdpSocket::bind("0.0.0.0:0")?;
        s.connect("8.8.8.8:80")?;
        match s.local_addr()?.ip() {
            IpAddr::V4(a) => Ok(a),
            IpAddr::V6(_) => Err(std::io::ErrorKind::Other.into()),
        }
    };
    probe().unwrap_or(Ipv4Addr::LOCALHOST)
}

/// What the announcement loop has announced: `Some(Some(key))` signed,
/// `Some(None)` the unsigned fallback.
struct AnnounceState {
    started: std::time::Instant,
    announced: Option<Option<[u8; 32]>>,
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn unix_now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

/// The running service.
pub struct MdnsService {
    engine: Arc<Engine>,
    config: MdnsConfig,
    announcement: Mutex<Option<Service>>,
    changes: broadcast::Sender<ServiceChange>,
    watched: Mutex<HashMap<String, JoinHandle<()>>>,
    tasks: Mutex<Vec<JoinHandle<()>>>,
}

impl MdnsService {
    /// Bind, announce (when configured) and start the node feed (when a
    /// feed is given).
    pub async fn start(config: MdnsConfig, feed: Option<Arc<dyn NodeFeed>>, signer: Option<Arc<dyn AdSigner>>) -> std::io::Result<Arc<Self>> {
        let engine = Engine::bind(&config.bind)?;
        let (changes, _) = broadcast::channel(256);
        let svc = Arc::new(Self {
            engine: engine.clone(),
            config,
            announcement: Mutex::new(None),
            changes,
            watched: Mutex::new(HashMap::new()),
            tasks: Mutex::new(Vec::new()),
        });
        let mut tasks = engine.spawn();
        if let Some(a) = svc.config.announce.clone() {
            let mut state = AnnounceState { started: std::time::Instant::now(), announced: None };
            svc.announce_step(&a, signer.as_deref(), &mut state).await;
            let me = svc.clone();
            tasks.push(tokio::spawn(async move {
                loop {
                    tokio::time::sleep(KEY_POLL).await;
                    me.announce_step(&a, signer.as_deref(), &mut state).await;
                }
            }));
        }
        if let Some(feed) = feed {
            tasks.push(tokio::spawn(node_feed(svc.clone(), feed)));
        }
        lock(&svc.tasks).extend(tasks);
        Ok(svc)
    }

    pub fn engine(&self) -> &Arc<Engine> {
        &self.engine
    }

    /// Announce for the identity key the signer has now: signed under the
    /// key's legacy ID; nothing while the key is missing within `key_wait`;
    /// legacy's unsigned `ozma-controller` after that (or without a signer).
    /// A changed key replaces the announcement (goodbye for the old name).
    async fn announce_step(&self, a: &AnnounceConfig, signer: Option<&dyn AdSigner>, st: &mut AnnounceState) {
        let key = signer.and_then(AdSigner::public_key);
        let want = match key {
            Some(k) => Some(k),
            None if signer.is_some() && st.started.elapsed() < a.key_wait => return,
            None => None,
        };
        if st.announced == Some(want) {
            return;
        }
        let controller_id = match &want {
            Some(k) => announce::legacy_controller_id(k),
            None => announce::FALLBACK_ID.to_string(),
        };
        let addresses = if a.addresses.is_empty() { vec![IpAddr::V4(local_ip())] } else { a.addresses.clone() };
        let ann = Announcement { controller_id, api_port: a.api_port, api_origin: a.api_origin.clone(), addresses };
        let service = match want {
            Some(_) => match ann.service(signer, unix_now()) {
                Ok(s) => s,
                Err(e) => {
                    tracing::warn!("mDNS: signing the controller announcement failed ({e}); retrying");
                    return;
                }
            },
            None => {
                tracing::warn!("mDNS: no controller identity key; announcing legacy's unsigned {}", announce::FALLBACK_ID);
                ann.service(None, 0).expect("unsigned")
            }
        };
        let previous = lock(&self.announcement).replace(service.clone());
        if let Some(p) = previous.filter(|p| dns::key(&p.instance) != dns::key(&service.instance)) {
            self.engine.unregister(&p.instance).await;
        }
        self.engine.register(service, 3).await;
        st.announced = Some(want);
        tracing::info!("Controller advertised as {}", ann.instance());
    }

    /// This controller's announcement, if any.
    pub fn announcement(&self) -> Option<Service> {
        lock(&self.announcement).clone()
    }

    fn own(&self, instance: &str) -> bool {
        let k = dns::key(instance);
        self.engine.services().iter().any(|s| dns::key(&s.instance) == k)
    }

    /// One-shot browse with resolution: browse `service_type` for `window`,
    /// resolve every instance seen (each within [`MdnsConfig::resolve_timeout`]
    /// after it was seen), leave out this controller's own and what did not
    /// resolve to an address. Ends at most `window` + resolve timeout after
    /// the call.
    pub async fn browse(&self, service_type: &str, window: Duration) -> Vec<Resolved> {
        let mut rx = self.engine.browse(service_type);
        let deadline = tokio::time::Instant::now() + window;
        let mut tasks = Vec::new();
        let mut seen = BTreeSet::new();
        loop {
            let ev = tokio::select! {
                ev = rx.recv() => ev,
                () = tokio::time::sleep_until(deadline) => break,
            };
            let Some(ev) = ev else { break };
            let BrowseEvent::Added(instance) = ev else { continue };
            if self.own(&instance) || !seen.insert(dns::key(&instance)) || tasks.len() >= MAX_BROWSE_SERVICES {
                continue;
            }
            let engine = self.engine.clone();
            let t = self.config.resolve_timeout;
            tasks.push(tokio::spawn(async move { engine.resolve(&instance, t).await }));
        }
        drop(rx);
        let mut out = Vec::new();
        for t in tasks {
            if let Ok(Some(r)) = t.await {
                if !r.addresses.is_empty() {
                    out.push(r);
                }
            }
        }
        out
    }

    /// The service types browsed continuously; each change is sent on
    /// [`Self::changes`]. Types not in `types` stop being browsed.
    pub fn set_watched(self: &Arc<Self>, types: &BTreeSet<String>) {
        let mut w = lock(&self.watched);
        w.retain(|t, task| {
            let keep = types.contains(t);
            if !keep {
                task.abort();
            }
            keep
        });
        for t in types {
            if !w.contains_key(t) {
                w.insert(t.clone(), tokio::spawn(watch(self.clone(), t.clone())));
            }
        }
    }

    pub fn watched(&self) -> BTreeSet<String> {
        lock(&self.watched).keys().cloned().collect()
    }

    /// Changes of the watched service types.
    pub fn changes(&self) -> broadcast::Receiver<ServiceChange> {
        self.changes.subscribe()
    }

    /// Withdraw the announcement (goodbyes) and stop.
    pub async fn stop(&self) {
        for (_, t) in lock(&self.watched).drain() {
            t.abort();
        }
        let tasks: Vec<JoinHandle<()>> = lock(&self.tasks).drain(..).collect();
        for t in &tasks {
            t.abort();
        }
        let ann = lock(&self.announcement).take();
        if let Some(a) = ann {
            // The engine's sockets are still open (the receive tasks are
            // gone, sending does not need them).
            self.engine.unregister(&a.instance).await;
        }
    }
}

async fn watch(svc: Arc<MdnsService>, service_type: String) {
    let mut rx = svc.engine.browse(&service_type);
    while let Some(ev) = rx.recv().await {
        if svc.own(ev.instance()) {
            continue;
        }
        let (instance, change) = match ev {
            BrowseEvent::Added(i) => (i, Change::Added),
            BrowseEvent::Updated(i) => (i, Change::Updated),
            BrowseEvent::Removed(i) => (i, Change::Removed),
        };
        if change == Change::Removed {
            let _ = svc.changes.send(ServiceChange { service_type: service_type.clone(), instance, change, service: None });
            continue;
        }
        let (svc2, stype) = (svc.clone(), service_type.clone());
        tokio::spawn(async move {
            let r = svc2.engine.resolve(&instance, svc2.config.resolve_timeout).await.filter(|r| !r.addresses.is_empty());
            let _ = svc2.changes.send(ServiceChange { service_type: stype, instance, change, service: r });
        });
    }
}

/// The `_ozma._udp` node feed.
async fn node_feed(svc: Arc<MdnsService>, feed: Arc<dyn NodeFeed>) {
    let stype = svc.config.node_service_type.clone();
    let mut rx = svc.engine.browse(&stype);
    tracing::info!("mDNS browser started for {stype}");
    // Instances this feed registered.
    let registered: Arc<Mutex<BTreeSet<String>>> = Arc::default();
    let interval = svc.config.requery_interval;
    let mut tick = tokio::time::interval_at(tokio::time::Instant::now() + interval, interval);
    loop {
        tokio::select! {
            ev = rx.recv() => {
                let Some(ev) = ev else { return };
                match ev {
                    BrowseEvent::Added(i) | BrowseEvent::Updated(i) => {
                        let (svc, feed, reg) = (svc.clone(), feed.clone(), registered.clone());
                        tokio::spawn(async move { resolve_and_add(&svc, feed.as_ref(), &reg, &i).await; });
                    }
                    BrowseEvent::Removed(i) => {
                        lock(&registered).remove(&i);
                        feed.remove(&i).await;
                    }
                }
            }
            _ = tick.tick() => {
                // _requery_all, for the nodes this feed registered and the
                // registry still holds (eviction is the registry's). Each
                // node on its own: one that no longer resolves (up to the
                // resolve timeout) must not delay the others' refresh past
                // the stale window.
                let snapshot: Vec<String> = lock(&registered).iter().cloned().collect();
                for i in snapshot {
                    if feed.holds(&i) {
                        let (svc, feed, reg) = (svc.clone(), feed.clone(), registered.clone());
                        tokio::spawn(async move { resolve_and_add(&svc, feed.as_ref(), &reg, &i).await; });
                    } else {
                        lock(&registered).remove(&i);
                    }
                }
            }
        }
    }
}

async fn resolve_and_add(svc: &MdnsService, feed: &dyn NodeFeed, registered: &Mutex<BTreeSet<String>>, instance: &str) {
    let Some(r) = svc.engine.resolve(instance, svc.config.resolve_timeout).await else {
        tracing::warn!("Could not resolve address for {instance}");
        return;
    };
    let Ok(reg) = nodes::registration(&r, svc.config.node_port) else { return };
    match feed.upsert(reg).await {
        Ok(()) => {
            lock(registered).insert(instance.to_string());
            tracing::info!("Node online: {instance} @ {}:{}", r.addresses[0], r.port);
        }
        Err(e) => tracing::warn!("node upsert {instance}: {e}"),
    }
}
