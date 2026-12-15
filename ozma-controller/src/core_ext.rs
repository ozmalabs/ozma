// SPDX-License-Identifier: AGPL-3.0-only
//! Core extension points and resource ownership (C7).
//!
//! **Extension points** (`extensions.register`, contract *Extension
//! points*). A registration names a point and a method of the caller's own
//! provided contract; it belongs to the caller's generation and is dropped
//! when that generation stops serving ([`Extensions::sweep`], also checked
//! on every use). The core calls it with [`Host::call_provided`], bounded
//! by the registration's `timeout_ms` (default 2000, at most 5000), and a
//! fault, timeout or malformed answer never fails the core's own
//! operation:
//!
//! * `node.registration.response` (any number): merged into the
//!   registration answer under the allowed keys
//!   ([`ExtensionContributor`], wired into `POST /api/v1/nodes/register`);
//! * `status.section` (one per capability, a later one replaces it):
//!   [`Extensions::status_sections`];
//! * `session.node_trust`, `sharing.peers` and `edge.host_route`: a single
//!   contributor each (a second capability is `conflict`);
//!   [`Extensions::node_trust`], [`Extensions::peers`] (cached 5 s),
//!   [`Extensions::host_claims`] (asked at registration and filtered by
//!   local policy `host_routes`).
//!
//! `auth.browser_session` was removed at minor 5 (IDS-SESSION-OWNER); the
//! request schema refuses it (`invalid_request`).
//!
//! **Resource ownership** (RES-10): `resources.set_owner`,
//! `resources.clear_owner` and `resources.get_owner`. The caller becomes a
//! resource's provider; only it may change or clear the entry (`conflict`
//! otherwise). Entries go when the provider stops serving. Each change
//! publishes `resource.owner_changed`.

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use ozma_capability::host::Host;
use ozma_capability::{Fault, FaultError};
use ozma_controller_core::nodes::{RegistrationContext, RegistrationContributor};
use serde_json::{json, Map, Value};
use tracing::{info, warn};

pub const TOPIC_RESOURCE_OWNER_CHANGED: &str = "org.ozma.controller.core.resource.owner_changed";
pub const DEFAULT_TIMEOUT_MS: u64 = 2000;
/// Largest registration `timeout_ms` (contract schema).
pub const MAX_TIMEOUT_MS: u64 = 5000;
const PEERS_CACHE: Duration = Duration::from_secs(5);

pub const POINT_REGISTRATION: &str = "node.registration.response";
pub const POINT_STATUS: &str = "status.section";
pub const POINT_NODE_TRUST: &str = "session.node_trust";
pub const POINT_PEERS: &str = "sharing.peers";
pub const POINT_HOST_ROUTE: &str = "edge.host_route";

/// Points with one contributor.
const SINGLE: [&str; 3] = [POINT_NODE_TRUST, POINT_PEERS, POINT_HOST_ROUTE];

#[derive(Debug, Clone)]
pub struct Registration {
    pub id: String,
    pub point: String,
    pub capability: String,
    pub generation: u64,
    /// The provided contract the method belongs to.
    pub contract: String,
    pub major: u32,
    pub method: String,
    pub timeout_ms: u64,
}

/// One `edge.host_route` claim, kept after the policy check.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostClaim {
    pub capability: String,
    /// An exact name or `*.suffix`.
    pub host: String,
    /// A `port` lease ID of the contributor.
    pub listener: String,
    pub mode: String,
    pub require_session: bool,
}

impl HostClaim {
    pub fn matches(&self, host: &str) -> bool {
        match self.host.strip_prefix("*.") {
            Some(suffix) => host.len() > suffix.len() + 1 && host.ends_with(&format!(".{suffix}")),
            None => self.host == host,
        }
    }
}

#[derive(Default)]
struct State {
    registrations: BTreeMap<String, Registration>,
    claims: Vec<HostClaim>,
    peers: Option<(Instant, Vec<Value>)>,
}

