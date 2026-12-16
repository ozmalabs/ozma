// SPDX-License-Identifier: AGPL-3.0-only
//! The core contract `org.ozma.controller.core` 1.6 as data (C7/C6.1).
//!
//! * [`schema`]: `capabilities/core/contract.schema.json` (embedded copy,
//!   `capabilities/core/PROVENANCE.md`), compiled per definition on first
//!   use. Every core call's arguments are checked against
//!   `rpc.<method>.request` before dispatch (`invalid_request` otherwise);
//!   tests check answers against `rpc.<method>.response`.
//! * [`METHODS`]: every operation the core serves, with the minor that gave
//!   it its current form and its caller rule: any capability that lists it
//!   in `requires[].methods` (the host already denies the others), or the
//!   contract's local allow-list (A4-GRANT, core policy keyed by capability
//!   ID), or `admin` on behalf of a request.
//! * [`TRANSITIONAL`]: core methods only the legacy capability may call
//!   while it is the core's client (C6).

use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};

use ozma_capability::{Fault, FaultError};
use serde_json::{json, Map, Value};

/// The contract schema (core minor 6).
pub const SCHEMA_JSON: &str = include_str!("../capabilities/core/contract.schema.json");

/// C8's proposed additive delta (`mdns.browse`, `mdns.service_changed`,
/// x-ozma-minor 6), merged into [`SCHEMA_JSON`]'s definitions until the
/// generator adopts it (`gate/C8-RESULTS.md`, *Contract delta*).
pub const MDNS_DELTA_JSON: &str = include_str!("../capabilities/core/mdns-delta.schema.json");

/// The core contract minor this core serves.
pub const CORE_MINOR: u32 = 6;

/// Proposed delta C42-STREAMED-SEAL (C4.2): the streamed forms of
/// `secrets.seal` and `secrets.unseal`, as `rpc-stream.<method>.request`
/// and `.response` definitions merged beside the contract's own. Not part
/// of the generated contract copy (which stays byte-identical).
pub const STREAMED_DELTA_JSON: &str = include_str!("../capabilities/core-delta/c42-streamed-seal.schema.json");

/// Core methods that take a streamed request body, besides `nodes.http`
/// (whose streamed form is in the contract): checked against
/// `rpc-stream.<method>.request`.
pub const STREAMED_DELTA_METHODS: &[&str] = &["secrets.seal", "secrets.unseal"];

/// Who may call an operation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Callers {
    /// Any capability that requires the method (the host checks `requires`).
    Any,
    /// The contract's local allow-list (A4-GRANT).
    Only(&'static [&'static str]),
    /// An allow-list, and `on_behalf_of` a request whose principal holds
    /// `admin` (KEY-BACKUP-BLOB).
    AdminOnBehalf(&'static [&'static str]),
}

impl Callers {
    pub fn allows(self, capability: &str) -> bool {
        match self {
            Callers::Any => true,
            Callers::Only(l) | Callers::AdminOnBehalf(l) => l.contains(&capability),
        }
    }
}

/// One operation of the core contract.
#[derive(Debug, Clone, Copy)]
pub struct Operation {
    pub method: &'static str,
    /// The minor that gave the method its current form (`x-ozma-minor`).
    pub minor: u32,
    pub callers: Callers,
}

const fn op(method: &'static str, minor: u32, callers: Callers) -> Operation {
    Operation { method, minor, callers }
}

/// The legacy capability (main.py), the core's client until C6.
pub const LEGACY: &str = crate::legacy::LEGACY_ID;

/// Every operation of the contract, from `contract.md` *Operations*.
pub const METHODS: &[Operation] = &[
    op("audit.append", 0, Callers::Any),
    op("sessions.create", 5, Callers::Only(&["identity-services"])),
    op("sessions.get", 0, Callers::Any),
    op("capabilities.get", 0, Callers::Any),
    op("capabilities.list", 0, Callers::Any),
    op("controller.info", 1, Callers::Any),
    op("extensions.register", 1, Callers::Any),
    op("extensions.unregister", 0, Callers::Any),
    op("focus.activate", 1, Callers::Any),
    op("focus.active", 0, Callers::Any),
    op("focus.route_current", 3, Callers::Only(&["input"])),
    op("focus.set_scenario", 1, Callers::Any),
    op("nodes.credential.open", 1, Callers::Any),
    op("nodes.credential.revoke", 1, Callers::Any),
    op("nodes.get", 0, Callers::Any),
    op("nodes.http", 4, Callers::Any),
    op("nodes.list", 0, Callers::Any),
    op("nodes.remove", 0, Callers::Only(&["discovery", LEGACY])),
    op("nodes.update_audio_ports", 4, Callers::Only(&["audio"])),
    op("nodes.update_display_outputs", 3, Callers::Only(&["nodes-proxy"])),
    op("nodes.upsert", 0, Callers::Only(&["discovery", LEGACY])),
    op("resources.clear_owner", 0, Callers::Any),
    op("resources.get_owner", 0, Callers::Any),
    op("resources.set_owner", 0, Callers::Any),
    op("identity.public_keys", 4, Callers::Any),
    op("identity.rotate_mesh_ca", 4, Callers::Only(&["mesh-connect"])),
    op("identity.set_mesh_ca_overlap", 4, Callers::Only(&["mesh-connect"])),
    // Per domain: the key store checks the handle's key (msp-it and
    // mesh-connect for the controller identity and mesh CAs,
    // identity-services for `jwt` / `oidc-id-token-v1` only).
    op("identity.sign", 5, Callers::Only(&["msp-it", "mesh-connect", "identity-services"])),
    op("keys.backup_blob.export", 4, Callers::AdminOnBehalf(&["mesh-connect"])),
    op("keys.backup_blob.import", 4, Callers::AdminOnBehalf(&["mesh-connect"])),
    // C8 (DISC-MDNS-CORE), proposed minor 6: served by the core's mDNS
    // when it runs (`unavailable` otherwise).
    op("mdns.browse", 6, Callers::Any),
    op("secrets.close", 3, Callers::Any),
    op("secrets.derive", 4, Callers::Any),
    op("secrets.mac", 4, Callers::Any),
    op("secrets.open", 4, Callers::Any),
    op("secrets.seal", 4, Callers::Any),
    op("secrets.unseal", 4, Callers::Any),
    op("settings.get", 0, Callers::Any),
    op("settings.set", 0, Callers::Any),
    op("users.authenticate", 0, Callers::Only(&["remote-access", "media"])),
    op("users.find", 0, Callers::Any),
    op("users.get", 0, Callers::Any),
];

