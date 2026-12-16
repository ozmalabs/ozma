// SPDX-License-Identifier: AGPL-3.0-only
//! The core's node registry (C2) and focus owner (C3, C3.1, N3) in the
//! controller binary (INT-1).
//!
//! * The registry is authoritative: it persists to
//!   `<state>/core/nodes.json` with node tokens sealed under the key store's
//!   node-token key (C4 `KeyStore::node_tokens`). While main.py still reads
//!   `node_tokens.json`, `--legacy-node-tokens` (default on) also writes the
//!   plain Python-layout file at the controller's token store path after
//!   every change. On the first start (no core state yet) the Python token
//!   store and `nodes_meta.json` are imported, so existing node tokens keep
//!   working.
//! * The core serves the node, token and focus routes of
//!   `capabilities/core/core.json` ([`router`], [`RESERVED_GROUPS`]); the
//!   legacy capability no longer sees them.
//! * Node and focus events go on the host bus (`Host::publish_core`), which
//!   fans out to every subscriber; the legacy capability subscribes and its
//!   launcher keeps main.py's `AppState` in step.
//! * Core contract methods ([`NodeService`]): `nodes.list`, `nodes.get`,
//!   `nodes.upsert` and `nodes.remove` (writes for `discovery` and the
//!   legacy launcher), `focus.activate` and `focus.active`, and for the
//!   legacy launcher only `focus.set_scenario` (C3's proposed additive
//!   method for a scenario without a bound node) and
//!   `legacy.nodes.snapshot` (the full records main.py's `NodeInfo` needs;
//!   transitional, C6).

use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

use anyhow::Context;
use async_trait::async_trait;
use axum::http::HeaderMap;
use ozma_capability::host::{CoreCall, CoreService, Host};
use ozma_capability::{Fault, FaultError};
use ozma_controller_auth::authn::{CoreAuth, NodeTokens};
use ozma_controller_core::focus::{self, FocusError, FocusOwner, InputRouting, InputTarget};
use ozma_controller_core::nodes::store::{NodeMeta, PersistedState, TokenSeal, STATE_VERSION};
use ozma_controller_core::nodes::tokens::{TokenEntry, TokenSource};
use ozma_controller_core::nodes::{
    self, CoreEvent, CoreEventSink, FallbackToken, NodeBearer, NodeError, NodeRegistration, NodeRegistry, NodesHttp,
    Principal, RegistryConfig, ReqwestNodeHttp, Scope, StateFile,
};
use ozma_controller_keystore::secrets::NodeTokenSealer;
use ozma_controller_keystore::KeyStore;
use serde_json::{json, Map, Value};
use tracing::{info, warn};

/// `capabilities/core/core.json` (A3/A4 output), embedded from the copy in
/// `ozma-controller/capabilities/core/` (`PROVENANCE.md`).
pub const CORE_JSON: &str = include_str!("../capabilities/core/core.json");

/// Reserved-route IDs of `core.json` the core serves itself: the node and
/// token groups (C2) and the focus route (C3). Every other reserved route
/// still reaches the legacy capability.
pub fn served_reserved_routes() -> Vec<Value> {
    let core: Value = serde_json::from_str(CORE_JSON).expect("core.json");
    let served = |path: &str, methods: &[Value]| {
        methods.iter().all(|m| {
            let m = m.as_str().unwrap_or("");
            let axum_path = path.replace('{', ":").replace('}', "");
            nodes::http::ROUTES.iter().any(|(rm, rp, _)| *rm == m && rp.replace('{', ":").replace('}', "") == axum_path)
                || focus::http::ROUTES.iter().any(|(rm, rp, _)| *rm == m && *rp == path)
        })
    };
    core["reserved_routes"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|r| served(r["path"].as_str().unwrap_or(""), r["methods"].as_array().map_or(&[][..], Vec::as_slice)))
        .map(|r| json!({"id": r["id"], "path": r["path"], "methods": r["methods"]}))
        .collect()
}

/// Core topics published by the registry and the focus owner.
pub fn published_topics() -> &'static [&'static str] {
    nodes::events::PUBLISHED_TOPICS
}

/// Events go to the host bus once the host exists (it is built after the
/// core services; the registry publishes nothing before it serves).
pub struct HostSink(pub Arc<OnceLock<Host>>);

