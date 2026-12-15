// SPDX-License-Identifier: AGPL-3.0-only
//! The key store's part of the core contract (`org.ozma.controller.core`
//! major 1), as an [`ozma_capability::host::CoreService`]:
//!
//! | Method | Arguments | Result |
//! |---|---|---|
//! | `secrets.open` | `{lease, operations, ttl_ms?}` or `{key: "controller-identity"\|"mesh-ca", operations: ["sign"], ttl_ms?}` | handle |
//! | `secrets.derive` | `{lease, purpose, operations, ttl_ms?}` | handle |
//! | `secrets.seal` | `{handle, plaintext_b64, aad_b64?}` | `{sealed, algorithm, key_id}` |
//! | `secrets.unseal` | `{handle, sealed, aad_b64?}` | `{plaintext_b64}` |
//! | `secrets.close` | `{handle}` | `{closed}` (proposed contract addition) |
//! | `identity.sign` | `{handle, domain: "scoped", label, payload_b64}` or `{handle, domain: "mesh-node-certificate-v1", node_id, public_key_b64, capabilities, not_after}` | `{signature_b64, key_id, algorithm, domain}` |
//! | `identity.public_keys` | `{}` | `{keys: [{purpose, algorithm, key_id, public_key_b64, current, verify_until?}]}` |
//!
//! A handle result is `{handle, secret, operations, expires_at_ms,
//! algorithm, key_id}`: never key bytes. `lease` is the ID of a `secret`
//! lease in the caller's manifest (the serving generation's, from
//! [`LeaseSource`]); `seal`/`unseal` are allowed on any secret lease (a key
//! is useless for one without the other), `sign` only on core keys, and core
//! keys only for the capabilities in [`CoreKey::allowed_callers`]. Lease
//! names under `core.` are reserved. TTL defaults to 5 min, at most 1 h.

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine;
use ozma_capability::fault::{Fault, FaultError};
use ozma_capability::host::{CoreCall, CoreService};
use ozma_capability::manifest::{Lease, LeaseKind};
use serde_json::{json, Map, Value};

use crate::error::KeyError;
use crate::handles::{Handle, HandleError, HandleTable, Op, Target, DEFAULT_TTL};
use crate::secrets::MAX_SEAL_BYTES;
use crate::signing::{CoreKey, SignDomain};
use crate::store::KeyStore;

pub const CORE_CONTRACT: &str = "org.ozma.controller.core";
pub const METHODS: [&str; 7] = [
    "secrets.open",
    "secrets.derive",
    "secrets.seal",
    "secrets.unseal",
    "secrets.close",
    "identity.sign",
    "identity.public_keys",
];

/// The leases of a capability generation that is serving now.
pub trait LeaseSource: Send + Sync {
    /// `None` when `generation` of `capability` is not the serving one.
    fn leases(&self, capability: &str, generation: u64) -> Option<Vec<Lease>>;
}

/// Fixed leases (tests, in-process use).
#[derive(Debug, Default)]
pub struct StaticLeases(pub std::sync::Mutex<std::collections::HashMap<(String, u64), Vec<Lease>>>);

impl StaticLeases {
    pub fn set(&self, capability: &str, generation: u64, leases: Vec<Lease>) {
        self.0.lock().unwrap().insert((capability.to_string(), generation), leases);
    }

    pub fn remove(&self, capability: &str, generation: u64) {
        self.0.lock().unwrap().remove(&(capability.to_string(), generation));
    }
}

impl LeaseSource for StaticLeases {
    fn leases(&self, capability: &str, generation: u64) -> Option<Vec<Lease>> {
        self.0.lock().unwrap().get(&(capability.to_string(), generation)).cloned()
    }
}

pub struct KeystoreService {
    store: Arc<KeyStore>,
    handles: HandleTable,
    leases: Arc<dyn LeaseSource>,
}

fn bad(m: impl Into<String>) -> FaultError {
    FaultError::new(Fault::InvalidRequest, m)
}

fn key_fault(e: KeyError) -> FaultError {
    match e {
        KeyError::Locked(_) | KeyError::NotInitialised(_) | KeyError::Missing(_) | KeyError::MasterUnavailable(_) => {
            FaultError::new(Fault::Unavailable, e.to_string())
        }
        KeyError::Decrypt(_) | KeyError::Invalid(_) => bad(e.to_string()),
        other => FaultError::new(Fault::Unavailable, other.to_string()),
    }
}