/// Core methods outside the contract that only the legacy capability may
/// call, while main.py is a client of the core (C6):
/// `legacy.audit.append` (main.py's
/// `AuditLogger` writing through the core, the single audit writer).
pub const TRANSITIONAL: &[&str] = &["legacy.audit.append"];

pub fn operation(method: &str) -> Option<&'static Operation> {
    METHODS.iter().find(|o| o.method == method)
}

/// Compiled validators per `$defs` name.
pub struct Schema {
    defs: Map<String, Value>,
    cache: Mutex<HashMap<String, Arc<jsonschema::Validator>>>,
}

impl Schema {
    fn new() -> Self {
        let v: Value = serde_json::from_str(SCHEMA_JSON).expect("embedded contract.schema.json");
        let mut defs = v["$defs"].as_object().cloned().unwrap_or_default();
        for (source, name) in [
            (MDNS_DELTA_JSON, "mdns-delta.schema.json"),
            (STREAMED_DELTA_JSON, "C42 delta"),
        ] {
            let delta: Value = serde_json::from_str(source).expect(name);
            for (k, d) in delta["$defs"].as_object().cloned().unwrap_or_default() {
                assert!(defs.insert(k.clone(), d).is_none(), "duplicate core definition: {k}");
            }
        }
        Schema {
            defs,
            cache: Mutex::new(HashMap::new()),
        }
    }

    pub fn has(&self, def: &str) -> bool {
        self.defs.contains_key(def)
    }

    pub fn def(&self, def: &str) -> Option<&Value> {
        self.defs.get(def)
    }

    fn validator(&self, def: &str) -> Option<Arc<jsonschema::Validator>> {
        if !self.has(def) {
            return None;
        }
        if let Some(v) = self.cache.lock().unwrap_or_else(|e| e.into_inner()).get(def) {
            return Some(v.clone());
        }
        let schema = json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$defs": Value::Object(self.defs.clone()),
            "$ref": format!("#/$defs/{}", def.replace('~', "~0").replace('/', "~1")),
        });
        let v = Arc::new(jsonschema::validator_for(&schema).expect("contract schema compiles"));
        self.cache.lock().unwrap_or_else(|e| e.into_inner()).insert(def.to_string(), v.clone());
        Some(v)
    }

    /// `None` when the schema has no such definition.
    pub fn check(&self, def: &str, value: &Value) -> Option<Result<(), String>> {
        let v = self.validator(def)?;
        Some(v.validate(value).map_err(|e| format!("{e} at {}", e.instance_path())))
    }

    /// The request rule: a method's arguments must match its request
    /// schema.
    pub fn check_request(&self, method: &str, args: &Map<String, Value>) -> Result<(), FaultError> {
        match self.check(&format!("rpc.{method}.request"), &Value::Object(args.clone())) {
            Some(Err(e)) => Err(FaultError::new(Fault::InvalidRequest, format!("{method}: {e}"))),
            _ => Ok(()),
        }
    }
}

impl Schema {
    /// The request rule for a call with a streamed body: `nodes.http` keeps
    /// its contract schema; the C42 methods use their streamed form.
    pub fn check_streamed_request(&self, method: &str, args: &Map<String, Value>) -> Result<(), FaultError> {
        if !STREAMED_DELTA_METHODS.contains(&method) {
            return self.check_request(method, args);
        }
        match self.check(&format!("rpc-stream.{method}.request"), &Value::Object(args.clone())) {
            Some(Err(e)) => Err(FaultError::new(Fault::InvalidRequest, format!("{method} (streamed): {e}"))),
            _ => Ok(()),
        }
    }
}

