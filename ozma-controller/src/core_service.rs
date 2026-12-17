// SPDX-License-Identifier: AGPL-3.0-only
//! The core contract `org.ozma.controller.core` 1.6 (C7/C6.1): every operation
//! the 25 capability manifests require, served by the integrated core.
//!
//! [`ControllerCore`] is the host's [`CoreService`]. For every call it
//!
//! 1. takes the operation from [`crate::contract::METHODS`] (the host has
//!    already denied a method outside the caller's `requires[].methods`);
//!    the transitional `legacy.*` methods only for the legacy capability;
//! 2. applies the caller rule: the contract's local allow-list (A4-GRANT)
//!    and, for `keys.backup_blob.*`, `on_behalf_of` with scope `admin`
//!    (`denied` otherwise);
//! 3. checks the arguments against `rpc.<method>.request` of the embedded
//!    contract schema (`invalid_request`); a streamed `secrets.seal` or
//!    `secrets.unseal` (C4.2) against `rpc-stream.<method>.request` of the
//!    proposed delta C42-STREAMED-SEAL;
//! 4. serves it within the call's deadline (the host bounds it by the
//!    caller's `timeout_ms` and an `on_behalf_of` request's deadline, A4.5);
//! 5. records it on the audit target `ozma_controller::audit` (capability,
//!    generation, method, outcome).
//!
//! | Operations | Served by |
//! |---|---|
//! | `settings.get`, `settings.set` (+ `settings.changed`) | [`crate::core_settings`] |
//! | `secrets.*`, `identity.*`, `keys.backup_blob.*` | the key store (C4, C4.1, `ozma-controller-keystore`); streamed `secrets.seal`/`unseal` (C4.2) too |
//! | `users.*`, `sessions.create` | C1 (`ozma-controller-auth`) |
//! | `nodes.list/get/upsert/remove`, `focus.activate/active/set_scenario` | the registry and focus owner (C2, C3) |
//! | `nodes.update_display_outputs`, `nodes.update_audio_ports` | the registry, publishing `node.updated` |
//! | `nodes.http`, `nodes.credential.*` | [`crate::node_gateway`] |
//! | `mdns.browse` (+ `mdns.service_changed`; C8, proposed minor 6) | [`crate::core_mdns`] |
//! | `focus.route_current` | the input-routing hook's last delivery |
//! | `extensions.*`, `resources.*` | [`crate::core_ext`] |
//! | `controller.info`, `capabilities.list/get`, `sessions.get`, `audit.append` | here |
//!
//! [`ControllerCore::bridge`] still reaches the legacy launcher on the
//! core-only control path [`BRIDGE_PATH`], for one method:
//! `legacy.events.put` puts an event the core forwards onto main.py's
//! `state.events` (B6 stand-ins, `ozma_legacy_capability.py`, `core_bridge`).

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock};

use async_trait::async_trait;
use bytes::Bytes;
use ozma_capability::host::{CallBody, CoreCall, CoreReply, CoreService, GenerationPhase, Host, HttpCall, HttpOutcome, ReplyBody};
use ozma_capability::manifest::{Implementation, Method};
use ozma_capability::scopes::Scope;
use ozma_capability::session::ChunkStream;
use ozma_capability::{Fault, FaultError};
use serde_json::{json, Map, Value};

use crate::contract::{self, Callers};
use crate::core_ext::{Extensions, Resources, TOPIC_RESOURCE_OWNER_CHANGED};
use crate::core_settings::{setting_leases, SettingsStore, TOPIC_SETTINGS_CHANGED};
use crate::node_gateway::NodeAccess;

pub const CORE_CONTRACT: &str = "org.ozma.controller.core";
/// Core-only control path of the launcher's registry bridge.
pub const BRIDGE_PATH: &str = "/_ozma/legacy/core";