impl CoreEventSink for HostSink {
    fn publish(&self, event: &CoreEvent) {
        match self.0.get() {
            Some(host) => CoreEventSink::publish(host, event),
            None => warn!(topic = %event.topic, "core event before the host started; dropped"),
        }
    }
}

/// C4's node-token sealer as the registry's [`TokenSeal`].
pub(crate) struct KeystoreSeal(pub(crate) NodeTokenSealer);

impl TokenSeal for KeystoreSeal {
    fn seal(&self, node_id: &str, token: &str) -> std::io::Result<(String, String)> {
        let sealed = self.0.seal(node_id, token).map_err(std::io::Error::other)?;
        let lookup = self.0.lookup_digest(token).map_err(std::io::Error::other)?;
        Ok((sealed, lookup))
    }

    fn unseal(&self, node_id: &str, sealed: &str) -> std::io::Result<String> {
        Ok(self.0.unseal(node_id, sealed).map_err(std::io::Error::other)?.to_string())
    }
}

/// The registry and the focus owner.
pub struct CoreNodes {
    pub registry: Arc<NodeRegistry>,
    pub focus: Arc<FocusOwner>,
    /// The input-routing hook (its last delivery answers `focus.route_current`).
    pub routes: Arc<RouteLog>,
    /// Where the plain Python-layout token file is written, when it is.
    pub legacy_tokens: Option<PathBuf>,
}

/// Settings for [`open`].
pub struct NodesSetup<'a> {
    /// The core's state directory (`--state-dir`).
    pub state_dir: &'a Path,
    /// main.py's directory (`nodes_meta.json`).
    pub controller_dir: &'a Path,
    /// main.py's token store (`OZMA_NODE_TOKEN_STORE` or `node_tokens.json`).
    pub token_store: &'a Path,
    pub auth_enabled: bool,
    /// `OZMA_NODE_API_TOKEN`.
    pub fallback: &'a str,
    pub keys: &'a KeyStore,
    /// Also write the plain token file (compatibility flag).
    pub legacy_plain_tokens: bool,
    pub host: Arc<OnceLock<Host>>,
}

/// Open (and on the first start, import into) the core registry.
pub fn open(s: NodesSetup<'_>) -> anyhow::Result<CoreNodes> {
    let sealer = s.keys.node_tokens().map_err(|e| anyhow::anyhow!("key store node-token key: {e}"))?;
    let mut file = StateFile::in_state_dir(s.state_dir).with_seal(Arc::new(KeystoreSeal(sealer)));
    if s.legacy_plain_tokens {
        file = file
            .with_legacy_tokens(s.token_store)
            .with_legacy_meta(s.controller_dir.join("nodes_meta.json"));
    }
    if file.load().context("core node registry state")?.is_none() {
        let imported = import_python(s.token_store, s.controller_dir)?;
        let n = imported.tokens.nodes.len();
        let r = imported.tokens.revoked.len();
        file.save(&imported).context("core node registry state")?;
        info!(path = %file.path().display(), tokens = n, revoked = r, "core node registry created (Python token store imported)");
    }
    let fallback = match s.fallback.trim() {
        "" => FallbackToken::Disabled,
        t => FallbackToken::Enabled(t.to_string()),
    };
    let registry = Arc::new(
        NodeRegistry::open(
            RegistryConfig {
                auth_enabled: s.auth_enabled,
                fallback,
            },
            Arc::new(HostSink(s.host)),
            Some(file),
        )
        .context("core node registry")?,
    );
    // The in-process input path is still main.py's: it follows focus through
    // the legacy launcher (focus.changed). The core's hook records each
    // route it delivers on the audit log ([`RouteLog`]).
    let routes = Arc::new(RouteLog::spawn());
    let focus = Arc::new(FocusOwner::new(registry.clone(), routes.clone()));
    Ok(CoreNodes {
        registry,
        focus,
        routes,
        legacy_tokens: s.legacy_plain_tokens.then(|| s.token_store.to_path_buf()),
    })
}

/// The input-routing hook (C3): no in-process consumer yet (main.py's HID
/// path follows `focus.changed` through the legacy launcher), so every
/// route change is logged on target `ozma_controller::audit` as `input
/// route` with its epoch, the delivery count and the destination address.
/// The hook itself only queues (it runs under the registry lock and must
/// not block); a task writes the log. USB never moves.
pub struct RouteLog {
    tx: tokio::sync::mpsc::UnboundedSender<(u64, u64, Option<InputTarget>)>,
    deliveries: std::sync::atomic::AtomicU64,
    /// The last delivery: `focus.route_current` (core minor 3).
    last: std::sync::Mutex<(u64, Option<InputTarget>)>,
}