fn handle_fault(e: HandleError) -> FaultError {
    match e {
        HandleError::NotFound => FaultError::new(Fault::NotFound, "unknown, expired or revoked handle"),
        HandleError::OpDenied => FaultError::new(Fault::Denied, "the handle does not allow this operation"),
        HandleError::TooMany => FaultError::new(Fault::ResourceExhausted, "too many open handles"),
    }
}

fn only(args: &Map<String, Value>, keys: &[&str]) -> Result<(), FaultError> {
    match args.keys().find(|k| !keys.contains(&k.as_str())) {
        Some(k) => Err(bad(format!("unknown field {k}"))),
        None => Ok(()),
    }
}

fn s<'a>(args: &'a Map<String, Value>, k: &str, max: usize) -> Result<&'a str, FaultError> {
    args.get(k)
        .and_then(Value::as_str)
        .filter(|v| !v.is_empty() && v.len() <= max)
        .ok_or_else(|| bad(format!("{k} must be a non-empty string of at most {max} bytes")))
}

fn b64_arg(args: &Map<String, Value>, k: &str, required: bool, max: usize) -> Result<Vec<u8>, FaultError> {
    match args.get(k) {
        None if !required => Ok(Vec::new()),
        Some(Value::String(v)) => {
            let raw = B64.decode(v).map_err(|_| bad(format!("{k} is not base64")))?;
            if raw.len() > max {
                return Err(FaultError::new(Fault::ResourceExhausted, format!("{k} exceeds {max} bytes")));
            }
            Ok(raw)
        }
        _ => Err(bad(format!("{k} must be a base64 string"))),
    }
}

fn ops_arg(args: &Map<String, Value>) -> Result<Vec<Op>, FaultError> {
    let list = args.get("operations").and_then(Value::as_array).ok_or_else(|| bad("operations must be a list"))?;
    let ops = list
        .iter()
        .map(|o| o.as_str().and_then(Op::parse).ok_or_else(|| bad("operations: seal, unseal or sign")))
        .collect::<Result<Vec<_>, _>>()?;
    if ops.is_empty() {
        return Err(bad("operations must not be empty"));
    }
    Ok(ops)
}

fn ttl_arg(args: &Map<String, Value>) -> Result<Duration, FaultError> {
    match args.get("ttl_ms") {
        None => Ok(DEFAULT_TTL),
        Some(v) => v.as_u64().filter(|ms| *ms >= 1).map(Duration::from_millis).ok_or_else(|| bad("ttl_ms must be a positive integer")),
    }
}

impl KeystoreService {
    pub fn new(store: Arc<KeyStore>, leases: Arc<dyn LeaseSource>) -> Self {
        Self {
            store,
            handles: HandleTable::new(),
            leases,
        }
    }

    pub fn store(&self) -> &Arc<KeyStore> {
        &self.store
    }

    pub fn handles(&self) -> &HandleTable {
        &self.handles
    }

    /// Revoke a capability's handles when it unregisters (all generations).
    pub fn capability_unregistered(&self, capability: &str) -> usize {
        self.handles.revoke_capability(capability, None)
    }

    fn serving_leases(&self, call: &CoreCall) -> Result<Vec<Lease>, FaultError> {
        let c = &call.caller;
        self.leases.leases(&c.capability, c.generation).ok_or_else(|| {
            self.handles.revoke_capability(&c.capability, None);
            FaultError::new(Fault::Denied, "the calling generation is not serving")
        })
    }

    fn handle(&self, call: &CoreCall, op: Op) -> Result<Handle, FaultError> {
        let c = &call.caller;
        if self.leases.leases(&c.capability, c.generation).is_none() {
            self.handles.revoke_capability(&c.capability, None);
            return Err(handle_fault(HandleError::NotFound));
        }
        let id = s(&call.args, "handle", 64)?;
        self.handles.use_handle(&c.capability, c.generation, id, op).map_err(handle_fault)
    }

    fn handle_view(&self, h: &Handle) -> Result<Value, FaultError> {
        let (secret, algorithm, key_id) = match &h.target {
            Target::Lease { name, purpose, .. } => {
                let k = self.store.secret_key(name, purpose).map_err(key_fault)?;
                (k.name.clone(), k.algorithm().to_string(), k.key_id.clone())
            }
            Target::Key(key) => {
                let pk = self.store.public_key(*key).ok_or_else(|| FaultError::new(Fault::Unavailable, format!("the {} key is not available", key.as_str())))?;
                (key.as_str().to_string(), crate::signing::ED25519.to_string(), crate::jwt_ring::kid(&pk))
            }
        };
        Ok(json!({
            "handle": h.id,
            "secret": secret,
            "operations": h.ops.iter().map(|o| o.as_str()).collect::<Vec<_>>(),
            "expires_at_ms": h.expires_at_ms,
            "algorithm": algorithm,
            "key_id": key_id,
        }))
    }