/// `controller.info`.
#[derive(Debug, Clone)]
pub struct ControllerInfo {
    pub controller_id: String,
    pub version: String,
    pub started_at_ms: u64,
    pub auth_enabled: bool,
    pub api_port: Option<u16>,
    pub public_origin: Option<String>,
}

impl ControllerInfo {
    pub fn to_json(&self) -> Value {
        let mut v = json!({
            "controller_id": self.controller_id,
            "version": self.version,
            "started_at_ms": self.started_at_ms,
            "auth_enabled": self.auth_enabled,
        });
        if let Some(p) = self.api_port.filter(|p| *p != 0) {
            v["api_port"] = json!(p);
        }
        if let Some(o) = &self.public_origin {
            v["public_origin"] = json!(o);
        }
        v
    }
}

/// The core's audit log writer (`audit.append`, and main.py's
/// `AuditLogger` through `legacy.audit.append`): the v2 hash chain of
/// `controller/audit_log.py` in `<controller>/audit_logs`, keyed with
/// `OZMA_AUDIT_HMAC_KEY_FILE` when set. One writer.
pub struct CoreAudit {
    log: Mutex<ozma_controller_auth::audit::AuditLog>,
}

impl CoreAudit {
    pub fn open(dir: PathBuf) -> anyhow::Result<Self> {
        let key = ozma_controller_auth::audit::load_hmac_key_from_env().map_err(|e| anyhow::anyhow!("audit HMAC key: {e}"))?;
        Ok(Self {
            log: Mutex::new(ozma_controller_auth::audit::AuditLog::new(dir, key)),
        })
    }

    /// Append one entry; the entry hash.
    pub async fn append(self: &Arc<Self>, event_type: String, source: String, data: Value, severity: String) -> Result<String, FaultError> {
        let me = self.clone();
        tokio::task::spawn_blocking(move || {
            me.log
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .append(&event_type, &source, data, &severity)
        })
        .await
        .map_err(|_| FaultError::new(Fault::Unavailable, "audit task failed"))?
        .map_err(|e| FaultError::new(Fault::Unavailable, format!("audit log: {e}")))
    }
}

/// The core contract service.
pub struct ControllerCore {
    /// The host, set after it is built (it owns this service).
    pub host: Arc<OnceLock<Host>>,
    pub settings: SettingsStore,
    /// Setting leases of the catalog plans, for a caller the host has no
    /// serving manifest of yet (core-local policy, B6).
    pub plan_leases: BTreeMap<String, Vec<(String, bool)>>,
    /// The key store, auth, registry and focus services.
    pub services: Arc<crate::core_auth::CoreServices>,
    pub nodes: Arc<NodeAccess>,
    pub extensions: Arc<Extensions>,
    pub resources: Resources,
    pub audit: Arc<CoreAudit>,
    pub info: ControllerInfo,
    pub routes: Arc<crate::core_nodes::RouteLog>,
    /// The core's mDNS (C8), when it runs (`--core-mdns`).
    pub mdns: OnceLock<Arc<crate::core_mdns::CoreMdns>>,
}

/// What [`ControllerCore::build`] needs.
pub struct CoreParts<'a> {
    pub setup: &'a crate::core_auth::Setup,
    pub host: Arc<OnceLock<Host>>,
    /// The core's state directory (`settings.json` under `core/`).
    pub state_dir: &'a std::path::Path,
    /// main.py's directory (legacy settings sources, `audit_logs`).
    pub controller_dir: &'a std::path::Path,
    /// Core-local setting values (`capabilities.<id>.settings`), over the
    /// legacy sources.
    pub plan_settings: BTreeMap<String, Value>,
    pub plan_leases: BTreeMap<String, Vec<(String, bool)>>,
    pub nodes: Arc<NodeAccess>,
    pub api_port: Option<u16>,
    /// Local policy `host_routes`.
    pub host_routes: BTreeMap<String, Vec<String>>,
}