/// The registered extensions.
pub struct Extensions {
    host: Arc<OnceLock<Host>>,
    state: Mutex<State>,
    /// Local policy `host_routes`: capability → allowed names or
    /// `*.suffix` patterns (core-local configuration).
    host_policy: BTreeMap<String, Vec<String>>,
    /// Names of the controller itself, never claimable.
    controller_names: Vec<String>,
}

fn random_id(prefix: &str) -> String {
    let mut raw = [0u8; 12];
    getrandom::getrandom(&mut raw).expect("OS random source");
    let hex: String = raw.iter().map(|b| format!("{b:02x}")).collect();
    format!("{prefix}-{hex}")
}

/// Whether `claim` (exact or `*.suffix`) is within `allowed`.
fn policy_allows(allowed: &[String], claim: &str) -> bool {
    allowed.iter().any(|a| {
        if a == claim {
            return true;
        }
        match (a.strip_prefix("*."), claim.strip_prefix("*.")) {
            (Some(sa), Some(sc)) => sc == sa || sc.ends_with(&format!(".{sa}")),
            (Some(sa), None) => claim.ends_with(&format!(".{sa}")),
            _ => false,
        }
    })
}

impl Extensions {
    pub fn new(host: Arc<OnceLock<Host>>, host_policy: BTreeMap<String, Vec<String>>, controller_names: Vec<String>) -> Arc<Self> {
        Arc::new(Self {
            host,
            state: Mutex::new(State::default()),
            host_policy,
            controller_names: controller_names.into_iter().map(|n| n.to_ascii_lowercase()).collect(),
        })
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn serving(&self, capability: &str, generation: u64) -> bool {
        self.host.get().is_some_and(|h| h.serving_manifest(capability, generation).is_some())
    }

    /// Drop registrations (and host claims) of generations that no longer
    /// serve. Returns how many went.
    pub fn sweep(&self) -> usize {
        let Some(host) = self.host.get() else { return 0 };
        let mut st = self.lock();
        let before = st.registrations.len();
        st.registrations.retain(|_, r| host.serving_manifest(&r.capability, r.generation).is_some());
        let live: Vec<String> = st.registrations.values().filter(|r| r.point == POINT_HOST_ROUTE).map(|r| r.capability.clone()).collect();
        st.claims.retain(|c| live.contains(&c.capability));
        before - st.registrations.len()
    }

    /// `extensions.register`.
    pub async fn register(&self, capability: &str, generation: u64, args: &Map<String, Value>) -> Result<Value, FaultError> {
        let point = args.get("point").and_then(Value::as_str).unwrap_or_default().to_string();
        let method = args.get("method").and_then(Value::as_str).unwrap_or_default().to_string();
        let timeout_ms = args.get("timeout_ms").and_then(Value::as_u64).unwrap_or(DEFAULT_TIMEOUT_MS);
        let host = self.host.get().ok_or_else(|| FaultError::new(Fault::Unavailable, "core starting"))?;
        let manifest = host
            .serving_manifest(capability, generation)
            .ok_or_else(|| FaultError::new(Fault::Denied, "the calling generation is not serving"))?;
        // The caller's own contract: the one named after it, else its first.
        let own = format!("org.ozma.controller.{capability}");
        let provided = manifest
            .provides
            .iter()
            .find(|p| p.contract == own)
            .or_else(|| manifest.provides.first())
            .ok_or_else(|| FaultError::new(Fault::InvalidRequest, format!("{capability} provides no contract to call back")))?;
        self.sweep();
        let reg = Registration {
            id: random_id("ext"),
            point: point.clone(),
            capability: capability.to_string(),
            generation,
            contract: provided.contract.clone(),
            major: provided.major,
            method,
            timeout_ms,
        };
        {
            let mut st = self.lock();
            if SINGLE.contains(&point.as_str())
                && st.registrations.values().any(|r| r.point == point && r.capability != capability)
            {
                return Err(FaultError::new(Fault::Conflict, format!("{point} has another contributor")));
            }
            // One registration per capability and point; a later one replaces it.
            st.registrations.retain(|_, r| !(r.point == point && r.capability == capability));
            st.registrations.insert(reg.id.clone(), reg.clone());
        }
        info!(target: "ozma_controller::audit", capability, generation, point = %point, method = %reg.method, "extension registered");
        if point == POINT_HOST_ROUTE {
            let claims = self.ask_claims(&reg, &manifest).await;
            let mut st = self.lock();
            st.claims.retain(|c| c.capability != capability);
            st.claims.extend(claims);
        }
        Ok(json!({"registration_id": reg.id}))
    }

    /// `extensions.unregister`: the caller's own registrations only.
    pub fn unregister(&self, capability: &str, args: &Map<String, Value>) -> Result<Value, FaultError> {
        let id = args.get("registration_id").and_then(Value::as_str).unwrap_or_default();
        let mut st = self.lock();
        match st.registrations.get(id) {
            Some(r) if r.capability == capability => {
                let point = r.point.clone();
                st.registrations.remove(id);
                if point == POINT_HOST_ROUTE {
                    st.claims.retain(|c| c.capability != capability);
                }
                if point == POINT_PEERS {
                    st.peers = None;
                }
                Ok(json!({}))
            }
            _ => Err(FaultError::new(Fault::NotFound, "no such registration of the caller")),
        }
    }

    fn of(&self, point: &str) -> Vec<Registration> {
        let st = self.lock();
        let mut v: Vec<Registration> = st
            .registrations
            .values()
            .filter(|r| r.point == point && self.serving(&r.capability, r.generation))
            .cloned()
            .collect();
        v.sort_by(|a, b| a.capability.cmp(&b.capability));
        v
    }

    /// Call one registration; an object answer or the fault's name, with
    /// the contributor's ABI 1.3 fault code after a `:` when it sent one
    /// (`denied:mesh.not_enrolled`), for the log.
    pub async fn call(&self, r: &Registration, args: Map<String, Value>) -> Result<Map<String, Value>, String> {
        let host = self.host.get().ok_or("core starting")?;
        let call = ozma_capability::host::ProvidedCall {
            capability: &r.capability,
            generation: r.generation,
            contract: &r.contract,
            major: r.major,
            method: &r.method,
            args,
            timeout_ms: r.timeout_ms,
        };
        match host.call_provided(call).await {
            Ok(Value::Object(m)) => Ok(m),
            Ok(_) => Err("not_an_object".into()),
            Err(e) => {
                let name = ozma_capability::fault::fault_name(e.fault);
                Err(match e.code {
                    Some(code) => format!("{name}:{code}"),
                    None => name.to_string(),
                })
            }
        }
    }

    /// `status.section`: each serving contributor's section under its
    /// capability ID, `{"available": false}` for a failed one.
    pub async fn status_sections(&self) -> Map<String, Value> {
        let regs = self.of(POINT_STATUS);
        let calls = regs.iter().map(|r| async move { (r.capability.clone(), self.call(r, Map::new()).await) });
        let mut out = Map::new();
        for (cap, r) in futures_util::future::join_all(calls).await {
            out.insert(
                cap.clone(),
                match r {
                    Ok(m) => Value::Object(m),
                    Err(code) => {
                        warn!(capability = %cap, %code, "status section unavailable");
                        json!({"available": false})
                    }
                },
            );
        }
        out
    }

    /// `session.node_trust`: the contributor's verdict, `None` (not
    /// trusted) on no contributor, a fault or a timeout.
    pub async fn node_trust(&self, node_id: &str) -> Option<Map<String, Value>> {
        let r = self.of(POINT_NODE_TRUST).into_iter().next()?;
        let mut args = Map::new();
        args.insert("node_id".into(), json!(node_id));
        let v = self.call(&r, args).await.ok()?;
        v.get("trusted").and_then(Value::as_bool).filter(|t| *t)?;
        Some(v)
    }

    /// `sharing.peers`: cached for at most 5 s; none on failure.
    pub async fn peers(&self) -> Vec<Value> {
        if let Some((at, p)) = &self.lock().peers {
            if at.elapsed() < PEERS_CACHE {
                return p.clone();
            }
        }
        let Some(r) = self.of(POINT_PEERS).into_iter().next() else { return Vec::new() };
        let peers = match self.call(&r, Map::new()).await {
            Ok(m) => m.get("peers").and_then(Value::as_array).cloned().unwrap_or_default(),
            Err(code) => {
                warn!(%code, "sharing.peers failed; no peers");
                Vec::new()
            }
        };
        self.lock().peers = Some((Instant::now(), peers.clone()));
        peers
    }

    /// Forget the cached peer list (mesh-connect `peer.linked`/`unlinked`).
    pub fn invalidate_peers(&self) {
        self.lock().peers = None;
    }

    /// The current `edge.host_route` claims.
    pub fn host_claims(&self) -> Vec<HostClaim> {
        self.lock().claims.clone()
    }

    /// The claim for a request's Host (lowercased, port removed).
    pub fn claim_for(&self, host: &str) -> Option<HostClaim> {
        let host = host.rsplit_once(':').map_or(host, |(h, p)| if p.bytes().all(|b| b.is_ascii_digit()) { h } else { host });
        let host = host.to_ascii_lowercase();
        self.lock().claims.iter().find(|c| c.matches(&host)).cloned()
    }

    async fn ask_claims(&self, r: &Registration, manifest: &ozma_capability::manifest::Manifest) -> Vec<HostClaim> {
        let answer = match self.call(r, Map::new()).await {
            Ok(m) => m,
            Err(code) => {
                warn!(capability = %r.capability, %code, "edge.host_route claims not answered; no claims");
                return Vec::new();
            }
        };
        let allowed = self.host_policy.get(&r.capability).cloned().unwrap_or_default();
        let ports: Vec<&str> = manifest
            .resources
            .iter()
            .filter(|l| l.kind == ozma_capability::manifest::LeaseKind::Port)
            .map(|l| l.id.as_str())
            .collect();
        let mut out = Vec::new();
        for c in answer.get("routes").and_then(Value::as_array).into_iter().flatten() {
            let host = c.get("host").and_then(Value::as_str).unwrap_or_default().to_ascii_lowercase();
            let listener = c.get("listener").and_then(Value::as_str).unwrap_or_default().to_string();
            let mode = c.get("mode").and_then(Value::as_str).unwrap_or_default().to_string();
            let ok = !host.is_empty()
                && policy_allows(&allowed, &host)
                && !self.controller_names.iter().any(|n| HostClaim { capability: String::new(), host: host.clone(), listener: String::new(), mode: String::new(), require_session: false }.matches(n) || *n == host)
                && ports.contains(&listener.as_str())
                && matches!(mode.as_str(), "redirect" | "forward");
            if !ok {
                warn!(capability = %r.capability, %host, %listener, "edge.host_route claim refused by local policy");
                continue;
            }
            out.push(HostClaim {
                capability: r.capability.clone(),
                host,
                listener,
                mode,
                require_session: c.get("require_session").and_then(Value::as_bool).unwrap_or(false),
            });
        }
        out
    }
}

/// `node.registration.response` contributions for the registration route.
pub struct ExtensionContributor(pub Arc<Extensions>);

#[async_trait]
impl RegistrationContributor for ExtensionContributor {
    fn name(&self) -> &str {
        "extensions"
    }