pub fn schema() -> &'static Schema {
    static S: OnceLock<Schema> = OnceLock::new();
    S.get_or_init(Schema::new)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_operation_has_request_and_response_schemas() {
        for o in METHODS {
            assert!(schema().has(&format!("rpc.{}.request", o.method)), "{}", o.method);
            assert!(schema().has(&format!("rpc.{}.response", o.method)), "{}", o.method);
        }
        let ops: Vec<&str> = schema()
            .defs
            .keys()
            .filter_map(|k| k.strip_prefix("rpc.")?.strip_suffix(".request"))
            .collect();
        for m in ops {
            assert!(operation(m).is_some(), "schema operation {m} missing from METHODS");
        }
    }

    #[test]
    fn requests_are_checked() {
        let args = |v: Value| v.as_object().unwrap().clone();
        assert!(schema().check_request("nodes.get", &args(json!({"node_id": "n1"}))).is_ok());
        assert_eq!(schema().check_request("nodes.get", &args(json!({"node_id": ".."}))).unwrap_err().fault, Fault::InvalidRequest);
        assert!(schema().check_request("nodes.get", &args(json!({"node_id": "n", "x": 1}))).is_err());
        assert!(schema().check_request("settings.set", &args(json!({"key": "grid.name", "value": {"a": 1}}))).is_ok());
    }

    #[test]
<<<<<<< HEAD
    fn the_mdns_delta_is_additive_and_checked() {
        let base: Value = serde_json::from_str(SCHEMA_JSON).unwrap();
        let delta: Value = serde_json::from_str(MDNS_DELTA_JSON).unwrap();
        for k in delta["$defs"].as_object().unwrap().keys() {
            assert!(base["$defs"].get(k).is_none(), "{k} is already in the contract");
        }
        let args = |v: Value| v.as_object().unwrap().clone();
        let ok = |v: Value| schema().check_request("mdns.browse", &args(v)).is_ok();
        assert!(ok(json!({"service_type": "_ozma-ctrl._tcp.local."})));
        assert!(ok(json!({"service_type": "_ozma._udp.local", "timeout_ms": 5000, "watch": true})));
        assert!(!ok(json!({"service_type": "_ozma-ctrl._tcp.example."})));
        assert!(!ok(json!({"service_type": "ozma._tcp.local."})));
        assert!(!ok(json!({"service_type": "_ozma._udp.local.", "timeout_ms": 20000})));
        assert!(!ok(json!({"service_type": "_ozma._udp.local.", "x": 1})));
        let ev = json!({"service_type": "_ozma-ctrl._tcp.local.", "instance": "p._ozma-ctrl._tcp.local.", "change": "added",
                        "service": {"instance": "p._ozma-ctrl._tcp.local.", "host": "p.local.", "port": 7380, "addresses": ["192.0.2.1"], "txt": {"k": "v", "f": null}}});
        assert!(schema().check("event.org.ozma.controller.core.mdns.service_changed", &ev).unwrap().is_ok());
=======
    fn streamed_seal_requests_are_checked_against_the_delta() {
        let args = |v: Value| v.as_object().unwrap().clone();
        let h = "sh-0123456789abcdef0123456789abcdef";
        assert!(schema().check_streamed_request("secrets.seal", &args(json!({"handle": h, "content_length": 5}))).is_ok());
        assert!(schema().check_streamed_request("secrets.seal", &args(json!({"handle": h}))).is_err(), "content_length required");
        assert!(schema().check_streamed_request("secrets.seal", &args(json!({"handle": h, "content_length": 5, "plaintext_b64": ""}))).is_err());
        assert!(schema().check_streamed_request("secrets.seal", &args(json!({"handle": h, "content_length": 5, "usage": "mac-key"}))).is_err());
        assert!(schema().check_streamed_request("secrets.unseal", &args(json!({"handle": h, "content_length": 5, "aad_b64": ""}))).is_ok());
        assert!(schema().check_streamed_request("secrets.unseal", &args(json!({"handle": h, "sealed": "x", "content_length": 1}))).is_err());
        // Inline forms unchanged.
        assert!(schema().check_request("secrets.seal", &args(json!({"handle": h, "content_length": 5}))).is_err());
        assert!(schema().check_request("secrets.seal", &args(json!({"handle": h, "plaintext_b64": ""}))).is_ok());
        // The delta's limits are the key store's.
        let max = |d: &str| schema().def(d).unwrap()["properties"]["content_length"]["maximum"].as_u64().unwrap();
        assert_eq!(max("rpc-stream.secrets.seal.request"), ozma_controller_keystore::stream::MAX_STREAM_BYTES);
        assert_eq!(max("rpc-stream.secrets.unseal.request"), ozma_controller_keystore::stream::MAX_STREAM_SEALED_BYTES);
        // The contract copy itself is unchanged by the merge.
        assert!(!SCHEMA_JSON.contains("rpc-stream."));
>>>>>>> controller-migration/c4-2-streamed-seal
    }
}