impl ControllerCore {
    /// The core service over the core's state ([`crate::core_auth::Setup`]).
    pub fn build(p: CoreParts<'_>) -> anyhow::Result<Arc<Self>> {
        let mut operator = crate::core_settings::legacy_values(p.controller_dir);
        operator.extend(p.plan_settings);
        let settings = SettingsStore::open(p.state_dir, operator)?;
        let services = Arc::new(crate::core_auth::core_service(p.setup));
        let controller_id = p
            .setup
            .keys
            .public_key(ozma_controller_keystore::signing::CoreKey::ControllerIdentity)
            .map(|pk| ozma_controller_keystore::jwt_ring::kid(&pk))
            .unwrap_or_else(|| "controller".to_string());
        let public_origin = std::env::var("OZMA_PUBLIC_ORIGIN")
            .ok()
            .filter(|o| !o.is_empty())
            .or_else(|| p.setup.oidc_issuer.clone());
        let controller_names = public_origin
            .as_deref()
            .and_then(|o| o.split("://").nth(1))
            .map(|h| h.split(['/', ':']).next().unwrap_or("").to_string())
            .into_iter()
            .filter(|h| !h.is_empty())
            .collect();
        Ok(Arc::new(Self {
            extensions: Extensions::new(p.host.clone(), p.host_routes, controller_names),
            host: p.host,
            settings,
            plan_leases: p.plan_leases,
            services,
            nodes: p.nodes,
            resources: Resources::default(),
            audit: Arc::new(CoreAudit::open(p.controller_dir.join("audit_logs"))?),
            info: ControllerInfo {
                controller_id,
                version: env!("CARGO_PKG_VERSION").to_string(),
                started_at_ms: std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_millis() as u64)
                    .unwrap_or(0),
                auth_enabled: p.setup.auth.enabled(),
                api_port: p.api_port,
                public_origin,
            },
            routes: p.setup.nodes.routes.clone(),
            mdns: OnceLock::new(),
        }))
    }

    /// Give the key store its host (secret leases of serving manifests).
    pub fn attach(&self, host: &Host) {
        self.services.attach(host);
        publish_state_changes(host);
    }
}

/// Core topic `capability.state_changed` (`{capability, generation,
/// state}`), one event per lifecycle change the host reports.
pub const TOPIC_CAPABILITY_STATE_CHANGED: &str = "org.ozma.controller.core.capability.state_changed";

/// Publish the host's lifecycle changes on [`TOPIC_CAPABILITY_STATE_CHANGED`]
/// (needs a Tokio runtime; without one nothing is published).
fn publish_state_changes(host: &Host) {
    let Ok(rt) = tokio::runtime::Handle::try_current() else {
        tracing::warn!("no runtime: capability.state_changed is not published");
        return;
    };
    let mut changes = host.state_changes();
    let host = host.clone();
    rt.spawn(async move {
        loop {
            let c = match changes.recv().await {
                Ok(c) => c,
                Err(tokio::sync::broadcast::error::RecvError::Lagged(n)) => {
                    tracing::warn!(lost = n, "capability.state_changed: lifecycle changes lost");
                    continue;
                }
                Err(tokio::sync::broadcast::error::RecvError::Closed) => return,
            };
            let mut data = Map::new();
            data.insert("capability".into(), json!(c.capability));
            data.insert("generation".into(), json!(c.generation));
            data.insert("state".into(), json!(c.state));
            if let Err(e) = host.publish_core(TOPIC_CAPABILITY_STATE_CHANGED, 1, data) {
                tracing::warn!(%e, capability = %c.capability, "capability.state_changed not published");
            }
        }
    });
}

fn has_scope(d: Option<&ozma_capability::context::Delegated>, s: Scope) -> bool {
    d.is_some_and(|d| d.scopes.contains(&s))
}

fn lifecycle(p: GenerationPhase) -> &'static str {
    match p {
        GenerationPhase::Admitted | GenerationPhase::Registered => "registered",
        GenerationPhase::Serving => "serving",
        GenerationPhase::Draining => "draining",
        GenerationPhase::Unregistered => "unregistered",
    }
}

