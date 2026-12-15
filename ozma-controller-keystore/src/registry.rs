// SPDX-License-Identifier: AGPL-3.0-only
//! The controller identity and mesh CA keys in `pairing.MeshCA`'s
//! `mesh_registry.json`:
//!
//! ```json
//! {"version": 3,
//!  "mesh_ca": {"generation": 1, "public_key": "<hex>", "private_key_enc": <envelope "mesh-ca">, "fingerprint": "..."},
//!  "controller": {"public_key": "<hex>", "private_key_enc": <envelope "mesh-controller-id">, "certificate": {...}},
//!  "nodes": {...}, "revocations": [...]}
//! ```
//!
//! Private keys are 64-byte libsodium secret keys (seed || public key) and
//! must match the stored public key. Legacy plaintext (`private_key`) and
//! passphrase (`private_key_encrypted`) entries are refused with
//! [`KeyError::MigrationRequired`]: the Python controller's one-time,
//! operator-confirmed migration converts them. A missing master never
//! generates one when envelopes exist.
//!
//! The key store reads the registry; only the offline re-wrap rewrites it
//! (envelopes replaced, every other field kept), because `pairing.MeshCA`
//! still writes node approvals to it while the Python controller runs.

use std::path::Path;

use ozma_crypto::keys::IdentityKeyPair;
use serde_json::Value;

use crate::at_rest::{
    decrypt_private_key, encrypt_private_key, is_envelope, MasterKey, CONTROLLER_IDENTITY_KEY_PURPOSE, MESH_CA_KEY_PURPOSE,
};
use crate::error::KeyError;
use crate::fsio::{hex, read_private, unhex};
use crate::pyjson::{self, J};

pub const MAX_REGISTRY_BYTES: u64 = 16 * 1024 * 1024;

/// The two registry keys.
#[derive(Default)]
pub struct RegistryKeys {
    pub mesh_ca: Option<IdentityKeyPair>,
    pub controller: Option<IdentityKeyPair>,
}

/// Read the registry; `Ok(None)` when it does not exist.
pub fn read(path: &Path) -> Result<Option<Value>, KeyError> {
    let raw = match read_private(path, MAX_REGISTRY_BYTES) {
        Ok(r) => r,
        Err(KeyError::Missing(_)) => return Ok(None),
        Err(e) => return Err(e),
    };
    let v: Value = serde_json::from_slice(&raw).map_err(|e| KeyError::Invalid(format!("mesh registry: {e}")))?;
    if !v.is_object() {
        return Err(KeyError::Invalid("mesh registry is not a JSON object".into()));
    }
    Ok(Some(v))
}

/// Whether any registry key is an envelope (the master is then required).
pub fn needs_master(data: &Value) -> bool {
    ["mesh_ca", "controller"].iter().any(|s| data.get(*s).and_then(|e| e.get("private_key_enc")).is_some_and(is_envelope))
}

fn keypair(secret: &[u8], public_hex: &str, what: &str) -> Result<IdentityKeyPair, KeyError> {
    if secret.len() != 64 {
        return Err(KeyError::Invalid(format!("{what} private key must be 64 bytes, got {}", secret.len())));
    }
    let pair = IdentityKeyPair::from_private_bytes(secret).map_err(|e| KeyError::Invalid(format!("{what}: {e:?}")))?;
    let public = unhex(public_hex).ok_or_else(|| KeyError::Invalid(format!("{what} public key is not valid hex")))?;
    if pair.public_key().as_slice() != public.as_slice() {
        return Err(KeyError::Invalid(format!("{what} public and private keys do not match")));
    }
    Ok(pair)
}