    async fn contribute(&self, ctx: &RegistrationContext) -> Result<Map<String, Value>, String> {
        let mut args = Map::new();
        args.insert("node_id".into(), json!(ctx.node_id));
        args.insert("mesh_node_id".into(), json!(ctx.mesh_node_id));
        if let Some(c) = &ctx.mesh_ca_csr {
            args.insert("mesh_ca_csr".into(), json!(c));
        }
        if let Some(t) = &ctx.mesh_enrollment_token {
            args.insert("mesh_enrollment_token".into(), json!(t));
        }
        let regs = self.0.of(POINT_REGISTRATION);
        let calls = regs.iter().map(|r| self.0.call(r, args.clone()));
        let mut merged = Map::new();
        for (r, out) in regs.iter().zip(futures_util::future::join_all(calls).await) {
            match out {
                Ok(m) => merged.extend(m),
                Err(code) => warn!(capability = %r.capability, %code, "registration contribution dropped"),
            }
        }
        Ok(merged)
    }
}

// ── Resource ownership (RES-10) ─────────────────────────────────────────────

#[derive(Debug, Clone)]
struct Owned {
    owner: Value,
    provider: String,
    revision: u64,
}

/// The ownership table.
#[derive(Default)]
pub struct Resources {
    entries: Mutex<HashMap<(String, String), Owned>>,
}

fn key(args: &Map<String, Value>) -> (String, String) {
    let r = args.get("resource").cloned().unwrap_or(Value::Null);
    (
        r.get("type").and_then(Value::as_str).unwrap_or_default().to_string(),
        r.get("id").and_then(Value::as_str).unwrap_or_default().to_string(),
    )
}

fn changed(k: &(String, String), owner: Value, provider: &str) -> Map<String, Value> {
    let mut m = Map::new();
    m.insert("resource".into(), json!({"type": k.0, "id": k.1}));
    m.insert("owner".into(), owner);
    m.insert("provider".into(), json!(provider));
    m
}

impl Resources {
    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<(String, String), Owned>> {
        self.entries.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// `resources.set_owner`: the answer and the event to publish.
    pub fn set_owner(&self, capability: &str, args: &Map<String, Value>) -> Result<(Value, Map<String, Value>), FaultError> {
        let k = key(args);
        let owner = args.get("owner").cloned().unwrap_or(Value::Null);
        let mut e = self.lock();
        let revision = match e.get(&k) {
            Some(o) if o.provider != capability => {
                return Err(FaultError::new(Fault::Conflict, format!("{}/{} is provided by {}", k.0, k.1, o.provider)));
            }
            Some(o) => o.revision + 1,
            None => 1,
        };
        e.insert(
            k.clone(),
            Owned {
                owner: owner.clone(),
                provider: capability.to_string(),
                revision,
            },
        );
        Ok((json!({"revision": revision}), changed(&k, owner, capability)))
    }

    /// `resources.clear_owner`.
    pub fn clear_owner(&self, capability: &str, args: &Map<String, Value>) -> Result<(Value, Option<Map<String, Value>>), FaultError> {
        let k = key(args);
        let mut e = self.lock();
        match e.get(&k) {
            None => Ok((json!({"removed": false}), None)),
            Some(o) if o.provider != capability => Err(FaultError::new(Fault::Conflict, format!("{}/{} is provided by {}", k.0, k.1, o.provider))),
            Some(_) => {
                e.remove(&k);
                Ok((json!({"removed": true}), Some(changed(&k, Value::Null, capability))))
            }
        }
    }

    /// `resources.get_owner`.
    pub fn get_owner(&self, args: &Map<String, Value>) -> Value {
        match self.lock().get(&key(args)) {
            Some(o) => json!({"owner": o.owner, "provider": o.provider}),
            None => json!({"owner": null}),
        }
    }

    /// Remove the entries of providers that unregistered (no generation of
    /// the capability is active any more); the events to publish. A hot
    /// update keeps them: the new generation is the same provider.
    pub fn sweep(&self, host: &Host) -> Vec<Map<String, Value>> {
        let mut e = self.lock();
        let gone: Vec<(String, String)> = e
            .iter()
            .filter(|(_, o)| host.active_generation(&o.provider).is_none())
            .map(|(k, _)| k.clone())
            .collect();
        gone.into_iter()
            .filter_map(|k| e.remove(&k).map(|o| changed(&k, Value::Null, &o.provider)))
            .collect()
    }
}