fn implementation(i: Implementation) -> Value {
    serde_json::to_value(i).unwrap_or(json!("rust-process"))
}

impl ControllerCore {
    fn host(&self) -> Result<&Host, FaultError> {
        self.host.get().ok_or_else(|| FaultError::new(Fault::Unavailable, "core starting"))
    }

    fn publish(&self, topic: &str, data: Map<String, Value>) {
        if let Some(h) = self.host.get() {
            if let Err(e) = h.publish_core(topic, 1, data) {
                tracing::warn!(%topic, %e, "core event not published");
            }
        }
    }

    fn setting_leases(&self, call: &CoreCall) -> Vec<(String, bool)> {
        let c = &call.caller;
        match self.host.get().and_then(|h| h.serving_manifest(&c.capability, c.generation)) {
            Some(m) => setting_leases(&m.resources),
            None => self.plan_leases.get(&c.capability).cloned().unwrap_or_default(),
        }
    }

    /// The capability registry (`capabilities.list`, and the core's own
    /// aggregators: status, health, GraphQL, MCP).
    pub fn capabilities(&self) -> Vec<Value> {
        let Some(host) = self.host.get() else { return Vec::new() };
        host.registry()
            .into_iter()
            .map(|e| {
                let m = &e.manifest;
                json!({
                    "id": e.id,
                    "version": m.version,
                    "generation": e.generation.max(1),
                    "state": lifecycle(e.phase),
                    "implementation": implementation(m.implementation),
                    "provides": m.provides.iter().map(|p| json!({"contract": p.contract, "major": p.major, "minor": p.minor})).collect::<Vec<_>>(),
                    "prefixes": m.routes.iter().map(|r| r.path.clone()).collect::<Vec<_>>(),
                })
            })
            .collect()
    }

    /// Drop what generations that stopped serving left behind:
    /// registrations, ownership entries, node-credential handles.
    pub fn sweep(&self) {
        self.extensions.sweep();
        self.nodes.sweep();
        if let Some(m) = self.mdns.get() {
            m.sweep();
        }
        if let Some(h) = self.host.get() {
            for ev in self.resources.sweep(h) {
                self.publish(TOPIC_RESOURCE_OWNER_CHANGED, ev);
            }
        }
    }

    /// Run `method` on the legacy controller's registry.
    pub async fn bridge(&self, method: &str, args: Value, caller: &str) -> Result<Value, FaultError> {
        let host = self.host()?;
        let body = Bytes::from(json!({"method": method, "args": args, "caller": caller}).to_string());
        let outcome = host
            .http(HttpCall {
                method: Method::Post,
                path: BRIDGE_PATH.into(),
                query: String::new(),
                headers: vec![
                    ("content-type".into(), "application/json".into()),
                    (crate::selection::CONTROL_HEADER.into(), "core".into()),
                ],
                content_length: Some(body.len() as u64),
                body: CallBody::Bytes(body),
                auth: None,
                request_id: None,
                upgrade: false,
                client_cert: None,
            })
            .await;
        let bytes = match outcome {
            HttpOutcome::Response {
                status: 200,
                body: ReplyBody::Bytes(b),
                ..
            } => b,
            HttpOutcome::Fault(f) => return Err(FaultError::new(f, "legacy registry")),
            _ => return Err(FaultError::new(Fault::Unavailable, "legacy registry bridge did not answer")),
        };
        let v: Value = serde_json::from_slice(&bytes).map_err(|_| FaultError::new(Fault::BackendUnavailable, "bridge reply"))?;
        if let Some(ok) = v.get("ok") {
            return Ok(ok.clone());
        }
        let fault = v
            .pointer("/err/fault")
            .and_then(Value::as_str)
            .and_then(ozma_capability::fault::parse_fault)
            .unwrap_or(Fault::BackendUnavailable);
        let message = v.pointer("/err/message").and_then(Value::as_str).unwrap_or("").to_string();
        Err(FaultError::new(fault, message))
    }

