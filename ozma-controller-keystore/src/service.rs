// SPDX-License-Identifier: AGPL-3.0-only
//! The key store's part of the core contract (`org.ozma.controller.core`
//! major 1), as an [`ozma_capability::host::CoreService`]:
//!
//! | Method | Arguments | Result |
//! |---|---|---|
//! | `secrets.open` | `{lease, operations, ttl_ms?}` or `{key: "controller-identity"\|"mesh-ca"\|"mesh-ca-x509", operations: ["sign"], ttl_ms?}` | handle |
//! | `secrets.derive` | `{lease, purpose, operations, ttl_ms?}` | handle |
//! | `secrets.seal` | `{handle, plaintext_b64, aad_b64?, usage?: "data"\|"mac-key"}` | `{sealed, algorithm, key_id}` |
//! | `secrets.unseal` | `{handle, sealed, aad_b64?}` | `{plaintext_b64}` |
//! | `secrets.mac` | `{handle, key, aad_b64?, data_b64, algorithm: "hmac-sha1"\|"hmac-sha256"}` | `{mac_b64, algorithm, key_id}` |
//! | `secrets.close` | `{handle}` | `{closed}` (proposed contract addition) |
//! | `secrets.seal`, streamed (C4.2) | `{handle, content_length, aad_b64?, usage?: "data"}` and the plaintext as data frames | `{streamed: true, algorithm, key_id, sealed_format, sealed_length}` and the sealed bytes as data frames (with `response_stream`), else inline `{sealed, algorithm, key_id}` up to 16 KiB |
//! | `secrets.unseal`, streamed (C4.2) | `{handle, content_length, aad_b64?}` and the sealed bytes as data frames | `{streamed: true, plaintext_length}` and the plaintext as data frames, only after the tag verified (with `response_stream`), else inline `{plaintext_b64}` up to 16 KiB |
//! | `identity.sign` | `{handle, domain: "scoped", label, payload_b64}`, `{handle, domain: "mesh-node-certificate-v1", node_id, public_key_b64, capabilities, not_after}`, `{handle, domain: "mesh-x509-tbs-v1", key_id, tbs_der_b64}` or `{handle, domain: "mesh-revocation-feed-v1", key_id, payload_b64}` | `{signature_b64, key_id, algorithm, domain}` |
//! | `identity.public_keys` | `{}` | `{keys: [{purpose, algorithm, key_id, public_key_b64, current, verify_until?, certificate_der_b64?, not_after?, overlap_until?, can_sign?}]}` |
//! | `identity.rotate_mesh_ca` | `{overlap_seconds}` | `{key_id, previous_key_id, overlap_until}` |
//! | `identity.set_mesh_ca_overlap` | `{overlap_seconds}` | same; `conflict` without a previous CA |
//!
//! A handle result is `{handle, secret, operations, expires_at_ms,
//! algorithm, key_id}`: never key bytes. `lease` is the ID of a `secret`
//! lease in the caller's manifest (the serving generation's, from
//! [`LeaseSource`]); `seal`/`unseal`/`mac` are allowed on any secret lease
//! (a key is useless for one without the other), `sign` only on core keys,
//! and core keys only for the capabilities in [`CoreKey::allowed_callers`].
//! Lease names and derive purposes under `core.` are reserved. TTL defaults
//! to 5 min, at most 1 h. The rotation methods take no handle and are open
//! to the X.509 mesh CA's allowed callers only.
//!
//! MAC keys (`secrets.mac`, for the TURN shared secret): `secrets.seal` with
//! `usage: "mac-key"` seals a key under a separate subkey of the lease
//! (purpose `core.mac:<purpose>`), which `secrets.unseal` never uses, so the
//! sealed key can be stored by the capability and used through
//! `secrets.mac`, but never opened again. HMAC-SHA-1 or HMAC-SHA-256 over
//! `data_b64` with the key bytes, as `turn_credentials.credential_for`.
//!
//! Streamed seal and unseal (C4.2, proposed delta C42-STREAMED-SEAL) carry
//! payloads over the 16 KiB single-shot limit as ABI 1.1 streamed rpc with
//! the single-shot envelope byte for byte; see [`crate::stream`].

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine;
use ozma_capability::fault::{Fault, FaultError};
use ozma_capability::host::{CoreCall, CoreReply, CoreService};
use ozma_capability::session::ChunkStream;
use ozma_capability::manifest::{Lease, LeaseKind};
use serde_json::{json, Map, Value};

use crate::error::KeyError;
use crate::handles::{Handle, HandleError, HandleTable, Op, Target, DEFAULT_TTL};
use crate::secrets::{Profile, MAX_SEAL_BYTES};
use crate::stream::{answer_stream, tag_eq, B64Decoder, B64Encoder, Body, SealedFormat, Spool, StreamLimiter, FRAME_BYTES, MAX_STREAM_BYTES, MAX_STREAM_SEALED_BYTES};
use crate::signing::{CoreKey, SignDomain};
use crate::store::KeyStore;

