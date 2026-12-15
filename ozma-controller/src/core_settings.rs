// SPDX-License-Identifier: AGPL-3.0-only
//! Core settings (C7): `settings.get`, `settings.set` and
//! `settings.changed` (core contract *settings*, SETTINGS-KEY-NAMESPACE).
//!
//! * Keys are `<lease name>.<name>` under a `setting` lease of the caller's
//!   serving manifest; the lease name is the capability ID for its own
//!   settings. A key belongs to the namespace of the lease that names its
//!   first segment(s): `get` needs any `setting` lease covering it, `set` a
//!   `read-write` one, otherwise `denied`.
//! * A call made `on_behalf_of` a request writes only with `write` or
//!   `admin` among that request's scopes (A4 authority: the principal's
//!   scopes apply); a read-scoped user cannot change settings through a
//!   capability.
//! * Values are any JSON. The object form replaces the whole value (no
//!   merge), so a group changes atomically with one revision and one
//!   `settings.changed`.
//! * The store is `<state>/core/settings.json` (0600, atomic replace), the
//!   value, revision and writer per key. Revisions start at 1 on the first
//!   write; `expected_revision` is compare-and-set, `0` meaning "unset".
//! * Operator values: the core-local configuration
//!   (`capabilities.<id>.settings`) and the legacy environment the
//!   capability contracts name as the key's source ([`legacy_values`]) are
//!   read through with revision 0 while the store holds no value for the
//!   key; the first `settings.set` stores a value of the store's own.
//! * `settings.changed` `{key, revision}` is published on the core bus
//!   (fan-out to every subscriber), never with the value.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use ozma_capability::context::Delegated;
use ozma_capability::manifest::{Lease, LeaseAccess, LeaseKind};
use ozma_capability::scopes::Scope;
use ozma_capability::{Fault, FaultError};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};

