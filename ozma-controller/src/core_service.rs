// SPDX-License-Identifier: AGPL-3.0-only
//! The core's own contract methods the split-out capabilities call.
//!
//! Only `org.ozma.controller.core` `settings.get` (core contract, settings
//! section): the value of a key under a `setting` resource the caller
//! leases, `denied` outside the lease, `not_found` when unset. Values come
//! from core-local configuration and have revision 1; there is no
//! `settings.set` and no `settings.changed` yet. Every other method is
//! `unsupported`.

use std::collections::BTreeMap;

use async_trait::async_trait;
use ozma_capability::host::{CoreCall, CoreService};
use ozma_capability::{Fault, FaultError};
use serde_json::{json, Value};

pub const CORE_CONTRACT: &str = "org.ozma.controller.core";

/// Settings leases: capability ID → leased settings names, and the values.
#[derive(Debug, Clone, Default)]
pub struct Settings {
    pub leases: BTreeMap<String, Vec<String>>,
    pub values: BTreeMap<String, Value>,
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
    pub fn get(&self, capability: &str, args: &serde_json::Map<String, Value>) -> Result<Value, FaultError> {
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
        match self.values.get(key) {
            Some(v) => Ok(json!({"key": key, "value": v, "revision": 1})),
            None => Err(FaultError::new(Fault::NotFound, format!("{key} is not set"))),
        }
    }
}

pub struct ControllerCore {
    pub settings: Settings,
}

#[async_trait]
impl CoreService for ControllerCore {
    async fn call(&self, call: CoreCall) -> Result<Value, FaultError> {
        if call.contract != CORE_CONTRACT || call.major != 1 {
            return Err(FaultError::new(Fault::Unsupported, format!("{}/{}", call.contract, call.major)));
        }
        match call.method.as_str() {
            "settings.get" => {
                let r = self.settings.get(&call.caller.capability, &call.args);
                tracing::info!(target: "ozma_controller::audit", capability = %call.caller.capability,
                    generation = call.caller.generation, method = "settings.get",
                    key = ?call.args.get("key"), outcome = ?r.as_ref().err().map(|e| e.fault), "core call");
                r
            }
            other => Err(FaultError::new(Fault::Unsupported, format!("core method {other} is not implemented"))),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lease_rules() {
        let mut s = Settings::default();
        s.leases.insert("grid".into(), vec!["grid".into()]);
        s.values.insert("grid.name".into(), json!("Show"));
        let args = |k: &str| json!({ "key": k }).as_object().unwrap().clone();
        assert_eq!(s.get("grid", &args("grid.name")).unwrap()["value"], "Show");
        assert_eq!(s.get("grid", &args("grid.port")).unwrap_err().fault, Fault::NotFound);
        assert_eq!(s.get("grid", &args("gridx.name")).unwrap_err().fault, Fault::Denied);
        assert_eq!(s.get("audio", &args("grid.name")).unwrap_err().fault, Fault::Denied);
        assert_eq!(s.get("grid", &args("Grid.Name")).unwrap_err().fault, Fault::InvalidRequest);
    }
}