impl RouteLog {
    /// Needs a Tokio runtime (the logging task).
    pub fn spawn() -> Self {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<(u64, u64, Option<InputTarget>)>();
        tokio::spawn(async move {
            while let Some((epoch, n, target)) = rx.recv().await {
                let target = serde_json::to_string(&target).unwrap_or_default();
                info!(target: "ozma_controller::audit", epoch, deliveries = n, target = %target, "input route");
            }
        });
        RouteLog {
            tx,
            deliveries: std::sync::atomic::AtomicU64::new(0),
            last: std::sync::Mutex::new((0, None)),
        }
    }

    /// `focus.route_current`: `{epoch, target}`, `target` null without an
    /// active node. Reading it has no effect.
    pub fn current_json(&self) -> Value {
        let (epoch, target) = self.last.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let target = target.map(|t| {
            let mut v = json!({"node_id": t.node_id, "host": t.host, "port": t.port.clamp(0, 65535)});
            if let Some((h, p)) = t.vnc.filter(|(_, p)| (1..=65535).contains(p)) {
                v["vnc"] = json!({"host": h, "port": p});
            }
            v
        });
        json!({"epoch": epoch, "target": target})
    }
}

impl InputRouting for RouteLog {
    fn route_changed(&self, epoch: u64, target: Option<&InputTarget>) {
        {
            let mut last = self.last.lock().unwrap_or_else(|e| e.into_inner());
            if epoch >= last.0 {
                *last = (epoch, target.cloned());
            }
        }
        let n = self.deliveries.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
        let _ = self.tx.send((epoch, n, target.cloned()));
    }
}

/// The Python token store and `nodes_meta.json` as a first core state.
fn import_python(token_store: &Path, controller_dir: &Path) -> anyhow::Result<PersistedState> {
    let mut state = PersistedState {
        version: STATE_VERSION,
        ..Default::default()
    };
    if let Ok(text) = std::fs::read_to_string(token_store) {
        let data: Value = serde_json::from_str(&text).with_context(|| format!("{}", token_store.display()))?;
        let entries = match data.get("nodes") {
            Some(Value::Object(m)) => m.clone(),
            _ => data.as_object().cloned().unwrap_or_default(),
        };
        for (id, e) in entries {
            let Some(token) = e.get("token").and_then(Value::as_str).map(str::trim).filter(|t| !t.is_empty()) else {
                continue;
            };
            let source = match e.get("source").and_then(Value::as_str) {
                Some("enrollment") => TokenSource::Enrollment,
                Some("registration") => TokenSource::Registration,
                Some("rotation") => TokenSource::Rotation,
                _ => TokenSource::Manual,
            };
            let updated_at = e.get("updated_at").and_then(Value::as_f64).unwrap_or(0.0);
            state.tokens.nodes.insert(
                id,
                TokenEntry {
                    token: token.to_string(),
                    source,
                    updated_at,
                },
            );
        }
        for id in data.get("revoked").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str) {
            if !state.tokens.nodes.contains_key(id) {
                state.tokens.revoked.insert(id.to_string());
            }
        }
        state.layout.node_tokens_written = true;
    }
    if let Ok(text) = std::fs::read_to_string(controller_dir.join("nodes_meta.json")) {
        if let Ok(Value::Object(m)) = serde_json::from_str::<Value>(&text) {
            for (id, meta) in m {
                if let Some(ip) = meta.get("vm_guest_ip").and_then(Value::as_str) {
                    state.meta.insert(id, NodeMeta { vm_guest_ip: Some(ip.to_string()) });
                    state.layout.nodes_meta_written = true;
                }
            }
        }
    }
    Ok(state)
}

/// C1's node-credential lookup over the registry's tokens (the controller
/// fallback token is C1's own `node_api_token`).
pub struct RegistryNodeTokens(pub Arc<OnceLock<Arc<NodeRegistry>>>);

impl NodeTokens for RegistryNodeTokens {
    fn find_by_token(&self, token: &str) -> Option<String> {
        match self.0.get()?.node_bearer_identity(token)? {
            NodeBearer::Node(id) => Some(id),
            NodeBearer::Controller => None,
        }
    }
}