    /// Steps 1 to 3 of the module docs. A call with a streamed body is
    /// checked against its streamed request form (C42-STREAMED-SEAL).
    fn admit(&self, call: &CoreCall, streamed: bool) -> Result<(), FaultError> {
        if call.contract != CORE_CONTRACT || call.major != 1 {
            return Err(FaultError::new(Fault::Unsupported, format!("{}/{}", call.contract, call.major)));
        }
        let caller = call.caller.capability.as_str();
        if contract::TRANSITIONAL.contains(&call.method.as_str()) {
            return if caller == contract::LEGACY {
                Ok(())
            } else {
                Err(FaultError::new(Fault::Denied, format!("{} is the legacy capability's", call.method)))
            };
        }
        let op = contract::operation(&call.method)
            .ok_or_else(|| FaultError::new(Fault::Unsupported, format!("core method {} is not part of the contract", call.method)))?;
        if !op.callers.allows(caller) {
            return Err(FaultError::new(Fault::Denied, format!("{} is limited by local policy (A4-GRANT)", call.method)));
        }
        if let Callers::AdminOnBehalf(_) = op.callers {
            if !has_scope(call.delegated.as_ref(), Scope::Admin) {
                return Err(FaultError::new(Fault::Denied, format!("{} needs on_behalf_of a request with scope admin", call.method)));
            }
        }
        if streamed {
            return contract::schema().check_streamed_request(&call.method, &call.args);
        }
        contract::schema().check_request(&call.method, &call.args)
    }

    async fn serve(&self, call: CoreCall, body: Option<ChunkStream>, response_stream: bool) -> Result<CoreReply, FaultError> {
        if body.is_some() && call.method != "nodes.http" {
            // Streamed seal and unseal (C4.2) are the key store's.
            if contract::STREAMED_DELTA_METHODS.contains(&call.method.as_str()) {
                return self.services.keys.call_streamed(call, body, response_stream).await;
            }
            return Err(FaultError::new(Fault::Unsupported, format!("{} takes no streamed body", call.method)));
        }
        let caller = call.caller.capability.clone();
        let generation = call.caller.generation;
        let args = &call.args;
        let v = match call.method.as_str() {
            "settings.get" => self.settings.get(&caller, &self.setting_leases(&call), args)?,
            "settings.set" => {
                let (r, ev) = self.settings.set(&caller, &self.setting_leases(&call), call.delegated.as_ref(), args)?;
                self.publish(TOPIC_SETTINGS_CHANGED, ev);
                r
            }
            "controller.info" => self.info.to_json(),
            "capabilities.list" => json!({"capabilities": self.capabilities()}),
            "capabilities.get" => {
                let id = args.get("id").and_then(Value::as_str).unwrap_or_default();
                self.capabilities()
                    .into_iter()
                    .find(|c| c["id"] == id)
                    .ok_or_else(|| FaultError::new(Fault::NotFound, format!("no capability {id}")))?
            }
            "extensions.register" => self.extensions.register(&caller, generation, args).await?,
            "extensions.unregister" => self.extensions.unregister(&caller, args)?,
            "resources.set_owner" => {
                let (r, ev) = self.resources.set_owner(&caller, args)?;
                self.publish(TOPIC_RESOURCE_OWNER_CHANGED, ev);
                r
            }
            "resources.clear_owner" => {
                let (r, ev) = self.resources.clear_owner(&caller, args)?;
                if let Some(ev) = ev {
                    self.publish(TOPIC_RESOURCE_OWNER_CHANGED, ev);
                }
                r
            }
            "resources.get_owner" => self.resources.get_owner(args),
            "audit.append" => self.audit_append(&call).await?,
            "legacy.audit.append" => {
                let s = |k: &str, d: &str| args.get(k).and_then(Value::as_str).unwrap_or(d).to_string();
                let id = self
                    .audit
                    .append(s("event_type", "legacy"), s("source", "controller"), args.get("data").cloned().unwrap_or(json!({})), s("severity", "info"))
                    .await?;
                json!({"id": id})
            }
            "sessions.get" => {
                // The core holds no X25519 transport session yet (main.py's
                // SessionManager initiates them until C6): every node
                // answers "not established".
                let id = args.get("node_id").and_then(Value::as_str).unwrap_or_default();
                if self.services.nodes.registry.get(id).is_none() {
                    return Err(FaultError::new(Fault::NotFound, format!("no node {id}")));
                }
                json!({"established": false})
            }
            "focus.route_current" => self.routes.current_json(),
            "nodes.http" => {
                let timeout = call.timeout_ms;
                return self.nodes.http(args, body, response_stream, timeout).await;
            }
            "nodes.credential.open" => self.nodes.open(&caller, generation, args)?,
            "nodes.credential.revoke" => self.nodes.revoke(&caller, args),
            "keys.backup_blob.export" | "keys.backup_blob.import" => self.services.keys.call(call.clone()).await?,
            "mdns.browse" => match self.mdns.get() {
                Some(m) => m.browse(&caller, generation, args).await?,
                None => return Err(FaultError::new(Fault::Unavailable, "the core's mDNS is not running (--core-mdns)")),
            },
            _ => self.services.call(call.clone()).await?,
        };
        Ok(CoreReply::Value(v))
    }