pub const CORE_CONTRACT: &str = "org.ozma.controller.core";
pub const METHODS: [&str; 12] = [
    "secrets.open",
    "secrets.derive",
    "secrets.seal",
    "secrets.unseal",
    "secrets.mac",
    "secrets.close",
    "identity.sign",
    "identity.public_keys",
    "identity.rotate_mesh_ca",
    "identity.set_mesh_ca_overlap",
    "keys.backup_blob.export",
    "keys.backup_blob.import",
];

/// Largest MAC key and MAC input.
pub const MAX_MAC_KEY_BYTES: usize = 1024;
pub const MAX_MAC_DATA_BYTES: usize = 4096;
/// Largest revocation body `mesh-revocation-feed-v1` takes.
const MAX_FEED_BYTES: usize = crate::mesh_x509::feed::MAX_PAYLOAD_BYTES;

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
    /// The issuer an `oidc-id-token-v1` token must name (`iss`): the
    /// controller's configured OIDC issuer. `None`: the domain is refused.
    oidc_issuer: std::sync::RwLock<Option<String>>,
    /// Where streamed seals and unseals spool ciphertext (C4.2).
    spool_dir: std::path::PathBuf,
    streams: StreamLimiter,
}

/// Longest lifetime of an `oidc-id-token-v1` token (`exp - iat`).
pub const MAX_ID_TOKEN_SECONDS: i64 = 3600;
pub const DOMAIN_OIDC_ID_TOKEN: &str = "oidc-id-token-v1";

fn bad(m: impl Into<String>) -> FaultError {
    FaultError::new(Fault::InvalidRequest, m)
}

