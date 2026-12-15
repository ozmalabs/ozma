// SPDX-License-Identifier: AGPL-3.0-only
//! The core's own contract methods the split-out capabilities call.
//!
//! * `settings.get` (core contract, settings section): the value of a key
//!   under a `setting` resource the caller leases, `denied` outside the
//!   lease, `not_found` when unset. Values come from core-local
//!   configuration (`capabilities.<id>.settings`) and have revision 1;
//!   there is no `settings.set` and no `settings.changed` yet.
//! * `nodes.list`, `nodes.get`, and for `discovery` only (the contract's
//!   allow-list) `nodes.upsert` and `nodes.remove`. Until the core owns
//!   the node registry (C lane) the registry is still main.py's `AppState`,
//!   so these are bridged: the core forwards them to the legacy launcher on
//!   the core-only control path [`BRIDGE_PATH`], which runs them on that
//!   `AppState` (`ozma_legacy_capability.py`, `core_bridge`). Transitional,
//!   like the credential pass-through.
//!
//! Every other method is `unsupported`.

use std::collections::BTreeMap;
use std::sync::{Arc, OnceLock};

use async_trait::async_trait;
use bytes::Bytes;
use ozma_capability::host::{CallBody, CoreCall, CoreService, Host, HttpCall, HttpOutcome, ReplyBody};
use ozma_capability::manifest::Method;
use ozma_capability::{Fault, FaultError};
use serde_json::{json, Map, Value};

pub const CORE_CONTRACT: &str = "org.ozma.controller.core";
/// Core-only control path of the launcher's registry bridge.
pub const BRIDGE_PATH: &str = "/_ozma/legacy/core";

/// Fields a discovery source may set (`$defs/nodeRegistration` of the core
/// contract: NodeInfo minus controller-owned owner, sharing, seat config
/// and token fields).
pub const NODE_REGISTRATION_FIELDS: [&str; 31] = [
    "id",
    "host",
    "port",
    "role",
    "hw",
    "fw_version",
    "proto_version",
    "proto_major",
    "proto_minor",
    "capabilities",
    "machine_class",
    "display_outputs",
    "vnc_host",
    "vnc_port",
    "stream_port",
    "stream_path",
    "api_port",
    "audio_type",
    "audio_sink",
    "audio_vban_port",
    "mic_vban_port",
    "capture_device",
    "camera_streams",
    "frigate_host",
    "frigate_port",
    "seat_id",
    "mesh_transports",
    "mesh_quic_port",
    "mesh_quic_fingerprint",
    "sunshine_port",
    "vm_guest_ip",
];
/// The registration field the bridge adds (`pci_devices`).
const NODE_REGISTRATION_EXTRA: [&str; 1] = ["pci_devices"];
/// Capabilities allowed `nodes.upsert` and `nodes.remove` (core contract allow-list).
pub const NODE_WRITERS: [&str; 1] = ["discovery"];

/// Settings leases: capability ID → leased settings names, and the values
/// per capability.
#[derive(Debug, Clone, Default)]
pub struct Settings {
    pub leases: BTreeMap<String, Vec<String>>,
    pub values: BTreeMap<String, BTreeMap<String, Value>>,
}

/// `settingsKey` in the core contract schema.
fn valid_key(k: &str) -> bool {
    let b = k.as_bytes();
    !b.is_empty()
        && b.len() <= 128
        && (b[0].is_ascii_lowercase() || b[0].is_ascii_digit())
        && b.iter().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, b'.' | b'_' | b'-'))
}

impl Settings {
    pub fn get(&self, capability: &str, args: &Map<String, Value>) -> Result<Value, FaultError> {
        if args.len() != 1 {
            return Err(FaultError::new(Fault::InvalidRequest, "settings.get takes exactly {key}"));
        }
        let key = args
            .get("key")
            .and_then(Value::as_str)
            .filter(|k| valid_key(k))
            .ok_or_else(|| FaultError::new(Fault::InvalidRequest, "key"))?;
        let leased = self.leases.get(capability).is_some_and(|names| {
            names
                .iter()
                .any(|n| key == n || key.strip_prefix(n.as_str()).is_some_and(|r| r.starts_with('.')))
        });
        if !leased {
            return Err(FaultError::new(Fault::Denied, format!("{capability} leases no setting covering {key}")));
        }
        match self.values.get(capability).and_then(|v| v.get(key)) {
            Some(v) => Ok(json!({"key": key, "value": v, "revision": 1})),
            None => Err(FaultError::new(Fault::NotFound, format!("{key} is not set"))),
        }
    }
}

/// One node ID path segment (`$defs/nodeId`).
fn valid_node_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 253 && id != "." && id != ".." && !id.contains('/') && !id.chars().any(char::is_control)
}