/// The node routes' authenticator: C1's whole rule set.
pub struct CoreAuthNodes(pub CoreAuth);

fn principal(id: ozma_controller_auth::authn::Identity, source_ip: &str) -> Principal {
    Principal {
        user_id: id.user_id().to_string(),
        scopes: id.scopes.iter().filter_map(|s| Scope::parse(s.as_str())).collect(),
        auth_method: id.method.as_str().to_string(),
        source_ip: source_ip.to_string(),
    }
}

impl nodes::Authenticator for CoreAuthNodes {
    fn enabled(&self) -> bool {
        self.0.enabled()
    }

    fn authenticate_bearer(&self, token: &str, source_ip: &str) -> Option<Principal> {
        let mut h = HeaderMap::new();
        h.insert("authorization", format!("Bearer {token}").parse().ok()?);
        self.authenticate_request(&h, source_ip)
    }

    fn authenticate_request(&self, headers: &HeaderMap, source_ip: &str) -> Option<Principal> {
        let peer: Option<IpAddr> = source_ip.parse().ok();
        self.0.authenticate(headers, peer, None).map(|id| principal(id, source_ip))
    }
}

/// The core's node, token and focus routes. `contributors` answer the
/// extension point `node.registration.response`.
pub fn router(
    core: &CoreNodes,
    auth: CoreAuth,
    contributors: Vec<Arc<dyn ozma_controller_core::nodes::RegistrationContributor>>,
) -> anyhow::Result<axum::Router> {
    let node_http = Arc::new(ReqwestNodeHttp::new().map_err(|e| anyhow::anyhow!("node HTTP client: {e}"))?);
    let mut http = NodesHttp::new(core.registry.clone(), Arc::new(CoreAuthNodes(auth)), node_http);
    http.contributors = Arc::new(contributors);
    // Each registration is bounded by its own `timeout_ms` (at most 5 s).
    http.contributor_timeout = std::time::Duration::from_millis(crate::core_ext::MAX_TIMEOUT_MS);
    Ok(nodes::router(http.clone()).merge(focus::http::router(focus::http::FocusHttp {
        focus: core.focus.clone(),
        nodes: http,
    })))
}

/// Capabilities allowed `nodes.upsert` and `nodes.remove`: discovery (the
/// contract allow-list) and the legacy launcher (main.py's mDNS discovery
/// and `AppState.remove_node`, until C6).
pub const NODE_WRITERS: [&str; 2] = ["discovery", crate::legacy::LEGACY_ID];

/// Who may call `nodes.update_display_outputs` (nodes-proxy) and
/// `nodes.update_audio_ports` (audio): the contract allow-lists.
fn node_updater(method: &str, caller: &str) -> bool {
    match method {
        "nodes.update_display_outputs" => caller == "nodes-proxy",
        _ => caller == "audio",
    }
}

/// The core contract's `nodes.*` and `focus.*` on the registry.
pub struct NodeService {
    pub registry: Arc<NodeRegistry>,
    pub focus: Arc<FocusOwner>,
}

fn node_fault(e: &NodeError) -> FaultError {
    let fault = match e.status {
        404 => Fault::NotFound,
        400 | 409 | 422 => Fault::InvalidRequest,
        401 | 403 => Fault::Denied,
        _ => Fault::Unavailable,
    };
    FaultError::new(fault, e.body.to_string())
}

fn focus_fault(e: &FocusError) -> FaultError {
    FaultError::new(e.fault(), e.to_string())
}

fn str_arg<'a>(args: &'a Map<String, Value>, k: &str) -> Result<&'a str, FaultError> {
    args.get(k)
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty() && s.len() <= 256)
        .ok_or_else(|| FaultError::new(Fault::InvalidRequest, k.to_string()))
}

fn only(args: &Map<String, Value>, allowed: &[&str]) -> Result<(), FaultError> {
    match args.keys().find(|k| !allowed.contains(&k.as_str())) {
        Some(k) => Err(FaultError::new(Fault::InvalidRequest, format!("unexpected argument {k}"))),
        None => Ok(()),
    }
}

impl NodeService {
    /// Whether this service answers `method`.
    pub fn serves(method: &str) -> bool {
        matches!(
            method,
            "nodes.list"
                | "nodes.get"
                | "nodes.upsert"
                | "nodes.remove"
                | "focus.activate"
                | "focus.active"
                | "focus.set_scenario"
                | "nodes.update_display_outputs"
                | "nodes.update_audio_ports"
                | "legacy.nodes.snapshot"
        )
    }