fn section(
    data: &Value,
    name: &str,
    purpose: &str,
    what: &str,
    master: Option<&MasterKey>,
    legacy_fields: &[&str],
) -> Result<Option<IdentityKeyPair>, KeyError> {
    let s = data.get(name).cloned().unwrap_or(Value::Null);
    let public = s.get("public_key").and_then(Value::as_str).unwrap_or("");
    let env = s.get("private_key_enc").filter(|v| !v.is_null() && v.as_str() != Some(""));
    if let Some(e) = env {
        if !is_envelope(e) {
            return Err(KeyError::Invalid(format!("{what} key envelope is unrecognised or corrupt")));
        }
    }
    let legacy = legacy_fields.iter().any(|f| s.get(*f).and_then(Value::as_str).is_some_and(|v| !v.is_empty()));
    if public.is_empty() || (env.is_none() && !legacy) {
        return Ok(None);
    }
    match env {
        Some(e) => {
            let master = master.ok_or_else(|| KeyError::MasterUnavailable("controller master key is not loaded".into()))?;
            let secret = decrypt_private_key(e, purpose, master)?;
            Ok(Some(keypair(&secret, public, what)?))
        }
        None => Err(KeyError::MigrationRequired(format!(
            "mesh registry holds a legacy {what} private key; back it up and run the Python controller once with \
             OZMA_CONTROLLER_ALLOW_PLAINTEXT_KEY_MIGRATION=1 (or the passphrase) to encrypt it under the master key"
        ))),
    }
}

/// `MeshCA._load`, keys only.
pub fn load_keys(data: &Value, master: Option<&MasterKey>) -> Result<RegistryKeys, KeyError> {
    Ok(RegistryKeys {
        mesh_ca: section(data, "mesh_ca", MESH_CA_KEY_PURPOSE, "mesh CA", master, &["private_key_encrypted", "private_key"])?,
        controller: section(data, "controller", CONTROLLER_IDENTITY_KEY_PURPOSE, "controller identity", master, &["private_key"])?,
    })
}

/// Replace the envelopes with ones under `new_master`; every other field
/// is kept. Fails (and changes nothing) if any envelope does not decrypt.
pub(crate) fn rewrap(data: &Value, old: &MasterKey, new: &MasterKey) -> Result<Value, KeyError> {
    let mut out = data.clone();
    for (name, purpose) in [("mesh_ca", MESH_CA_KEY_PURPOSE), ("controller", CONTROLLER_IDENTITY_KEY_PURPOSE)] {
        let Some(env) = data.get(name).and_then(|s| s.get("private_key_enc")).filter(|e| is_envelope(e)) else {
            continue;
        };
        let secret = decrypt_private_key(env, purpose, old)?;
        out[name]["private_key_enc"] = encrypt_private_key(&secret, purpose, new)?;
    }
    Ok(out)
}

/// `json.dumps(data, indent=2)` (members in key order: serde_json maps are sorted).
pub(crate) fn to_text(data: &Value) -> Result<String, KeyError> {
    pyjson::indent2(&J::from_value(data, false)).map_err(|e| KeyError::Invalid(e.to_string()))
}

/// Build a registry with fresh keys (tests, fixtures; `MeshCA._create`
/// without the self-signed controller certificate).
pub fn create_for_tests(master: &MasterKey) -> Result<(Value, [u8; 32], [u8; 32]), KeyError> {
    let mut seeds = [[0u8; 32]; 2];
    for s in &mut seeds {
        crate::error::rng(s)?;
    }
    let ca = IdentityKeyPair::from_seed(&seeds[0]);
    let ctl = IdentityKeyPair::from_seed(&seeds[1]);
    let v = serde_json::json!({
        "version": 3,
        "mesh_ca": {"generation": 1, "public_key": hex(&ca.public_key()),
                    "private_key_enc": encrypt_private_key(&ca.private_key_bytes(), MESH_CA_KEY_PURPOSE, master)?},
        "controller": {"public_key": hex(&ctl.public_key()),
                       "private_key_enc": encrypt_private_key(&ctl.private_key_bytes(), CONTROLLER_IDENTITY_KEY_PURPOSE, master)?},
        "nodes": {}, "revocations": [],
    });
    Ok((v, ca.public_key(), ctl.public_key()))
}