    fn lease_target(&self, call: &CoreCall, purpose: &str) -> Result<Target, FaultError> {
        let lease_id = s(&call.args, "lease", 128)?;
        let leases = self.serving_leases(call)?;
        let lease = leases
            .iter()
            .find(|l| l.id == lease_id && l.kind == LeaseKind::Secret)
            .ok_or_else(|| FaultError::new(Fault::Denied, format!("no secret lease {lease_id} in the caller's manifest")))?;
        if lease.name.starts_with("core.") {
            return Err(FaultError::new(Fault::Denied, "secret names under core. are reserved"));
        }
        Ok(Target::Lease {
            lease: lease.id.clone(),
            name: lease.name.clone(),
            purpose: purpose.to_string(),
        })
    }

    fn open(&self, call: &CoreCall, derive: bool) -> Result<Value, FaultError> {
        let ops = ops_arg(&call.args)?;
        let ttl = ttl_arg(&call.args)?;
        let target = if derive {
            only(&call.args, &["lease", "purpose", "operations", "ttl_ms"])?;
            let purpose = s(&call.args, "purpose", 64)?;
            if !purpose.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_.:".contains(&b)) {
                return Err(bad("purpose must be [A-Za-z0-9._:-]"));
            }
            self.lease_target(call, purpose)?
        } else if call.args.contains_key("key") {
            only(&call.args, &["key", "operations", "ttl_ms"])?;
            let key = CoreKey::parse(s(&call.args, "key", 64)?).ok_or_else(|| bad("key: controller-identity or mesh-ca"))?;
            self.serving_leases(call)?;
            if !key.allowed_callers().contains(&call.caller.capability.as_str()) {
                return Err(FaultError::new(Fault::Denied, format!("{} signing is limited by local policy", key.as_str())));
            }
            Target::Key(key)
        } else {
            only(&call.args, &["lease", "operations", "ttl_ms"])?;
            self.lease_target(call, "")?
        };
        let allowed: &[Op] = match target {
            Target::Key(_) => &[Op::Sign],
            Target::Lease { .. } => &[Op::Seal, Op::Unseal],
        };
        if let Some(op) = ops.iter().find(|o| !allowed.contains(o)) {
            return Err(FaultError::new(Fault::Denied, format!("{} is not allowed on this secret", op.as_str())));
        }
        let h = self
            .handles
            .open(&call.caller.capability, call.caller.generation, target, ops, ttl)
            .map_err(handle_fault)?;
        match self.handle_view(&h) {
            Ok(v) => Ok(v),
            Err(e) => {
                self.handles.close(&call.caller.capability, call.caller.generation, &h.id);
                Err(e)
            }
        }
    }

    fn lease_key(&self, h: &Handle) -> Result<crate::secrets::SecretKey, FaultError> {
        match &h.target {
            Target::Lease { name, purpose, .. } => self.store.secret_key(name, purpose).map_err(key_fault),
            Target::Key(_) => Err(handle_fault(HandleError::OpDenied)),
        }
    }

    fn seal(&self, call: &CoreCall) -> Result<Value, FaultError> {
        only(&call.args, &["handle", "plaintext_b64", "aad_b64"])?;
        let h = self.handle(call, Op::Seal)?;
        let pt = zeroize::Zeroizing::new(b64_arg(&call.args, "plaintext_b64", true, MAX_SEAL_BYTES)?);
        let aad = b64_arg(&call.args, "aad_b64", false, 4096)?;
        let k = self.lease_key(&h)?;
        let sealed = k.seal(&pt, &aad).map_err(key_fault)?;
        Ok(json!({"sealed": sealed, "algorithm": k.algorithm(), "key_id": k.key_id}))
    }

    fn unseal(&self, call: &CoreCall) -> Result<Value, FaultError> {
        only(&call.args, &["handle", "sealed", "aad_b64"])?;
        let h = self.handle(call, Op::Unseal)?;
        let sealed = s(&call.args, "sealed", 4 * MAX_SEAL_BYTES)?;
        let aad = b64_arg(&call.args, "aad_b64", false, 4096)?;
        let pt = self.lease_key(&h)?.unseal(sealed, &aad).map_err(key_fault)?;
        Ok(json!({"plaintext_b64": B64.encode(&*pt)}))
    }

    fn sign(&self, call: &CoreCall) -> Result<Value, FaultError> {
        let h = self.handle(call, Op::Sign)?;
        let Target::Key(key) = h.target else {
            return Err(handle_fault(HandleError::OpDenied));
        };
        let domain = match s(&call.args, "domain", 64)? {
            "scoped" => {
                only(&call.args, &["handle", "domain", "label", "payload_b64"])?;
                SignDomain::Scoped {
                    capability: call.caller.capability.clone(),
                    label: s(&call.args, "label", 64)?.to_string(),
                    payload: b64_arg(&call.args, "payload_b64", true, MAX_SEAL_BYTES)?,
                }
            }
            "mesh-node-certificate-v1" => {
                only(&call.args, &["handle", "domain", "node_id", "public_key_b64", "capabilities", "not_after"])?;
                let pk: [u8; 32] = b64_arg(&call.args, "public_key_b64", true, 32)?.try_into().map_err(|_| bad("public_key_b64 must be 32 bytes"))?;
                let caps = call
                    .args
                    .get("capabilities")
                    .and_then(Value::as_array)
                    .ok_or_else(|| bad("capabilities must be a list"))?
                    .iter()
                    .map(|c| c.as_str().map(str::to_string).ok_or_else(|| bad("capabilities must be strings")))
                    .collect::<Result<Vec<_>, _>>()?;
                SignDomain::MeshNodeCertificate {
                    node_id: s(&call.args, "node_id", 256)?.to_string(),
                    public_key: pk,
                    capabilities: caps,
                    not_after: call.args.get("not_after").and_then(Value::as_f64).ok_or_else(|| bad("not_after must be a number"))?,
                }
            }
            other => return Err(bad(format!("unknown signing domain {other}"))),
        };
        if domain.key() != key {
            return Err(FaultError::new(Fault::Denied, format!("domain needs the {} key; the handle is for {}", domain.key().as_str(), key.as_str())));
        }
        let sig = self.store.sign(&domain).map_err(key_fault)?;
        let name = match &domain {
            SignDomain::Scoped { capability, label, .. } => SignDomain::scoped_domain(capability, label),
            _ => "mesh-node-certificate-v1".to_string(),
        };
        Ok(json!({"signature_b64": B64.encode(sig.signature), "key_id": sig.key_id, "algorithm": sig.algorithm, "domain": name}))
    }

    fn public_keys(&self) -> Value {
        let now = crate::secrets::now_secs() as i64;
        let keys: Vec<Value> = self
            .store
            .public_keys(now)
            .into_iter()
            .map(|k| {
                let mut v = json!({
                    "purpose": k.purpose, "algorithm": "ed25519", "key_id": k.key_id,
                    "public_key_b64": B64.encode(k.public_key), "current": k.current,
                });
                if let Some(u) = k.verify_until {
                    v["verify_until"] = json!(u);
                }
                v
            })
            .collect();
        json!({ "keys": keys })
    }
}