fn check_node_args(method: &str, args: &Map<String, Value>) -> Result<(), FaultError> {
    let bad = |m: &str| Err(FaultError::new(Fault::InvalidRequest, m.to_string()));
    match method {
        "nodes.list" if args.is_empty() => Ok(()),
        "nodes.get" | "nodes.remove" if args.len() == 1 => match args.get("node_id").and_then(Value::as_str) {
            Some(id) if valid_node_id(id) => Ok(()),
            _ => bad("node_id"),
        },
        "nodes.upsert" if args.len() == 2 => {
            let source = args.get("source").and_then(Value::as_str);
            if !matches!(source, Some("mdns" | "reconciler" | "auto-configure")) {
                return bad("source");
            }
            let Some(node) = args.get("node").and_then(Value::as_object) else {
                return bad("node");
            };
            if let Some(k) = node
                .keys()
                .find(|k| !NODE_REGISTRATION_FIELDS.contains(&k.as_str()) && !NODE_REGISTRATION_EXTRA.contains(&k.as_str()))
            {
                return bad(&format!("node.{k} is not a registration field"));
            }
            for k in ["id", "host", "port", "role", "hw", "fw_version", "proto_version"] {
                if !node.contains_key(k) {
                    return bad(&format!("node.{k} is required"));
                }
            }
            match node.get("id").and_then(Value::as_str) {
                Some(id) if valid_node_id(id) => Ok(()),
                _ => bad("node.id"),
            }
        }
        _ => bad(&format!("{method}: unexpected arguments")),
    }
}

pub struct ControllerCore {
    pub settings: Settings,
    /// The host, set after it is built (it owns this service).
    pub host: Arc<OnceLock<Host>>,
    /// Methods this service does not serve (with `--core-auth`: auth's
    /// `users.*`, the key store's `secrets.*` and `identity.*`).
    pub fallback: Option<Arc<dyn CoreService>>,
}

impl ControllerCore {
    /// Run `method` on the legacy controller's registry.
    pub async fn bridge(&self, method: &str, args: Value, caller: &str) -> Result<Value, FaultError> {
        let Some(host) = self.host.get() else {
            return Err(FaultError::new(Fault::Unavailable, "core starting"));
        };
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
            .and_then(|f| serde_json::from_value::<Fault>(json!(f)).ok())
            .unwrap_or(Fault::BackendUnavailable);
        let message = v.pointer("/err/message").and_then(Value::as_str).unwrap_or("").to_string();
        Err(FaultError::new(fault, message))
    }
}

#[async_trait]
impl CoreService for ControllerCore {
    async fn call(&self, call: CoreCall) -> Result<Value, FaultError> {
        if call.contract != CORE_CONTRACT || call.major != 1 {
            return Err(FaultError::new(Fault::Unsupported, format!("{}/{}", call.contract, call.major)));
        }
        let caller = call.caller.capability.as_str();
        let r = match call.method.as_str() {
            "settings.get" => self.settings.get(caller, &call.args),
            m @ ("nodes.list" | "nodes.get" | "nodes.upsert" | "nodes.remove") => {
                if matches!(m, "nodes.upsert" | "nodes.remove") && !NODE_WRITERS.contains(&caller) {
                    Err(FaultError::new(Fault::Denied, format!("{m} is allowed to discovery only")))
                } else {
                    match check_node_args(m, &call.args) {
                        Ok(()) => self.bridge(m, Value::Object(call.args.clone()), caller).await,
                        Err(e) => Err(e),
                    }
                }
            }
            _ => match &self.fallback {
                Some(f) => return f.call(call).await,
                None => Err(FaultError::new(Fault::Unsupported, format!("core method {} is not implemented", call.method))),
            },
        };
        tracing::info!(target: "ozma_controller::audit", capability = %caller,
            generation = call.caller.generation, method = %call.method,
            key = ?call.args.get("key"), outcome = ?r.as_ref().err().map(|e| e.fault), "core call");
        r
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lease_rules() {
        let mut s = Settings::default();
        s.leases.insert("grid".into(), vec!["grid".into()]);
        s.values.insert("grid".into(), BTreeMap::from([("grid.name".to_string(), json!("Show"))]));
        let args = |k: &str| json!({ "key": k }).as_object().unwrap().clone();
        assert_eq!(s.get("grid", &args("grid.name")).unwrap()["value"], "Show");
        assert_eq!(s.get("grid", &args("grid.port")).unwrap_err().fault, Fault::NotFound);
        assert_eq!(s.get("grid", &args("gridx.name")).unwrap_err().fault, Fault::Denied);
        assert_eq!(s.get("audio", &args("grid.name")).unwrap_err().fault, Fault::Denied);
        assert_eq!(s.get("grid", &args("Grid.Name")).unwrap_err().fault, Fault::InvalidRequest);
    }

    #[test]
    fn node_arguments() {
        let o = |v: Value| v.as_object().unwrap().clone();
        assert!(check_node_args("nodes.list", &o(json!({}))).is_ok());
        assert!(check_node_args("nodes.get", &o(json!({"node_id": "a/b"}))).is_err());
        let node = json!({"id": "cam._ozma._udp.local.", "host": "h", "port": 7331, "role": "display", "hw": "x",
                          "fw_version": "unknown", "proto_version": 1, "camera_streams": []});
        assert!(check_node_args("nodes.upsert", &o(json!({"node": node, "source": "auto-configure"}))).is_ok());
        let mut owned = node.clone();
        owned["api_token"] = json!("t");
        assert!(check_node_args("nodes.upsert", &o(json!({"node": owned, "source": "mdns"}))).is_err());
        assert!(check_node_args("nodes.upsert", &o(json!({"node": node, "source": "api"}))).is_err());
    }
}
