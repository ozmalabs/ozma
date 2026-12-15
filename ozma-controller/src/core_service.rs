// SPDX-License-Identifier: AGPL-3.0-only
//! The core's own contract methods the split-out capabilities call.
//!
//! * `settings.get` (core contract, settings section): the value of a key
//!   under a `setting` resource the caller leases, `denied` outside the
//!   lease, `not_found` when unset. Values come from core-local
//!   configuration (`capabilities.<id>.settings`) and have revision 1;
//!   there is no `settings.set` and no `settings.changed` yet.
//! * every other method goes to the core services ([`crate::core_auth`]):
//!   `nodes.*` and `focus.*` on the core's own registry (C2, C3; INT-1
//!   replaced B6's bridge to main.py's `AppState`), `secrets.*` and
//!   `identity.*` (C4), `users.*` (C1).
//!
//! [`ControllerCore::bridge`] still reaches the legacy launcher on the
//! core-only control path [`BRIDGE_PATH`], for one method:
//! `legacy.events.put` puts an event the core forwards onto main.py's
//! `state.events` (`ozma_legacy_capability.py`, `core_bridge`).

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

pub struct ControllerCore {
    pub settings: Settings,
    /// The host, set after it is built (it owns this service).
    pub host: Arc<OnceLock<Host>>,
    /// Every method this service does not serve.
    pub fallback: Arc<dyn CoreService>,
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
        if call.method != "settings.get" {
            return self.fallback.call(call).await;
        }
        let caller = call.caller.capability.as_str();
        let r = self.settings.get(caller, &call.args);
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
}