fn key_fault(e: KeyError) -> FaultError {
    match e {
        KeyError::Locked(_) | KeyError::NotInitialised(_) | KeyError::Missing(_) | KeyError::MasterUnavailable(_) => {
            FaultError::new(Fault::Unavailable, e.to_string())
        }
        KeyError::Decrypt(_) | KeyError::Invalid(_) => bad(e.to_string()),
        KeyError::Policy(_) => FaultError::new(Fault::Denied, e.to_string()),
        KeyError::UnknownKey(_) => FaultError::new(Fault::NotFound, e.to_string()),
        KeyError::Conflict(_) => FaultError::new(Fault::Conflict, e.to_string()),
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
        .map(|o| o.as_str().and_then(Op::parse).ok_or_else(|| bad("operations: seal, unseal, mac or sign")))
        .collect::<Result<Vec<_>, _>>()?;
    if ops.is_empty() {
        return Err(bad("operations must not be empty"));
    }
    Ok(ops)
}

/// `content_length` of a streamed body: required, at most `max`.
fn content_length(args: &Map<String, Value>, max: u64) -> Result<u64, FaultError> {
    let n = args
        .get("content_length")
        .and_then(Value::as_u64)
        .ok_or_else(|| bad("content_length must be the streamed body's length in bytes"))?;
    if n > max {
        return Err(FaultError::new(Fault::ResourceExhausted, format!("streamed body over {max} bytes")));
    }
    Ok(n)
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
            spool_dir: crate::stream::default_spool_dir(&store.paths().state_dir),
            store,
            handles: HandleTable::new(),
            leases,
            oidc_issuer: std::sync::RwLock::new(None),
            streams: StreamLimiter::default(),
        }
    }

    /// Spool streamed seals and unseals in `dir` (default
    /// `<state>/keystore-spool`); it only ever holds ciphertext.
    pub fn set_spool_dir(&mut self, dir: std::path::PathBuf) {
        self.spool_dir = dir;
    }

    /// Streamed seals and unseals in progress.
    pub fn streams_in_progress(&self) -> usize {
        self.streams.in_progress()
    }

    /// Set the issuer `oidc-id-token-v1` tokens must carry.
    pub fn set_oidc_issuer(&self, issuer: Option<String>) {
        *self.oidc_issuer.write().unwrap_or_else(|e| e.into_inner()) = issuer.filter(|i| !i.is_empty());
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
            Target::Key(CoreKey::MeshCaX509) => {
                let ca = self
                    .store
                    .mesh_ca_x509()
                    .map_err(key_fault)?
                    .ok_or_else(|| FaultError::new(Fault::Unavailable, "the mesh-ca-x509 key is not available"))?;
                (CoreKey::MeshCaX509.as_str().to_string(), crate::mesh_x509::ca::ALGORITHM.to_string(), ca.current.key_id())
            }
            Target::Key(CoreKey::Jwt) => (
                CoreKey::Jwt.as_str().to_string(),
                "EdDSA".to_string(),
                self.store.jwt().current_kid(),
            ),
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
            if purpose.starts_with("core.") {
                return Err(FaultError::new(Fault::Denied, "purposes under core. are reserved"));
            }
            self.lease_target(call, purpose)?
        } else if call.args.contains_key("key") {
            only(&call.args, &["key", "operations", "ttl_ms"])?;
            let key = CoreKey::parse(s(&call.args, "key", 64)?).ok_or_else(|| bad("key: controller-identity, mesh-ca, mesh-ca-x509 or jwt"))?;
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
            Target::Lease { .. } => &[Op::Seal, Op::Unseal, Op::Mac],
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

    /// The subkey MAC keys of a lease are sealed under (never used by `unseal`).
    fn mac_sealing_key(&self, h: &Handle) -> Result<crate::secrets::SecretKey, FaultError> {
        match &h.target {
            Target::Lease { name, purpose, .. } => self.store.secret_key(name, &format!("core.mac:{purpose}")).map_err(key_fault),
            Target::Key(_) => Err(handle_fault(HandleError::OpDenied)),
        }
    }

    fn seal(&self, call: &CoreCall) -> Result<Value, FaultError> {
        only(&call.args, &["handle", "plaintext_b64", "aad_b64", "usage"])?;
        let h = self.handle(call, Op::Seal)?;
        let mac_key = match call.args.get("usage").map(|u| u.as_str()) {
            None | Some(Some("data")) => false,
            Some(Some("mac-key")) => true,
            _ => return Err(bad("usage: data or mac-key")),
        };
        let max = if mac_key { MAX_MAC_KEY_BYTES } else { MAX_SEAL_BYTES };
        let pt = zeroize::Zeroizing::new(b64_arg(&call.args, "plaintext_b64", true, max)?);
        let aad = b64_arg(&call.args, "aad_b64", false, 4096)?;
        if mac_key && pt.is_empty() {
            return Err(bad("a MAC key must not be empty"));
        }
        let k = if mac_key { self.mac_sealing_key(&h)? } else { self.lease_key(&h)? };
        let sealed = k.seal(&pt, &aad).map_err(key_fault)?;
        Ok(json!({"sealed": sealed, "algorithm": k.algorithm(), "key_id": k.key_id}))
    }

    /// `secrets.mac`: HMAC with a MAC key sealed by `seal {usage: "mac-key"}`.
    fn mac(&self, call: &CoreCall) -> Result<Value, FaultError> {
        only(&call.args, &["handle", "key", "aad_b64", "data_b64", "algorithm"])?;
        let h = self.handle(call, Op::Mac)?;
        let sealed = s(&call.args, "key", 4 * MAX_MAC_KEY_BYTES + 512)?;
        let aad = b64_arg(&call.args, "aad_b64", false, 4096)?;
        let data = b64_arg(&call.args, "data_b64", true, MAX_MAC_DATA_BYTES)?;
        let algorithm = s(&call.args, "algorithm", 32)?;
        let k = self.mac_sealing_key(&h)?;
        let key = k.unseal(sealed, &aad).map_err(key_fault)?;
        use hmac::{Hmac, Mac};
        let tag = match algorithm {
            "hmac-sha1" => {
                let mut m = Hmac::<sha1::Sha1>::new_from_slice(&key).expect("any key length");
                m.update(&data);
                m.finalize().into_bytes().to_vec()
            }
            "hmac-sha256" => {
                let mut m = Hmac::<sha2::Sha256>::new_from_slice(&key).expect("any key length");
                m.update(&data);
                m.finalize().into_bytes().to_vec()
            }
            _ => return Err(bad("algorithm: hmac-sha1 or hmac-sha256")),
        };
        Ok(json!({"mac_b64": B64.encode(tag), "algorithm": algorithm, "key_id": k.key_id}))
    }

    /// `identity.rotate_mesh_ca` / `identity.set_mesh_ca_overlap`.
    fn mesh_ca_rotation(&self, call: &CoreCall, rotate: bool) -> Result<Value, FaultError> {
        only(&call.args, &["overlap_seconds"])?;
        self.serving_leases(call)?;
        if !CoreKey::MeshCaX509.allowed_callers().contains(&call.caller.capability.as_str()) {
            return Err(FaultError::new(Fault::Denied, "mesh CA rotation is limited by local policy"));
        }
        let secs = call
            .args
            .get("overlap_seconds")
            .and_then(Value::as_i64)
            .filter(|v| (0..=crate::mesh_x509::ca::MAX_OVERLAP_SECONDS).contains(v))
            .ok_or_else(|| bad("overlap_seconds must be an integer between 0 and 365 days"))?;
        let r = if rotate { self.store.mesh_ca_x509_rotate(secs, None) } else { self.store.mesh_ca_x509_set_overlap(secs) }.map_err(key_fault)?;
        Ok(json!({"key_id": r.key_id, "previous_key_id": r.previous_key_id, "overlap_until": r.overlap_until}))
    }

    fn unseal(&self, call: &CoreCall) -> Result<Value, FaultError> {
        only(&call.args, &["handle", "sealed", "aad_b64"])?;
        let h = self.handle(call, Op::Unseal)?;
        let sealed = s(&call.args, "sealed", 4 * MAX_SEAL_BYTES)?;
        let aad = b64_arg(&call.args, "aad_b64", false, 4096)?;
        let pt = self.lease_key(&h)?.unseal(sealed, &aad).map_err(key_fault)?;
        Ok(json!({"plaintext_b64": B64.encode(&*pt)}))
    }

    /// Streamed `secrets.seal` (C4.2): encrypt the body frame by frame into
    /// the ciphertext spool, then answer with the single-shot envelope's
    /// bytes. Nothing is answered before the body's `close` (the ABI ends a
    /// body once its call is answered).
    async fn seal_streamed(&self, call: CoreCall, body: ChunkStream, response_stream: bool) -> Result<CoreReply, FaultError> {
        only(&call.args, &["handle", "aad_b64", "usage", "content_length"])?;
        match call.args.get("usage").map(|u| u.as_str()) {
            None | Some(Some("data")) => {}
            Some(Some("mac-key")) => return Err(bad("a MAC key is sealed inline (at most 1 KiB), not streamed")),
            _ => return Err(bad("usage: data or mac-key")),
        }
        let declared = content_length(&call.args, MAX_STREAM_BYTES)?;
        let h = self.handle(&call, Op::Seal)?;
        let aad = b64_arg(&call.args, "aad_b64", false, 4096)?;
        let slot = self.streams.acquire()?;
        let k = self.lease_key(&h)?;
        k.stream_alg().map_err(|e| FaultError::new(Fault::Unsupported, e.to_string()))?;
        let nonce = k.stream_nonce().map_err(key_fault)?;
        let mut aead = k.stream_aead(k.algorithm(), &nonce, &aad).map_err(key_fault)?;
        let format = k.stream_format(&nonce);
        let (algorithm, key_id) = (k.algorithm().to_string(), k.key_id.clone());
        drop(k);
        let mut spool = Spool::create(&self.spool_dir)?;
        let mut body = Body::new(body, call.timeout_ms, declared);
        while let Some(b) = body.next().await? {
            let mut buf = b.to_vec();
            aead.encrypt(&mut buf);
            spool.write(&buf)?;
        }
        // The handle must still be open (not closed, expired or revoked).
        self.handle(&call, Op::Seal)?;
        let tag = aead.tag();
        let ct_len = spool.len();
        let sealed_length = match &format {
            SealedFormat::NonceCt => nonce.len() as u64 + ct_len + 16,
            SealedFormat::JsonV1 { prefix, suffix } => (prefix.len() + suffix.len()) as u64 + (ct_len + 16).div_ceil(3) * 4,
        };
        if !response_stream {
            if ct_len > MAX_SEAL_BYTES as u64 {
                return Err(FaultError::new(Fault::ResourceExhausted, "sealed value over 16 KiB; call with response_stream"));
            }
            let mut ct = vec![0u8; ct_len as usize];
            spool.read_at(0, &mut ct)?;
            ct.extend_from_slice(&tag);
            let sealed = match &format {
                SealedFormat::NonceCt => B64.encode([nonce.as_slice(), &ct].concat()),
                SealedFormat::JsonV1 { prefix, suffix } => format!("{prefix}{}{suffix}", B64.encode(&ct)),
            };
            return Ok(CoreReply::Value(json!({"sealed": sealed, "algorithm": algorithm, "key_id": key_id})));
        }
        let result = json!({"streamed": true, "algorithm": algorithm, "key_id": key_id, "sealed_format": format.name(), "sealed_length": sealed_length});
        let mut pos = 0u64;
        let mut started = false;
        let mut enc = Some(B64Encoder::default());
        let mut buf = vec![0u8; FRAME_BYTES];
        let produce = move |out: &mut Vec<bytes::Bytes>| -> Result<bool, String> {
            let _slot = &slot;
            if !started {
                started = true;
                out.push(match &format {
                    SealedFormat::NonceCt => bytes::Bytes::from(nonce.clone()),
                    SealedFormat::JsonV1 { prefix, .. } => bytes::Bytes::from(prefix.clone().into_bytes()),
                });
                return Ok(true);
            }
            if pos < ct_len {
                let n = ((ct_len - pos) as usize).min(FRAME_BYTES);
                spool.read_at(pos, &mut buf[..n]).map_err(|e| e.to_string())?;
                pos += n as u64;
                out.push(match (&format, enc.as_mut()) {
                    (SealedFormat::JsonV1 { .. }, Some(e)) => bytes::Bytes::from(e.push(&buf[..n]).into_bytes()),
                    _ => bytes::Bytes::copy_from_slice(&buf[..n]),
                });
                return Ok(true);
            }
            out.push(match (&format, enc.take()) {
                (SealedFormat::JsonV1 { suffix, .. }, Some(mut e)) => {
                    let mut t = e.push(&tag);
                    t.push_str(&e.finish());
                    t.push_str(suffix);
                    bytes::Bytes::from(t.into_bytes())
                }
                _ => bytes::Bytes::copy_from_slice(&tag),
            });
            Ok(false)
        };
        Ok(CoreReply::Streamed { result, body: answer_stream(produce) })
    }

    /// Streamed `secrets.unseal` (C4.2): spool the ciphertext, verify the
    /// tag over all of it, and only then answer and stream the plaintext.
    /// A truncated, reordered or tampered body is a fault, with no frame of
    /// plaintext produced.
    async fn unseal_streamed(&self, call: CoreCall, body: ChunkStream, response_stream: bool) -> Result<CoreReply, FaultError> {
        only(&call.args, &["handle", "aad_b64", "content_length"])?;
        let declared = content_length(&call.args, MAX_STREAM_SEALED_BYTES)?;
        let h = self.handle(&call, Op::Unseal)?;
        let aad = b64_arg(&call.args, "aad_b64", false, 4096)?;
        let slot = self.streams.acquire()?;
        let k = self.lease_key(&h)?;
        k.stream_alg().map_err(|e| FaultError::new(Fault::Unsupported, e.to_string()))?;
        let camera = k.profile == Profile::CameraSegmentV2;
        let fail = || key_fault(KeyError::Decrypt("sealed data does not open under this secret (wrong secret, aad or tampered)".into()));
        let mut spool = Spool::create(&self.spool_dir)?;
        let mut body = Body::new(body, call.timeout_ms, declared);
        // Camera: the first 12 bytes are the nonce. JSON: the members
        // around `ct` (bounded), `ct` base64-decoded into the spool.
        let mut nonce = Vec::new();
        let (mut head, mut tail) = (Vec::<u8>::new(), Vec::<u8>::new());
        let mut in_ct = false;
        let mut ct_done = false;
        let mut dec = B64Decoder::default();
        let mut raw = Vec::new();
        const CT_KEY: &[u8] = b"\"ct\":\"";
        let members_limit = crate::stream::MAX_JSON_MEMBERS;
        while let Some(b) = body.next().await? {
            let mut b: &[u8] = &b;
            if camera {
                let n = (12 - nonce.len()).min(b.len());
                nonce.extend_from_slice(&b[..n]);
                spool.write(&b[n..])?;
                continue;
            }
            if !in_ct && !ct_done {
                head.extend_from_slice(b);
                match head.windows(CT_KEY.len()).position(|w| w == CT_KEY) {
                    Some(i) if i + CT_KEY.len() > members_limit => return Err(fail()),
                    Some(i) => {
                        let rest = head.split_off(i + CT_KEY.len());
                        in_ct = true;
                        tail = rest;
                        b = &[];
                    }
                    None if head.len() > members_limit => return Err(fail()),
                    None => continue,
                }
            }
            // `tail` holds text read past the `ct` key, still to classify.
            let pending = std::mem::take(&mut tail);
            for piece in [pending.as_slice(), b] {
                if ct_done {
                    tail.extend_from_slice(piece);
                    continue;
                }
                match piece.iter().position(|c| *c == b'"') {
                    Some(q) => {
                        raw.clear();
                        dec.push(&piece[..q], &mut raw).map_err(|_| fail())?;
                        spool.write(&raw)?;
                        ct_done = true;
                        in_ct = false;
                        tail.extend_from_slice(&piece[q..]);
                    }
                    None => {
                        raw.clear();
                        dec.push(piece, &mut raw).map_err(|_| fail())?;
                        spool.write(&raw)?;
                    }
                }
            }
            if tail.len() > members_limit {
                return Err(fail());
            }
        }
        self.handle(&call, Op::Unseal)?;
        let alg = if camera {
            if nonce.len() != 12 {
                return Err(fail());
            }
            k.algorithm().to_string()
        } else {
            if !ct_done {
                return Err(fail());
            }
            dec.finish().map_err(|_| fail())?;
            let mut members = head;
            members.extend_from_slice(&tail);
            let members = String::from_utf8(members).map_err(|_| fail())?;
            let (alg, n) = k.stream_envelope(&members).map_err(|e| match e {
                KeyError::Invalid(m) => FaultError::new(Fault::Unsupported, m),
                other => key_fault(other),
            })?;
            nonce = n;
            alg
        };
        if spool.len() < 16 {
            return Err(fail());
        }
        let ct_len = spool.len() - 16;
        let mut expected = [0u8; 16];
        spool.read_at(ct_len, &mut expected)?;
        // Verify the whole message before any plaintext exists.
        let mut verify = k.stream_aead(&alg, &nonce, &aad).map_err(key_fault)?;
        spool.for_each(0, ct_len, FRAME_BYTES, |b| {
            verify.mac_ct(b);
            Ok(())
        })?;
        if !tag_eq(&verify.tag(), &expected) {
            return Err(fail());
        }
        let mut aead = k.stream_aead(&alg, &nonce, &aad).map_err(key_fault)?;
        drop(k);
        if !response_stream {
            if ct_len > MAX_SEAL_BYTES as u64 {
                return Err(FaultError::new(Fault::ResourceExhausted, "plaintext over 16 KiB; call with response_stream"));
            }
            let mut pt = zeroize::Zeroizing::new(vec![0u8; ct_len as usize]);
            spool.read_at(0, &mut pt)?;
            aead.decrypt(&mut pt);
            if !tag_eq(&aead.tag(), &expected) {
                return Err(fail());
            }
            return Ok(CoreReply::Value(json!({"plaintext_b64": B64.encode(&*pt)})));
        }
        let result = json!({"streamed": true, "plaintext_length": ct_len});
        let mut pos = 0u64;
        let mut aead = Some(aead);
        let mut buf = zeroize::Zeroizing::new(vec![0u8; FRAME_BYTES]);
        let produce = move |out: &mut Vec<bytes::Bytes>| -> Result<bool, String> {
            let _slot = &slot;
            let Some(a) = aead.as_mut() else { return Ok(false) };
            if pos < ct_len {
                let n = ((ct_len - pos) as usize).min(FRAME_BYTES);
                spool.read_at(pos, &mut buf[..n]).map_err(|e| e.to_string())?;
                a.decrypt(&mut buf[..n]);
                pos += n as u64;
                out.push(bytes::Bytes::copy_from_slice(&buf[..n]));
                return Ok(true);
            }
            // Recomputed over what was read back: a spool changed after
            // the verification cuts the stream (close 1011).
            let a = aead.take().expect("present");
            if tag_eq(&a.tag(), &expected) {
                Ok(false)
            } else {
                Err("the ciphertext spool changed after verification".into())
            }
        };
        Ok(CoreReply::Streamed { result, body: answer_stream(produce) })
    }

    fn sign(&self, call: &CoreCall) -> Result<Value, FaultError> {
        let h = self.handle(call, Op::Sign)?;
        let Target::Key(key) = h.target else {
            return Err(handle_fault(HandleError::OpDenied));
        };
        let domain_name = s(&call.args, "domain", 64)?;
        if domain_name == DOMAIN_OIDC_ID_TOKEN || key == CoreKey::Jwt {
            if key != CoreKey::Jwt || domain_name != DOMAIN_OIDC_ID_TOKEN {
                return Err(FaultError::new(Fault::Denied, "oidc-id-token-v1 is signed with the jwt key only, and the jwt key signs nothing else"));
            }
            return self.sign_id_token(call);
        }
        if [crate::mesh_x509::DOMAIN_TBS, crate::mesh_x509::DOMAIN_FEED].contains(&domain_name) {
            if key != CoreKey::MeshCaX509 {
                return Err(FaultError::new(Fault::Denied, format!("domain needs the mesh-ca-x509 key; the handle is for {}", key.as_str())));
            }
            let tbs = domain_name == crate::mesh_x509::DOMAIN_TBS;
            let field = if tbs { "tbs_der_b64" } else { "payload_b64" };
            only(&call.args, &["handle", "domain", "key_id", field])?;
            let key_id = s(&call.args, "key_id", 128)?;
            let max = if tbs { crate::mesh_x509::policy::MAX_TBS_BYTES } else { MAX_FEED_BYTES };
            let bytes = b64_arg(&call.args, field, true, max)?;
            let sig = if tbs { self.store.mesh_ca_x509_sign_tbs(key_id, &bytes) } else { self.store.mesh_ca_x509_sign_feed(key_id, &bytes) }.map_err(key_fault)?;
            return Ok(json!({"signature_b64": B64.encode(sig), "key_id": key_id, "algorithm": crate::mesh_x509::ca::ALGORITHM, "domain": domain_name}));
        }
        if key == CoreKey::MeshCaX509 {
            return Err(FaultError::new(Fault::Denied, "the mesh-ca-x509 key signs only mesh-x509-tbs-v1 and mesh-revocation-feed-v1"));
        }
        let domain = match domain_name {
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

    /// `oidc-id-token-v1` (OIDC-ID-TOKEN-DOMAIN): a compact JWS over the
    /// claims with the core's header (`alg`, `typ: JWT`, `kid` of the
    /// current JWT key). `iss` (the configured issuer), `sub`, `aud`, `iat`
    /// and `exp` are required, the lifetime is at most
    /// [`MAX_ID_TOKEN_SECONDS`] and a `scopes` claim is refused, so the
    /// token never authenticates an API request.
    fn sign_id_token(&self, call: &CoreCall) -> Result<Value, FaultError> {
        only(&call.args, &["handle", "domain", "claims_b64"])?;
        let raw = b64_arg(&call.args, "claims_b64", true, MAX_SEAL_BYTES)?;
        let claims: Map<String, Value> = serde_json::from_slice(&raw).map_err(|_| bad("claims_b64 must be a JSON object"))?;
        let denied = |m: &str| FaultError::new(Fault::Denied, format!("ID token claims refused: {m}"));
        for k in ["iss", "sub", "aud", "iat", "exp"] {
            if !claims.contains_key(k) {
                return Err(denied(&format!("{k} is required")));
            }
        }
        if claims.contains_key("scopes") {
            return Err(denied("an ID token carries no scopes"));
        }
        let issuer = self.oidc_issuer.read().unwrap_or_else(|e| e.into_inner()).clone();
        match (&issuer, claims.get("iss").and_then(Value::as_str)) {
            (Some(want), Some(iss)) if want == iss => {}
            (None, _) => return Err(denied("no OIDC issuer is configured")),
            _ => return Err(denied("iss is not the configured issuer")),
        }
        let (Some(iat), Some(exp)) = (claims["iat"].as_i64(), claims["exp"].as_i64()) else {
            return Err(denied("iat and exp must be integers"));
        };
        if exp <= iat || exp - iat > MAX_ID_TOKEN_SECONDS {
            return Err(denied("lifetime must be 1 to 3600 seconds"));
        }
        if !claims["sub"].is_string() || !(claims["aud"].is_string() || claims["aud"].is_array()) {
            return Err(denied("sub must be a string and aud a string or list"));
        }
        let payload = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(serde_json::to_vec(&claims).map_err(|e| bad(e.to_string()))?);
        let token = self.store.jwt().sign_token(&payload, true).map_err(key_fault)?;
        Ok(json!({"token": token, "key_id": self.store.jwt().current_kid(), "algorithm": "EdDSA", "domain": DOMAIN_OIDC_ID_TOKEN}))
    }

    /// `keys.backup_blob.export` / `.import` (KEY-BACKUP-BLOB): mesh-connect
    /// only, `on_behalf_of` a request with scope `admin`.
    fn backup_blob(&self, call: &CoreCall, import: bool) -> Result<Value, FaultError> {
        if call.caller.capability != "mesh-connect" {
            return Err(FaultError::new(Fault::Denied, "key backup is limited by local policy to mesh-connect"));
        }
        let admin = call
            .delegated
            .as_ref()
            .is_some_and(|d| d.scopes.contains(&ozma_capability::scopes::Scope::Admin));
        if !admin {
            return Err(FaultError::new(Fault::Denied, "key backup needs on_behalf_of a request with scope admin"));
        }
        let mut zk = self.store.zk();
        if !import {
            only(&call.args, &[])?;
            let (method, bytes) = zk.backup_blob().map_err(|e| match e {
                KeyError::NotInitialised(m) => FaultError::new(Fault::NotFound, m),
                KeyError::Conflict(m) => FaultError::new(Fault::Conflict, m),
                other => key_fault(other),
            })?;
            let controller_id = zk.status()["controller_id"].as_str().unwrap_or_default().to_string();
            return Ok(json!({"controller_id": controller_id, "method": method.as_str(), "blob_b64": B64.encode(bytes)}));
        }
        only(&call.args, &["blob_b64", "allow_unauthenticated"])?;
        let bytes = b64_arg(&call.args, "blob_b64", true, crate::zk_store::MAX_BLOB_BYTES as usize)?;
        let allow = call.args.get("allow_unauthenticated").and_then(Value::as_bool).unwrap_or(false);
        let method = zk.restore_blob(&bytes, allow).map_err(|e| match e {
            KeyError::Blob(m) => FaultError::new(Fault::InvalidRequest, m),
            other => key_fault(other),
        })?;
        Ok(json!({"restored": true, "method": method.as_str()}))
    }

    fn public_keys(&self) -> Result<Value, FaultError> {
        let now = crate::secrets::now_secs() as i64;
        let mut keys: Vec<Value> = self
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
        for k in self.store.mesh_ca_x509_keys().map_err(key_fault)? {
            let mut v = json!({
                "purpose": CoreKey::MeshCaX509.as_str(), "algorithm": crate::mesh_x509::ca::ALGORITHM, "key_id": k.key_id,
                "public_key_b64": B64.encode(&k.spki_der), "certificate_der_b64": B64.encode(&k.certificate_der),
                "current": k.current, "not_after": crate::util::rfc3339(k.not_after),
            });
            if !k.current {
                v["can_sign"] = json!(k.can_sign);
                if let Some(u) = k.overlap_until {
                    v["overlap_until"] = json!(u);
                }
            }
            keys.push(v);
        }
        Ok(json!({ "keys": keys }))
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
            "secrets.mac" => self.mac(&call),
            "secrets.close" => {
                only(&call.args, &["handle"])?;
                let id = s(&call.args, "handle", 64)?;
                Ok(json!({"closed": self.handles.close(&call.caller.capability, call.caller.generation, id)}))
            }
            "identity.sign" => self.sign(&call),
            "identity.public_keys" => {
                only(&call.args, &[])?;
                self.public_keys()
            }
            "keys.backup_blob.export" => self.backup_blob(&call, false),
            "keys.backup_blob.import" => self.backup_blob(&call, true),
            "identity.rotate_mesh_ca" => self.mesh_ca_rotation(&call, true),
            "identity.set_mesh_ca_overlap" => self.mesh_ca_rotation(&call, false),
            other => Err(FaultError::new(Fault::Unsupported, format!("{CORE_CONTRACT}.{other} is not implemented by the key store"))),
        }
    }

    /// `secrets.seal` and `secrets.unseal` take a streamed body (C4.2);
    /// every other method answers inline.
    async fn call_streamed(&self, call: CoreCall, body: Option<ChunkStream>, response_stream: bool) -> Result<CoreReply, FaultError> {
        let Some(body) = body else {
            return self.call(call).await.map(CoreReply::Value);
        };
        if call.contract != CORE_CONTRACT || call.major != 1 {
            return Err(FaultError::new(Fault::Unsupported, format!("{}/{} is not served", call.contract, call.major)));
        }
        match call.method.as_str() {
            "secrets.seal" => self.seal_streamed(call, body, response_stream).await,
            "secrets.unseal" => self.unseal_streamed(call, body, response_stream).await,
            other => Err(FaultError::new(Fault::Unsupported, format!("{CORE_CONTRACT}.{other} takes no streamed body"))),
        }
    }
}

#[cfg(test)]
#[path = "service_stream_tests.rs"]
mod stream_tests;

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
            overlap: None,
        }
    }

    pub(super) struct Fx {
        _dir: tempfile::TempDir,
        pub(super) svc: KeystoreService,
        leases: Arc<StaticLeases>,
        pub(super) paths: KeyPaths,
    }

    pub(super) fn fx() -> Fx {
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

    pub(super) async fn call(svc: &KeystoreService, cap: &str, generation: u64, method: &str, args: Value) -> Result<Value, FaultError> {
        svc.call(CoreCall {
            caller: Caller { capability: cap.into(), generation },
            contract: CORE_CONTRACT.into(),
            major: 1,
            method: method.into(),
            args: args.as_object().unwrap().clone(),
            delegated: None,
            timeout_ms: 30_000,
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

    /// The X.509 mesh CA and MAC key methods, after a rotation with overlap:
    /// no response carries either CA's private scalar or the MAC key.
    #[tokio::test]
    async fn x509_and_mac_responses_carry_no_key_material() {
        let dir = tempfile::tempdir().unwrap();
        let paths = KeyPaths::for_controller(&dir.path().join("ctl"));
        paths.load_master_key(true).unwrap();
        let opts = KeyStoreOptions {
            mesh_ca_x509: crate::mesh_x509::MeshCaX509Options { enabled: true, legacy_dir: None, create_if_missing: true },
            ..Default::default()
        };
        let store = Arc::new(KeyStore::open(paths.clone(), opts).unwrap());
        let leases = Arc::new(StaticLeases::default());
        leases.set("mesh-connect", 1, vec![lease("turn-secret", "mesh-connect/turn-hmac", LeaseKind::Secret)]);
        let s = KeystoreService::new(store.clone(), leases);
        let mut responses = Vec::new();
        responses.push(call(&s, "mesh-connect", 1, "identity.public_keys", json!({})).await.unwrap());
        responses.push(call(&s, "mesh-connect", 1, "identity.rotate_mesh_ca", json!({"overlap_seconds": 600})).await.unwrap());
        let h = call(&s, "mesh-connect", 1, "secrets.open", json!({"key": "mesh-ca-x509", "operations": ["sign"]})).await.unwrap();
        responses.push(h.clone());
        let state = store.mesh_ca_x509().unwrap().unwrap();
        let now = crate::secrets::now_secs() as i64;
        for ca in [&state.current, &state.previous.as_ref().unwrap().ca] {
            let body = crate::mesh_x509::feed::canonical_body(&crate::util::rfc3339(now), &crate::util::rfc3339(now + 60), &ca.key_id(), &[]).unwrap();
            responses.push(call(&s, "mesh-connect", 1, "identity.sign", json!({"handle": h["handle"], "domain": "mesh-revocation-feed-v1", "key_id": ca.key_id(), "payload_b64": b64(&body)})).await.unwrap());
        }
        responses.push(call(&s, "mesh-connect", 1, "identity.public_keys", json!({})).await.unwrap());
        responses.push(call(&s, "mesh-connect", 1, "identity.set_mesh_ca_overlap", json!({"overlap_seconds": 0})).await.unwrap());
        let mac_key = b"Kp3x9QvT2mWz7LrB5nYc8HdJ4fGs6AeU";
        let t = call(&s, "mesh-connect", 1, "secrets.open", json!({"lease": "turn-secret", "operations": ["seal", "unseal", "mac"]})).await.unwrap();
        let sealed = call(&s, "mesh-connect", 1, "secrets.seal", json!({"handle": t["handle"], "plaintext_b64": b64(mac_key), "usage": "mac-key"})).await.unwrap();
        responses.push(sealed.clone());
        responses.push(call(&s, "mesh-connect", 1, "secrets.mac", json!({"handle": t["handle"], "key": sealed["sealed"], "data_b64": b64(b"u"), "algorithm": "hmac-sha1"})).await.unwrap());
        if let Err(e) = call(&s, "mesh-connect", 1, "secrets.unseal", json!({"handle": t["handle"], "sealed": sealed["sealed"]})).await {
            responses.push(json!({"error": e.to_string()}));
        } else {
            panic!("a MAC key must not unseal");
        }
        let text = responses.iter().map(Value::to_string).collect::<Vec<_>>().join("\n");
        let mut secrets: Vec<Vec<u8>> = vec![mac_key.to_vec()];
        for ca in [&state.current, &state.previous.as_ref().unwrap().ca] {
            let der = ca.pkcs8_for_tests().unwrap();
            let i = der.windows(5).position(|w| w == [0x02, 0x01, 0x01, 0x04, 0x20]).unwrap();
            secrets.push(der[i + 5..i + 37].to_vec());
        }
        for k in &secrets {
            for form in [crate::fsio::hex(k), B64.encode(k), URL_SAFE.encode(k), URL_SAFE_NO_PAD.encode(k), String::from_utf8_lossy(k).to_string()] {
                assert!(!text.contains(&form), "a response contains key material");
            }
            for w in k.windows(8) {
                assert!(!text.contains(&crate::fsio::hex(w)));
            }
        }
    }
}