pub const TOPIC_SETTINGS_CHANGED: &str = "org.ozma.controller.core.settings.changed";
const STATE_VERSION: u64 = 1;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Entry {
    pub value: Value,
    pub revision: u64,
    /// The capability (or `operator`) that wrote it last.
    pub writer: String,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct StateFile {
    version: u64,
    keys: BTreeMap<String, Entry>,
}

/// Setting leases of a caller: `(name, read-write)`.
pub fn setting_leases(resources: &[Lease]) -> Vec<(String, bool)> {
    resources
        .iter()
        .filter(|l| l.kind == LeaseKind::Setting)
        .map(|l| (l.name.clone(), l.access == LeaseAccess::ReadWrite))
        .collect()
}

fn covers(lease: &str, key: &str) -> bool {
    key.strip_prefix(lease).is_some_and(|rest| rest.starts_with('.') && rest.len() > 1)
}

/// The settings store.
pub struct SettingsStore {
    path: Option<PathBuf>,
    keys: Mutex<BTreeMap<String, Entry>>,
    /// Operator values (read-through, revision 0).
    operator: BTreeMap<String, Value>,
}

impl SettingsStore {
    /// Open `<state_dir>/core/settings.json` (created on the first write).
    pub fn open(state_dir: &Path, operator: BTreeMap<String, Value>) -> anyhow::Result<Self> {
        let path = state_dir.join("core").join("settings.json");
        let keys = match std::fs::read(&path) {
            Ok(bytes) => {
                let f: StateFile = serde_json::from_slice(&bytes)
                    .map_err(|e| anyhow::anyhow!("{}: {e}", path.display()))?;
                if f.version != STATE_VERSION {
                    anyhow::bail!("{}: unsupported version {}", path.display(), f.version);
                }
                f.keys
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => BTreeMap::new(),
            Err(e) => return Err(anyhow::anyhow!("{}: {e}", path.display())),
        };
        Ok(Self {
            path: Some(path),
            keys: Mutex::new(keys),
            operator,
        })
    }

    /// An in-memory store (tests).
    pub fn in_memory(operator: BTreeMap<String, Value>) -> Self {
        Self {
            path: None,
            keys: Mutex::new(BTreeMap::new()),
            operator,
        }
    }

    fn save(&self, keys: &BTreeMap<String, Entry>) -> std::io::Result<()> {
        let Some(path) = &self.path else { return Ok(()) };
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let bytes = serde_json::to_vec_pretty(&StateFile {
            version: STATE_VERSION,
            keys: keys.clone(),
        })?;
        ozma_controller_core::nodes::store::atomic_write(path, &bytes, 0o600)
    }

    fn authorize(leases: &[(String, bool)], capability: &str, key: &str, write: bool) -> Result<(), FaultError> {
        let lease = leases.iter().find(|(n, _)| covers(n, key));
        match lease {
            None => Err(FaultError::new(Fault::Denied, format!("{capability} leases no setting covering {key}"))),
            Some((n, false)) if write => Err(FaultError::new(Fault::Denied, format!("setting lease {n} is read-only"))),
            Some(_) => Ok(()),
        }
    }

    /// `settings.get`.
    pub fn get(&self, capability: &str, leases: &[(String, bool)], args: &Map<String, Value>) -> Result<Value, FaultError> {
        let key = args.get("key").and_then(Value::as_str).unwrap_or_default();
        Self::authorize(leases, capability, key, false)?;
        if let Some(e) = self.keys.lock().unwrap_or_else(|e| e.into_inner()).get(key) {
            return Ok(json!({"key": key, "value": e.value, "revision": e.revision}));
        }
        match self.operator.get(key) {
            Some(v) => Ok(json!({"key": key, "value": v, "revision": 0})),
            None => Err(FaultError::new(Fault::NotFound, format!("{key} is not set"))),
        }
    }

    /// `settings.set`: the new revision, and `settings.changed` to publish.
    pub fn set(
        &self,
        capability: &str,
        leases: &[(String, bool)],
        delegated: Option<&Delegated>,
        args: &Map<String, Value>,
    ) -> Result<(Value, Map<String, Value>), FaultError> {
        let key = args.get("key").and_then(Value::as_str).unwrap_or_default().to_string();
        Self::authorize(leases, capability, &key, true)?;
        if let Some(d) = delegated {
            if !d.scopes.iter().any(|s| matches!(s, Scope::Write | Scope::Admin)) {
                return Err(FaultError::new(Fault::Denied, "settings.set on behalf of a request needs write or admin"));
            }
        }
        let value = args.get("value").cloned().unwrap_or(Value::Null);
        let expected = args.get("expected_revision").and_then(Value::as_u64);
        let mut keys = self.keys.lock().unwrap_or_else(|e| e.into_inner());
        let current = keys.get(&key).map(|e| e.revision).unwrap_or(0);
        if let Some(exp) = expected {
            if exp != current {
                return Err(FaultError::new(Fault::Conflict, format!("{key} is at revision {current}, not {exp}")));
            }
        }
        let revision = current + 1;
        let previous = keys.insert(
            key.clone(),
            Entry {
                value,
                revision,
                writer: capability.to_string(),
            },
        );
        if let Err(e) = self.save(&keys) {
            match previous {
                Some(p) => keys.insert(key.clone(), p),
                None => keys.remove(&key),
            };
            return Err(FaultError::new(Fault::Unavailable, format!("settings not saved: {e}")));
        }
        let mut changed = Map::new();
        changed.insert("key".into(), json!(key));
        changed.insert("revision".into(), json!(revision));
        Ok((json!({"revision": revision}), changed))
    }
}

fn env(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|v| !v.trim().is_empty())
}

fn env_bool(name: &str) -> Option<bool> {
    env(name).map(|v| matches!(v.to_lowercase().as_str(), "1" | "true" | "yes" | "on"))
}

fn env_int(name: &str) -> Option<i64> {
    env(name).and_then(|v| v.trim().parse().ok())
}

/// Legacy sources the capability contracts document per key (`Config`
/// fields from the environment, `idp_config.json`), read through while the
/// store holds no value. Only keys whose legacy source is set (or has a
/// documented default) appear.
pub fn legacy_values(controller_dir: &Path) -> BTreeMap<String, Value> {
    let mut v = BTreeMap::new();
    let mut put = |k: &str, val: Option<Value>| {
        if let Some(val) = val {
            v.insert(k.to_string(), val);
        }
    };
    // grid (`Config.grid_name`, `Config.grid_port`).
    put("grid.name", env("OZMA_GRID_NAME").map(Value::from));
    put("grid.port", env_int("OZMA_GRID_PORT").map(Value::from));
    // audio (`Config.audio_enabled`).
    put("audio.enabled", env_bool("OZMA_AUDIO").or(Some(true)).map(Value::from));
    // discovery (`Config` mDNS fields; API port and origin come from
    // `controller.info`).
    put("discovery.node_port", env_int("OZMA_NODE_PORT").map(Value::from));
    // observability.supervisor (`OZMA_SUPERVISOR_STATUS_URL`; the token is
    // a sealed member the operator stores, never read through in plain).
    put(
        "observability.supervisor",
        env("OZMA_SUPERVISOR_STATUS_URL").map(|u| json!({"status_url": u})),
    );
    // cameras (`OZMA_FRIGATE_URL`, default `http://localhost:5000`).
    put("cameras.frigate_url", Some(Value::from(env("OZMA_FRIGATE_URL").unwrap_or_else(|| "http://localhost:5000".into()))));
    // voice (`Config.transcription_enabled`, `OZMA_VOICE_CONFIG_PATH`,
    // `OZMA_MOVIE_WATCH_PRINCIPAL_USER_ID`).
    put("voice.transcription_enabled", env_bool("OZMA_TRANSCRIPTION").or(Some(false)).map(Value::from));
    put("voice.config_path", env("OZMA_VOICE_CONFIG_PATH").map(Value::from));
    put("voice.movie_watch_principal", env("OZMA_MOVIE_WATCH_PRINCIPAL_USER_ID").map(Value::from));
    // video-streams (`OZMA_STREAM_CODEC`, `OZMA_WEBRTC_ICE_SERVERS`,
    // `OZMA_FFMPEG`, `OZMA_FFPROBE`).
    put("video-streams.stream_codec", env("OZMA_STREAM_CODEC").map(Value::from));
    put("video-streams.webrtc_ice_servers", env("OZMA_WEBRTC_ICE_SERVERS").map(Value::from));
    put("video-streams.ffmpeg", env("OZMA_FFMPEG").map(Value::from));
    put("video-streams.ffprobe", env("OZMA_FFPROBE").map(Value::from));
    // remote-access (`Config.ssh_bastion_*`).
    put(
        "remote-access.ssh_bastion",
        Some(json!({
            "enabled": env_bool("OZMA_SSH_BASTION").unwrap_or(false),
            "port": env_int("OZMA_SSH_BASTION_PORT").unwrap_or(2222),
        })),
    );
    // mesh-connect.turn and .mesh_ca (`Config.turn_*`, `mesh_ca_validity_days`;
    // the TURN secret is sealed at the settings import, never read through).
    put(
        "mesh-connect.turn",
        env("OZMA_TURN_SERVERS").map(|servers| {
            json!({
                "servers": servers,
                "ttl_seconds": env_int("OZMA_TURN_TTL_SECONDS").unwrap_or(3600),
                "realm": env("OZMA_TURN_REALM").unwrap_or_else(|| "ozma".into()),
                "profile": env("OZMA_TURN_CREDENTIAL_PROFILE").unwrap_or_else(|| "coturn-rest".into()),
            })
        }),
    );
    put(
        "mesh-connect.mesh_ca",
        Some(json!({"validity_days": env_int("OZMA_MESH_CA_VALIDITY_DAYS").unwrap_or(90)})),
    );
    // identity-services.idp (`OZMA_IDP` and `OZMA_AUTH`, `idp_config.json`).
    let idp_cfg: Value = std::fs::read_to_string(controller_dir.join("idp_config.json"))
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or(Value::Null);
    let mut idp = Map::new();
    idp.insert(
        "enabled".into(),
        json!(env_bool("OZMA_IDP").unwrap_or(false) && env_bool("OZMA_AUTH").unwrap_or(false)),
    );
    if let Some(u) = idp_cfg.get("issuer_url").and_then(Value::as_str) {
        idp.insert("issuer_url".into(), json!(u));
    }
    if let Some(t) = idp_cfg.get("session_ttl_seconds").and_then(Value::as_u64) {
        idp.insert("session_ttl_seconds".into(), json!(t));
    }
    put("identity-services.idp", Some(Value::Object(idp)));
    // identity-services.vaultwarden (`Config.vaultwarden_*`; the admin token
    // is a sealed member, never read through in plain).
    put(
        "identity-services.vaultwarden",
        Some(json!({
            "enabled": env_bool("OZMA_VAULTWARDEN").unwrap_or(false),
            "data_dir": env("OZMA_VAULTWARDEN_DATA").unwrap_or_default(),
            "port": env_int("OZMA_VAULTWARDEN_PORT").unwrap_or(8222),
        })),
    );
    v
}

#[cfg(test)]
mod tests {
    use super::*;
    use ozma_capability::context::{Principal, PrincipalId, PrincipalKind};

    fn args(v: Value) -> Map<String, Value> {
        v.as_object().unwrap().clone()
    }

    fn delegated(scopes: Vec<Scope>) -> Delegated {
        Delegated {
            principal: Principal {
                kind: PrincipalKind::User,
                id: PrincipalId::new("u1").unwrap(),
            },
            scopes,
            session: None,
            auth_method: None,
        }
    }

    #[test]
    fn namespaces_revisions_and_persistence() {
        let dir = tempfile::tempdir().unwrap();
        let op = BTreeMap::from([("grid.name".to_string(), json!("Show"))]);
        let s = SettingsStore::open(dir.path(), op.clone()).unwrap();
        let ro = vec![("grid".to_string(), false)];
        let rw = vec![("power-devices".to_string(), true)];
        // Read-through operator value at revision 0.
        assert_eq!(s.get("grid", &ro, &args(json!({"key": "grid.name"}))).unwrap()["revision"], 0);
        assert_eq!(s.get("grid", &ro, &args(json!({"key": "grid.port"}))).unwrap_err().fault, Fault::NotFound);
        assert_eq!(s.get("grid", &ro, &args(json!({"key": "gridx.name"}))).unwrap_err().fault, Fault::Denied);
        assert_eq!(s.get("grid", &ro, &args(json!({"key": "grid"}))).unwrap_err().fault, Fault::Denied);
        assert_eq!(s.set("grid", &ro, None, &args(json!({"key": "grid.name", "value": 1}))).unwrap_err().fault, Fault::Denied);
        // Object form, compare-and-set, events without the value.
        let ups = json!({"config": {"a": 1}});
        let (r, ev) = s.set("power-devices", &rw, None, &args(json!({"key": "power-devices.ups", "value": ups, "expected_revision": 0}))).unwrap();
        assert_eq!(r, json!({"revision": 1}));
        assert_eq!(Value::Object(ev), json!({"key": "power-devices.ups", "revision": 1}));
        let stale = s.set("power-devices", &rw, None, &args(json!({"key": "power-devices.ups", "value": 2, "expected_revision": 0})));
        assert_eq!(stale.unwrap_err().fault, Fault::Conflict);
        let read = delegated(vec![Scope::Read]);
        let e = s.set("power-devices", &rw, Some(&read), &args(json!({"key": "power-devices.ups", "value": 2})));
        assert_eq!(e.unwrap_err().fault, Fault::Denied);
        let write = delegated(vec![Scope::Write]);
        s.set("power-devices", &rw, Some(&write), &args(json!({"key": "power-devices.ups", "value": {"config": {"b": 2}}}))).unwrap();
        drop(s);
        let s = SettingsStore::open(dir.path(), op).unwrap();
        let v = s.get("power-devices", &rw, &args(json!({"key": "power-devices.ups"}))).unwrap();
        assert_eq!(v, json!({"key": "power-devices.ups", "value": {"config": {"b": 2}}, "revision": 2}));
        let mode = std::fs::metadata(dir.path().join("core/settings.json")).unwrap();
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(mode.permissions().mode() & 0o777, 0o600);
    }
}