    fn list(&self) -> Value {
        let (list, active) = self.registry.list();
        let views: Vec<Value> = list.iter().map(|n| Value::Object(n.view(active.as_deref()))).collect();
        json!({"nodes": views, "active_node_id": active})
    }

    /// Full records for main.py's `NodeInfo` (no tokens) and focus.
    fn legacy_snapshot(&self) -> Value {
        let (list, _) = self.registry.list();
        let focus = self.registry.focus();
        let nodes: Vec<Value> = list.iter().map(|n| serde_json::to_value(n).unwrap_or(Value::Null)).collect();
        json!({"nodes": nodes, "active_node_id": focus.active_node_id, "scenario_id": focus.scenario_id})
    }

    async fn blocking<T: Send + 'static>(&self, f: impl FnOnce(&NodeService) -> T + Send + 'static) -> Result<T, FaultError> {
        let me = NodeService {
            registry: self.registry.clone(),
            focus: self.focus.clone(),
        };
        tokio::task::spawn_blocking(move || f(&me))
            .await
            .map_err(|_| FaultError::new(Fault::Unavailable, "registry task failed"))
    }

    pub async fn call(&self, call: &CoreCall) -> Result<Value, FaultError> {
        let caller = call.caller.capability.as_str();
        let args = &call.args;
        let legacy = caller == crate::legacy::LEGACY_ID;
        match call.method.as_str() {
            "nodes.list" => {
                only(args, &[])?;
                Ok(self.list())
            }
            "nodes.get" => {
                only(args, &["node_id"])?;
                let id = str_arg(args, "node_id")?;
                let (_, active) = self.registry.list();
                match self.registry.get(id) {
                    Some(n) => Ok(Value::Object(n.view(active.as_deref()))),
                    None => Err(FaultError::new(Fault::NotFound, format!("no node {id}"))),
                }
            }
            m @ ("nodes.upsert" | "nodes.remove") if !NODE_WRITERS.contains(&caller) => {
                Err(FaultError::new(Fault::Denied, format!("{m} is allowed to discovery only")))
            }
            "nodes.upsert" => {
                only(args, &["node", "source"])?;
                if !matches!(args.get("source").and_then(Value::as_str), Some("mdns" | "reconciler" | "auto-configure")) {
                    return Err(FaultError::new(Fault::InvalidRequest, "source"));
                }
                let node = args.get("node").ok_or_else(|| FaultError::new(Fault::InvalidRequest, "node"))?;
                let mut reg = NodeRegistration::from_contract(node).map_err(|e| FaultError::new(Fault::InvalidRequest, e))?;
                // What the legacy sources set: auto-configure registers directly.
                let source = args.get("source").and_then(Value::as_str).unwrap_or("mdns");
                reg.node.direct_registered = source == "auto-configure";
                reg.node.registration_source = if source == "auto-configure" { "auto_configure" } else { "mdns" }.into();
                let (new, info) = self
                    .blocking(move |s| s.registry.upsert(reg))
                    .await?
                    .map_err(|e| node_fault(&e))?;
                let (_, active) = self.registry.list();
                Ok(json!({"new": new, "node": info.view(active.as_deref())}))
            }
            "nodes.remove" => {
                only(args, &["node_id", "forget_token"])?;
                let id = str_arg(args, "node_id")?.to_string();
                let forget = args.get("forget_token").and_then(Value::as_bool).unwrap_or(false);
                let present = self
                    .blocking(move |s| s.registry.remove(&id, forget))
                    .await?
                    .map_err(|e| node_fault(&e))?;
                Ok(json!({"removed": present}))
            }
            m @ ("nodes.update_display_outputs" | "nodes.update_audio_ports") if !node_updater(m, caller) => {
                Err(FaultError::new(Fault::Denied, format!("{m} is limited by local policy")))
            }
            "nodes.update_display_outputs" => {
                only(args, &["node_id", "display_outputs"])?;
                let id = str_arg(args, "node_id")?.to_string();
                let outputs = match args.get("display_outputs") {
                    Some(Value::Array(a)) if a.len() <= 64 && a.iter().all(Value::is_object) => {
                        a.iter().filter_map(|o| o.as_object().cloned()).collect::<Vec<_>>()
                    }
                    _ => return Err(FaultError::new(Fault::InvalidRequest, "display_outputs must be a list of at most 64 objects")),
                };
                if serde_json::to_vec(&outputs).map(|b| b.len()).unwrap_or(usize::MAX) > 64 * 1024 {
                    return Err(FaultError::new(Fault::InvalidRequest, "display_outputs over 64 KiB"));
                }
                let (changed, node) = self
                    .blocking(move |s| s.registry.update_display_outputs(&id, outputs))
                    .await?
                    .map_err(|e| node_fault(&e))?;
                let (_, active) = self.registry.list();
                Ok(json!({"changed": changed, "node": node.view(active.as_deref())}))
            }
            "nodes.update_audio_ports" => {
                only(args, &["node_id", "audio_vban_port", "mic_vban_port"])?;
                let id = str_arg(args, "node_id")?.to_string();
                let port = |k: &str| -> Result<Option<Option<i64>>, FaultError> {
                    match args.get(k) {
                        None => Ok(None),
                        Some(Value::Null) => Ok(Some(None)),
                        Some(v) => match v.as_i64().filter(|p| (1..=65535).contains(p)) {
                            Some(p) => Ok(Some(Some(p))),
                            None => Err(FaultError::new(Fault::InvalidRequest, format!("{k} must be a port 1..65535 or null"))),
                        },
                    }
                };
                let (audio, mic) = (port("audio_vban_port")?, port("mic_vban_port")?);
                if audio.is_none() && mic.is_none() {
                    return Err(FaultError::new(Fault::InvalidRequest, "give audio_vban_port or mic_vban_port"));
                }
                let (changed, node) = self
                    .blocking(move |s| s.registry.update_audio_ports(&id, audio, mic))
                    .await?
                    .map_err(|e| node_fault(&e))?;
                let (_, active) = self.registry.list();
                Ok(json!({"changed": changed, "node": node.view(active.as_deref())}))
            }
            "focus.activate" => {
                only(args, &["node_id", "scenario_id", "session"])?;
                let id = str_arg(args, "node_id")?.to_string();
                let scenario = match args.get("scenario_id") {
                    None | Some(Value::Null) => None,
                    Some(_) => Some(str_arg(args, "scenario_id")?.to_string()),
                };
                let switched = self
                    .blocking(move |s| s.focus.activate(&id, scenario.as_deref()))
                    .await?
                    .map_err(|e| focus_fault(&e))?;
                Ok(switched.to_json())
            }
            "focus.active" => {
                only(args, &["session"])?;
                Ok(self.focus.active().to_json())
            }
            "focus.set_scenario" => {
                only(args, &["scenario_id", "session"])?;
                let id = str_arg(args, "scenario_id")?.to_string();
                let (previous, active) = self
                    .blocking(move |s| {
                        let previous = s.registry.focus().scenario_id;
                        s.focus.set_unbound_scenario(&id).map(|a| (previous, a))
                    })
                    .await?
                    .map_err(|e| focus_fault(&e))?;
                let a = active.to_json();
                Ok(json!({"active_node_id": a["active_node_id"], "scenario_id": a["scenario_id"], "previous_scenario_id": previous}))
            }
            "legacy.nodes.snapshot" if legacy => {
                only(args, &[])?;
                Ok(self.legacy_snapshot())
            }
            m => Err(FaultError::new(Fault::Unsupported, format!("core method {m} is not implemented"))),
        }
    }
}

#[async_trait]
impl CoreService for NodeService {
    async fn call(&self, call: CoreCall) -> Result<Value, FaultError> {
        NodeService::call(self, &call).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn served_routes_come_from_core_json() {
        let routes = served_reserved_routes();
        let ids: Vec<&str> = routes.iter().filter_map(|r| r["id"].as_str()).collect();
        for id in ["nodes", "nodes.register", "nodes.heartbeat", "nodes.node_id", "nodes.node_id.token", "nodes.node_id.activate", "nodes.node_id.sharing"] {
            assert!(ids.contains(&id), "{id} missing from {ids:?}");
        }
        // Not served by the core yet: status, events, seats, audit, users (C1 adds those).
        for id in ["status", "events", "seats", "my.seats", "audit", "users"] {
            assert!(!ids.contains(&id), "{id} must stay with legacy");
        }
        // Every `/api/v1/nodes` reserved route of core.json.
        assert_eq!(routes.len(), 18);
    }
}