    /// `audit.append`: the core fills the capability, generation and (with
    /// `on_behalf_of`) principal; the payload cannot set them.
    async fn audit_append(&self, call: &CoreCall) -> Result<Value, FaultError> {
        let a = &call.args;
        let outcome = a.get("outcome").and_then(Value::as_str).unwrap_or("success");
        let mut data = Map::new();
        data.insert("capability".into(), json!(call.caller.capability));
        data.insert("generation".into(), json!(call.caller.generation));
        data.insert("action".into(), a.get("action").cloned().unwrap_or(Value::Null));
        data.insert("outcome".into(), json!(outcome));
        if let Some(t) = a.get("target") {
            data.insert("target".into(), t.clone());
        }
        if let Some(d) = a.get("detail") {
            data.insert("detail".into(), d.clone());
        }
        if let Some(d) = &call.delegated {
            data.insert(
                "principal".into(),
                json!({"kind": d.principal.kind, "id": d.principal.id.as_wire(), "auth_method": d.auth_method}),
            );
        }
        let severity = if outcome == "success" { "info" } else { "warning" };
        let event_type = format!("capability.{}", a.get("action").and_then(Value::as_str).unwrap_or("event"));
        let id = self
            .audit
            .append(event_type, call.caller.capability.clone(), Value::Object(data), severity.into())
            .await?;
        Ok(json!({"id": id}))
    }

    async fn run(&self, call: CoreCall, body: Option<ChunkStream>, response_stream: bool) -> Result<CoreReply, FaultError> {
        let caller = call.caller.capability.clone();
        let generation = call.caller.generation;
        let method = call.method.clone();
        let r = match self.admit(&call, body.is_some()) {
            Ok(()) => self.serve(call, body, response_stream).await,
            Err(e) => Err(e),
        };
        let outcome = r.as_ref().err().map(|e| ozma_capability::fault::fault_name(e.fault));
        tracing::info!(target: "ozma_controller::audit", capability = %caller, generation, method = %method, outcome = ?outcome, "core call");
        r
    }
}

#[async_trait]
impl CoreService for ControllerCore {
    async fn call(&self, call: CoreCall) -> Result<Value, FaultError> {
        match self.run(call, None, false).await? {
            CoreReply::Value(v) => Ok(v),
            CoreReply::Streamed { .. } => Err(FaultError::new(Fault::Unavailable, "streamed answer on an inline call")),
        }
    }

    async fn call_streamed(&self, call: CoreCall, body: Option<ChunkStream>, response_stream: bool) -> Result<CoreReply, FaultError> {
        self.run(call, body, response_stream).await
    }
}