#[async_trait]
impl CoreService for KeystoreService {
    async fn call(&self, call: CoreCall) -> Result<Value, FaultError> {
        if call.contract != CORE_CONTRACT || call.major != 1 {
            return Err(FaultError::new(Fault::Unsupported, format!("{}/{} is not served", call.contract, call.major)));
        }
        match call.method.as_str() {
            "secrets.open" => self.open(&call, false),
            "secrets.derive" => self.open(&call, true),
            "secrets.seal" => self.seal(&call),
            "secrets.unseal" => self.unseal(&call),
            "secrets.close" => {
                only(&call.args, &["handle"])?;
                let id = s(&call.args, "handle", 64)?;
                Ok(json!({"closed": self.handles.close(&call.caller.capability, call.caller.generation, id)}))
            }
            "identity.sign" => self.sign(&call),
            "identity.public_keys" => {
                only(&call.args, &[])?;
                Ok(self.public_keys())
            }
            other => Err(FaultError::new(Fault::Unsupported, format!("{CORE_CONTRACT}.{other} is not implemented by the key store"))),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::at_rest::KeyPaths;
    use crate::store::KeyStoreOptions;
    use base64::engine::general_purpose::{URL_SAFE, URL_SAFE_NO_PAD};
    use ozma_capability::context::Caller;
    use ozma_capability::manifest::{LeaseAccess, LeaseUse};

    fn lease(id: &str, name: &str, kind: LeaseKind) -> Lease {
        Lease {
            id: id.into(),
            kind,
            name: name.into(),
            use_: LeaseUse::Exclusive,
            share_within: None,
            access: LeaseAccess::ReadWrite,
            egress: None,
        }
    }

    struct Fx {
        _dir: tempfile::TempDir,
        svc: KeystoreService,
        leases: Arc<StaticLeases>,
        paths: KeyPaths,
    }

    fn fx() -> Fx {
        let dir = tempfile::tempdir().unwrap();
        let ctl = dir.path().join("ctl");
        let paths = KeyPaths::for_controller(&ctl);
        // A Python-layout registry with both keys, and an unlocked key_store.py store.
        let master = paths.load_master_key(true).unwrap();
        let (reg, _, _) = crate::registry::create_for_tests(&master).unwrap();
        crate::fsio::write_private(&paths.registry, crate::registry::to_text(&reg).unwrap().as_bytes()).unwrap();
        let mut zk = crate::zk_store::tests::fast_store(&paths.zk_dir);
        let words = zk.init_export().unwrap().words;
        let store = Arc::new(KeyStore::open(paths.clone(), KeyStoreOptions::default()).unwrap());
        assert!(store.zk().unlock_export(&words).unwrap());
        let leases = Arc::new(StaticLeases::default());
        leases.set("cameras", 1, vec![lease("footage-key", "cameras.footage", LeaseKind::Secret), lease("creds", "cameras.recording-backends", LeaseKind::Secret), lease("hls", "cameras/hls", LeaseKind::Storage)]);
        leases.set("mesh-connect", 1, vec![lease("wg-keys", "mesh-connect/wg-keys", LeaseKind::Secret), lease("evil", "core.node-tokens", LeaseKind::Secret)]);
        leases.set("msp-it", 1, vec![]);
        leases.set("grid", 1, vec![]);
        Fx {
            svc: KeystoreService::new(store, leases.clone()),
            leases,
            paths,
            _dir: dir,
        }
    }

    async fn call(svc: &KeystoreService, cap: &str, generation: u64, method: &str, args: Value) -> Result<Value, FaultError> {
        svc.call(CoreCall {
            caller: Caller { capability: cap.into(), generation },
            contract: CORE_CONTRACT.into(),
            major: 1,
            method: method.into(),
            args: args.as_object().unwrap().clone(),
            delegated: None,
        })
        .await
    }

    fn b64(b: &[u8]) -> String {
        B64.encode(b)
    }

    #[tokio::test]
    async fn scope_lease_boundary_and_operations() {
        let f = fx();
        let s = &f.svc;
        let h = call(s, "cameras", 1, "secrets.open", json!({"lease": "creds", "operations": ["seal", "unseal"]})).await.unwrap();
        assert_eq!(h["secret"], "cameras.recording-backends");
        let id = h["handle"].as_str().unwrap();
        let sealed = call(s, "cameras", 1, "secrets.seal", json!({"handle": id, "plaintext_b64": b64(b"s3-secret"), "aad_b64": b64(b"policy-1")})).await.unwrap();
        let back = call(s, "cameras", 1, "secrets.unseal", json!({"handle": id, "sealed": sealed["sealed"], "aad_b64": b64(b"policy-1")})).await.unwrap();
        assert_eq!(back["plaintext_b64"], b64(b"s3-secret"));
        let wrong_aad = call(s, "cameras", 1, "secrets.unseal", json!({"handle": id, "sealed": sealed["sealed"], "aad_b64": b64(b"policy-2")})).await.unwrap_err();
        assert_eq!(wrong_aad.fault, Fault::InvalidRequest);
        // Not a secret lease, not the caller's lease, a reserved name.
        for (cap, lease_id) in [("cameras", "hls"), ("cameras", "wg-keys"), ("mesh-connect", "evil"), ("grid", "creds")] {
            let e = call(s, cap, 1, "secrets.open", json!({"lease": lease_id, "operations": ["seal"]})).await.unwrap_err();
            assert_eq!(e.fault, Fault::Denied, "{cap} {lease_id}");
        }
        // Operations are scoped: seal-only cannot unseal; sign is not a lease operation.
        let so = call(s, "cameras", 1, "secrets.open", json!({"lease": "creds", "operations": ["seal"]})).await.unwrap();
        let e = call(s, "cameras", 1, "secrets.unseal", json!({"handle": so["handle"], "sealed": sealed["sealed"], "aad_b64": b64(b"policy-1")})).await.unwrap_err();
        assert_eq!(e.fault, Fault::Denied);
        let e = call(s, "cameras", 1, "secrets.open", json!({"lease": "creds", "operations": ["sign"]})).await.unwrap_err();
        assert_eq!(e.fault, Fault::Denied);
        // Another secret's handle does not open this ciphertext.
        let other = call(s, "mesh-connect", 1, "secrets.open", json!({"lease": "wg-keys", "operations": ["unseal"]})).await.unwrap();
        let e = call(s, "mesh-connect", 1, "secrets.unseal", json!({"handle": other["handle"], "sealed": sealed["sealed"], "aad_b64": b64(b"policy-1")})).await.unwrap_err();
        assert_eq!(e.fault, Fault::InvalidRequest);
        // Unknown fields are refused.
        let e = call(s, "cameras", 1, "secrets.open", json!({"lease": "creds", "operations": ["seal"], "key_bytes": true})).await.unwrap_err();
        assert_eq!(e.fault, Fault::InvalidRequest);
    }

    #[tokio::test]
    async fn capability_boundary_and_generations() {
        let f = fx();
        let s = &f.svc;
        let h = call(s, "cameras", 1, "secrets.open", json!({"lease": "creds", "operations": ["seal"]})).await.unwrap();
        let id = h["handle"].clone();
        // Another capability presenting the handle: indistinguishable from unknown.
        let e = call(s, "mesh-connect", 1, "secrets.seal", json!({"handle": id, "plaintext_b64": b64(b"x")})).await.unwrap_err();
        assert_eq!(e.fault, Fault::NotFound);
        let e = call(s, "mesh-connect", 1, "secrets.close", json!({"handle": id})).await.unwrap();
        assert_eq!(e["closed"], false, "a foreign close does nothing");
        // A later generation of the same capability: the old handle is gone.
        f.leases.set("cameras", 2, f.leases.leases("cameras", 1).unwrap());
        let e = call(s, "cameras", 2, "secrets.seal", json!({"handle": id, "plaintext_b64": b64(b"x")})).await.unwrap_err();
        assert_eq!(e.fault, Fault::NotFound);
        // Generation 1 stops serving: its handles are revoked on next use.
        f.leases.remove("cameras", 1);
        let e = call(s, "cameras", 1, "secrets.seal", json!({"handle": id, "plaintext_b64": b64(b"x")})).await.unwrap_err();
        assert_eq!(e.fault, Fault::NotFound);
        assert_eq!(s.handles().len(), 0);
        let e = call(s, "cameras", 1, "secrets.open", json!({"lease": "creds", "operations": ["seal"]})).await.unwrap_err();
        assert_eq!(e.fault, Fault::Denied, "a non-serving generation cannot open");
        // Unregister revokes every handle of the capability.
        call(s, "cameras", 2, "secrets.open", json!({"lease": "creds", "operations": ["seal"]})).await.unwrap();
        assert_eq!(s.capability_unregistered("cameras"), 1);
    }

    #[tokio::test]
    async fn ttl_close_and_limits() {
        let f = fx();
        let s = &f.svc;
        let h = call(s, "cameras", 1, "secrets.open", json!({"lease": "creds", "operations": ["seal"], "ttl_ms": 50})).await.unwrap();
        call(s, "cameras", 1, "secrets.seal", json!({"handle": h["handle"], "plaintext_b64": b64(b"x")})).await.unwrap();
        tokio::time::sleep(Duration::from_millis(80)).await;
        let e = call(s, "cameras", 1, "secrets.seal", json!({"handle": h["handle"], "plaintext_b64": b64(b"x")})).await.unwrap_err();
        assert_eq!(e.fault, Fault::NotFound, "expired");
        let long = call(s, "cameras", 1, "secrets.open", json!({"lease": "creds", "operations": ["seal"], "ttl_ms": 86_400_000u64})).await.unwrap();
        let max = crate::handles::MAX_TTL.as_millis() as u64 + 1000;
        let now_ms = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as u64;
        assert!(long["expires_at_ms"].as_u64().unwrap() <= now_ms + max, "TTL capped at 1 h");
        assert_eq!(call(s, "cameras", 1, "secrets.close", json!({"handle": long["handle"]})).await.unwrap()["closed"], true);
        let e = call(s, "cameras", 1, "secrets.seal", json!({"handle": long["handle"], "plaintext_b64": b64(b"x")})).await.unwrap_err();
        assert_eq!(e.fault, Fault::NotFound, "closed");
        for _ in 0..crate::handles::MAX_PER_CAPABILITY {
            call(s, "cameras", 1, "secrets.open", json!({"lease": "creds", "operations": ["seal"]})).await.unwrap();
        }
        let e = call(s, "cameras", 1, "secrets.open", json!({"lease": "creds", "operations": ["seal"]})).await.unwrap_err();
        assert_eq!(e.fault, Fault::ResourceExhausted);
        let e = call(s, "cameras", 1, "secrets.seal", json!({"handle": "sh-0", "plaintext_b64": B64.encode(vec![0u8; MAX_SEAL_BYTES + 1])})).await.unwrap_err();
        assert!(matches!(e.fault, Fault::NotFound | Fault::ResourceExhausted));
    }

    #[tokio::test]
    async fn signing_domains_and_allow_list() {
        let f = fx();
        let s = &f.svc;
        let e = call(s, "grid", 1, "secrets.open", json!({"key": "controller-identity", "operations": ["sign"]})).await.unwrap_err();
        assert_eq!(e.fault, Fault::Denied);
        let e = call(s, "msp-it", 1, "secrets.open", json!({"key": "mesh-ca", "operations": ["sign"]})).await.unwrap_err();
        assert_eq!(e.fault, Fault::Denied, "msp-it may not sign with the mesh CA");
        let e = call(s, "msp-it", 1, "secrets.open", json!({"key": "controller-identity", "operations": ["seal"]})).await.unwrap_err();
        assert_eq!(e.fault, Fault::Denied);
        let h = call(s, "msp-it", 1, "secrets.open", json!({"key": "controller-identity", "operations": ["sign"]})).await.unwrap();
        let sig = call(s, "msp-it", 1, "identity.sign", json!({"handle": h["handle"], "domain": "scoped", "label": "ota-envelope", "payload_b64": b64(b"release")})).await.unwrap();
        assert_eq!(sig["domain"], "ozma-controller-identity-v1/msp-it/ota-envelope");
        let pk = f.svc.store().public_key(CoreKey::ControllerIdentity).unwrap();
        let raw: [u8; 64] = B64.decode(sig["signature_b64"].as_str().unwrap()).unwrap().try_into().unwrap();
        assert!(crate::signing::verify(&pk, &SignDomain::Scoped { capability: "msp-it".into(), label: "ota-envelope".into(), payload: b"release".to_vec() }, &raw));
        assert!(!crate::signing::verify(&pk, &SignDomain::Scoped { capability: "mesh-connect".into(), label: "ota-envelope".into(), payload: b"release".to_vec() }, &raw));
        // The identity handle cannot sign node certificates (mesh CA domain).
        let e = call(s, "msp-it", 1, "identity.sign", json!({"handle": h["handle"], "domain": "mesh-node-certificate-v1", "node_id": "n1", "public_key_b64": b64(&[1u8; 32]), "capabilities": ["hid"], "not_after": 5.0})).await.unwrap_err();
        assert_eq!(e.fault, Fault::Denied);
        let ca = call(s, "mesh-connect", 1, "secrets.open", json!({"key": "mesh-ca", "operations": ["sign"]})).await.unwrap();
        let c = call(s, "mesh-connect", 1, "identity.sign", json!({"handle": ca["handle"], "domain": "mesh-node-certificate-v1", "node_id": "n1", "public_key_b64": b64(&[1u8; 32]), "capabilities": ["hid"], "not_after": 5.0})).await.unwrap();
        let ca_pk = f.svc.store().public_key(CoreKey::MeshCa).unwrap();
        let raw: [u8; 64] = B64.decode(c["signature_b64"].as_str().unwrap()).unwrap().try_into().unwrap();
        let mut msg = b"n1\0".to_vec();
        msg.extend_from_slice(&[1u8; 32]);
        msg.extend_from_slice(b"hid\0");
        msg.extend_from_slice(&5.0f64.to_be_bytes());
        assert!(ozma_crypto::keys::IdentityKeyPair::verify(&msg, &raw, &ca_pk));
        let e = call(s, "mesh-connect", 1, "identity.sign", json!({"handle": ca["handle"], "domain": "mesh-node-certificate-v1", "node_id": "n1\u{0}x", "public_key_b64": b64(&[1u8; 32]), "capabilities": [], "not_after": 5.0})).await.unwrap_err();
        assert_eq!(e.fault, Fault::InvalidRequest);
        let keys = call(s, "grid", 1, "identity.public_keys", json!({})).await.unwrap();
        let purposes: Vec<&str> = keys["keys"].as_array().unwrap().iter().map(|k| k["purpose"].as_str().unwrap()).collect();
        assert_eq!(purposes, vec!["jwt", "controller-identity", "mesh-ca"]);
    }

    #[tokio::test]
    async fn footage_key_comes_from_key_store_py_when_unlocked() {
        let f = fx();
        let s = &f.svc;
        let h = call(s, "cameras", 1, "secrets.derive", json!({"lease": "footage-key", "purpose": "footage", "operations": ["seal", "unseal"]})).await.unwrap();
        assert_eq!(h["algorithm"], "chacha20-poly1305");
        assert_eq!(h["key_id"].as_str().unwrap(), f.svc.store().zk().subkey_id("footage").unwrap());
        f.svc.store().zk().lock();
        let e = call(s, "cameras", 1, "secrets.seal", json!({"handle": h["handle"], "plaintext_b64": b64(b"seg")})).await.unwrap_err();
        assert_eq!(e.fault, Fault::Unavailable, "locked key store");
        let e = call(s, "cameras", 1, "secrets.derive", json!({"lease": "footage-key", "purpose": "footage", "operations": ["seal"]})).await.unwrap_err();
        assert_eq!(e.fault, Fault::Unavailable);
        assert_eq!(s.handles().len(), 1, "a failed open leaves no handle");
        // Other purposes of the same lease come from the root.
        let other = call(s, "cameras", 1, "secrets.derive", json!({"lease": "footage-key", "purpose": "thumbnails", "operations": ["seal"]})).await.unwrap();
        assert_ne!(other["algorithm"], "chacha20-poly1305");
    }

    /// Every response of every method, checked for any encoding of any key.
    #[tokio::test]
    async fn no_handle_api_returns_key_material() {
        let f = fx();
        let s = &f.svc;
        let mut responses = Vec::new();
        let h = call(s, "cameras", 1, "secrets.open", json!({"lease": "creds", "operations": ["seal", "unseal"]})).await.unwrap();
        responses.push(h.clone());
        let d = call(s, "cameras", 1, "secrets.derive", json!({"lease": "footage-key", "purpose": "footage", "operations": ["seal", "unseal"]})).await.unwrap();
        responses.push(d.clone());
        for hh in [&h, &d] {
            let sealed = call(s, "cameras", 1, "secrets.seal", json!({"handle": hh["handle"], "plaintext_b64": b64(b"p")})).await.unwrap();
            responses.push(sealed.clone());
            responses.push(call(s, "cameras", 1, "secrets.unseal", json!({"handle": hh["handle"], "sealed": sealed["sealed"]})).await.unwrap());
        }
        let ih = call(s, "mesh-connect", 1, "secrets.open", json!({"key": "controller-identity", "operations": ["sign"]})).await.unwrap();
        responses.push(ih.clone());
        responses.push(call(s, "mesh-connect", 1, "identity.sign", json!({"handle": ih["handle"], "domain": "scoped", "label": "l", "payload_b64": b64(b"p")})).await.unwrap());
        responses.push(call(s, "mesh-connect", 1, "identity.public_keys", json!({})).await.unwrap());
        responses.push(call(s, "cameras", 1, "secrets.close", json!({"handle": h["handle"]})).await.unwrap());
        for m in ["secrets.open", "secrets.seal", "secrets.unseal", "identity.sign"] {
            if let Err(e) = call(s, "cameras", 1, m, json!({"handle": "sh-x", "lease": "nope", "operations": ["seal"]})).await {
                responses.push(json!({"error": e.to_string()}));
            }
        }
        let store = s.store();
        let mut secrets: Vec<Vec<u8>> = vec![
            store.root().unwrap().key_bytes().to_vec(),
            store.secret_key("cameras.recording-backends", "").unwrap().key_bytes().to_vec(),
            store.secret_key("cameras.footage", "footage").unwrap().key_bytes().to_vec(),
            f.paths.load_master_key(false).unwrap().material().to_vec(),
        ];
        let reg = crate::registry::read(&f.paths.registry).unwrap().unwrap();
        let keys = crate::registry::load_keys(&reg, Some(&f.paths.load_master_key(false).unwrap())).unwrap();
        for k in [keys.controller.unwrap(), keys.mesh_ca.unwrap()] {
            secrets.push(k.private_key_bytes()[..32].to_vec());
        }
        let jwt_env: Value = serde_json::from_slice(&std::fs::read(&f.paths.jwt_key).unwrap()).unwrap();
        secrets.push(crate::at_rest::decrypt_private_key(&jwt_env, crate::at_rest::JWT_KEY_PURPOSE, &f.paths.load_master_key(false).unwrap()).unwrap().to_vec());
        let text = responses.iter().map(Value::to_string).collect::<Vec<_>>().join("\n");
        for k in &secrets {
            for form in [crate::fsio::hex(k), B64.encode(k), URL_SAFE.encode(k), URL_SAFE_NO_PAD.encode(k)] {
                assert!(!text.contains(&form), "a response contains key material");
            }
            // And no 8-byte window of a key in hex.
            for w in k.windows(8) {
                assert!(!text.contains(&crate::fsio::hex(w)));
            }
        }
    }
}
