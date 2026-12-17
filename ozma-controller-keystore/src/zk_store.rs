// SPDX-License-Identifier: AGPL-3.0-only
//! The master key store of `controller/key_store.py` (`key_data/key.json`).
//!
//! A 32-byte master key, held in memory only after an operator unlock,
//! protects the zero-knowledge data (camera footage today). Subkeys are
//! `HKDF-SHA-256(master, hkdf_salt, "ozma:v1:<purpose>")`. At rest the blob
//! is one of:
//!
//! * `password`: Argon2id(password, `argon2_salt`, t, m, p) → KEK →
//!   ChaCha20-Poly1305(`key_nonce`) over the master (`key_ct`, 48 bytes);
//! * `export`: nothing secret; the operator holds the key as 24 BIP39 words
//!   (or `key_store.py`'s hex fallback);
//! * `none`: ephemeral; a new master each start.
//!
//! `verify_nonce`/`verify_ct` (ChaCha20-Poly1305 of `ozma-verify-v1` under the
//! `verify` subkey) confirm a candidate master. `blob_mac` is HMAC-SHA-256
//! under `blob_auth.key` (hex, 0600) over `"ozma:keyblob:auth:v1\0"` and the
//! canonical JSON of the authenticated fields, so parameters cannot be
//! downgraded. Policy checks (version 1, method, field lengths, Argon2
//! `t` 2–10, `m` 64 MiB–1 GiB, `p` 1–16, `m >= 8p`, 64 KiB cap) run before
//! any KDF or AEAD work. Five failed unlocks lock out for 300 s; the state
//! persists in `unlock_state.json` and a reload never extends a lockout
//! past 300 s. Blobs are written `json.dumps(blob, indent=2,
//! sort_keys=True)`, the lockout state `json.dumps(state, sort_keys=True)`,
//! both 0600 and atomic, so either implementation reads the other's files.
//!
//! Not ported: BYOK injection (`inject`, cloud controller Pro), Connect
//! backup/restore and `change_method`; they stay with the Python controller
//! until the routes move (C6).

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use base64::engine::general_purpose::{GeneralPurpose, GeneralPurposeConfig};
use base64::engine::DecodePaddingMode;
use base64::Engine;
use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{ChaCha20Poly1305, Nonce};
use hmac::{Hmac, Mac};
use serde_json::{json, Map, Value};
use sha2::Sha256;
use zeroize::Zeroizing;

use crate::error::{rng, KeyError};
use crate::fsio::{hex, unhex, write_private};
use crate::pyjson::{self, J};

pub const BLOB_VERSION: i64 = 1;
pub const MAX_BLOB_BYTES: u64 = 64 * 1024;
const MAX_B64_FIELD_CHARS: usize = 4096;
const MAX_CONTROLLER_ID_CHARS: usize = 256;
const AUTH_FIELDS: [&str; 12] = [
    "version", "method", "controller_id", "hkdf_salt", "verify_nonce", "verify_ct", "argon2_t", "argon2_m", "argon2_p",
    "argon2_salt", "key_nonce", "key_ct",
];
const BLOB_AUTH_DOMAIN: &[u8] = b"ozma:keyblob:auth:v1\x00";
pub const ARGON2_T_MIN: i64 = 2;
pub const ARGON2_T_MAX: i64 = 10;
pub const ARGON2_M_MIN: i64 = 65536;
pub const ARGON2_M_MAX: i64 = 1024 * 1024;
pub const ARGON2_P_MIN: i64 = 1;
pub const ARGON2_P_MAX: i64 = 16;
/// `KeyStore.ARGON2_T`, `ARGON2_P` (m is calibrated).
pub const ARGON2_T: u32 = 3;
pub const ARGON2_P: u32 = 4;
pub const MAX_ATTEMPTS: i64 = 5;
pub const LOCKOUT_SECONDS: f64 = 300.0;
const AUTH_KEY_FILE: &str = "blob_auth.key";
const LOCKOUT_STATE_FILE: &str = "unlock_state.json";
const MAX_LOCKOUT_STATE_BYTES: u64 = 4096;
const BLOB_FILE: &str = "key.json";
const VERIFY_PLAINTEXT: &[u8] = b"ozma-verify-v1";
const VERIFY_CT_LEN: usize = VERIFY_PLAINTEXT.len() + 16;

/// `base64.b64decode(..., validate=True)`: standard alphabet, padding
/// required, non-zero trailing bits accepted.
const B64: GeneralPurpose = GeneralPurpose::new(
    &base64::alphabet::STANDARD,
    GeneralPurposeConfig::new()
        .with_decode_allow_trailing_bits(true)
        .with_decode_padding_mode(DecodePaddingMode::RequireCanonical),
);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Method {
    Password,
    Export,
    None,
}

impl Method {
    pub fn as_str(self) -> &'static str {
        match self {
            Method::Password => "password",
            Method::Export => "export",
            Method::None => "none",
        }
    }

    fn parse(s: &str) -> Option<Self> {
        match s {
            "password" => Some(Method::Password),
            "export" => Some(Method::Export),
            "none" => Some(Method::None),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    Uninitialised,
    Locked,
    Unlocked,
}

impl State {
    pub fn as_str(self) -> &'static str {
        match self {
            State::Uninitialised => "uninitialised",
            State::Locked => "locked",
            State::Unlocked => "unlocked",
        }
    }
}

/// The recovery form of an export-method master key, shown to the operator
/// once (both forms ARE the key).
pub struct ExportWords {
    pub words: Vec<String>,
    /// `key_store.py`'s fallback form when `mnemonic` is not installed.
    pub hex: Zeroizing<String>,
}

/// `key_store.KeyStore`.
pub struct ZkStore {
    dir: PathBuf,
    controller_id: String,
    allow_legacy: bool,
    blob: Option<Map<String, Value>>,
    blob_error: Option<String>,
    state: State,
    method: Method,
    hkdf_salt: Vec<u8>,
    master: Option<Zeroizing<[u8; 32]>>,
    auth_key: Option<Zeroizing<[u8; 32]>>,
    failed_attempts: i64,
    lockout_until: Option<Instant>,
    /// Argon2id memory for new password blobs; `None` calibrates.
    pub argon2_m_override: Option<u32>,
}

impl std::fmt::Debug for ZkStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ZkStore").field("state", &self.state).field("method", &self.method).finish_non_exhaustive()
    }
}

fn b64(d: &[u8]) -> String {
    B64.encode(d)
}

fn int_field(v: Option<&Value>) -> Option<i64> {
    // type(value) is int: JSON integers only (bool and float are separate in serde).
    let v = v?;
    if v.is_i64() || v.is_u64() {
        v.as_i64().or(Some(i64::MAX))
    } else {
        None
    }
}

fn require_b64(blob: &Map<String, Value>, name: &str, len: usize) -> Result<Vec<u8>, KeyError> {
    let s = blob
        .get(name)
        .and_then(Value::as_str)
        .ok_or_else(|| KeyError::Blob(format!("{name} is missing or not a string")))?;
    if s.chars().count() > MAX_B64_FIELD_CHARS {
        return Err(KeyError::Blob(format!("{name} is oversized")));
    }
    let raw = B64.decode(s).map_err(|_| KeyError::Blob(format!("{name} is not valid base64")))?;
    if raw.len() != len {
        return Err(KeyError::Blob(format!("{name} must decode to {len} bytes, got {}", raw.len())));
    }
    Ok(raw)
}

fn check_b64_if_present(blob: &Map<String, Value>, name: &str) -> Result<(), KeyError> {
    match blob.get(name) {
        None | Some(Value::Null) => Ok(()),
        Some(Value::String(s)) => {
            if s.chars().count() > MAX_B64_FIELD_CHARS {
                return Err(KeyError::Blob(format!("{name} is oversized")));
            }
            B64.decode(s).map(|_| ()).map_err(|_| KeyError::Blob(format!("{name} is not valid base64")))
        }
        Some(_) => Err(KeyError::Blob(format!("{name} is not a string"))),
    }
}

/// `_validate_blob`: structure and policy, before any KDF or AEAD.
pub fn validate_blob(v: &Value) -> Result<(), KeyError> {
    let blob = v.as_object().ok_or_else(|| KeyError::Blob("blob is not a JSON object".into()))?;
    if int_field(blob.get("version")) != Some(BLOB_VERSION) {
        return Err(KeyError::Blob(format!("unsupported blob version: {:?}", blob.get("version"))));
    }
    let method = blob
        .get("method")
        .and_then(Value::as_str)
        .and_then(Method::parse)
        .ok_or_else(|| KeyError::Blob(format!("unknown backup method: {:?}", blob.get("method"))))?;
    let cid = blob
        .get("controller_id")
        .and_then(Value::as_str)
        .ok_or_else(|| KeyError::Blob("controller_id is missing or not a string".into()))?;
    if cid.chars().count() > MAX_CONTROLLER_ID_CHARS {
        return Err(KeyError::Blob("controller_id is oversized".into()));
    }
    require_b64(blob, "hkdf_salt", 32)?;
    for f in ["verify_nonce", "verify_ct", "argon2_salt", "key_nonce", "key_ct"] {
        check_b64_if_present(blob, f)?;
    }
    if matches!(method, Method::Password | Method::Export) {
        require_b64(blob, "verify_nonce", 12)?;
        require_b64(blob, "verify_ct", VERIFY_CT_LEN)?;
    }
    if method == Method::Password {
        let mut vals = [0i64; 3];
        for (i, name) in ["argon2_t", "argon2_m", "argon2_p"].iter().enumerate() {
            vals[i] = int_field(blob.get(*name)).ok_or_else(|| KeyError::Blob(format!("{name} is missing or not an integer")))?;
        }
        let [t, m, p] = vals;
        if !(ARGON2_T_MIN..=ARGON2_T_MAX).contains(&t) {
            return Err(KeyError::Blob(format!("argon2_t={t} outside policy [{ARGON2_T_MIN}, {ARGON2_T_MAX}]")));
        }
        if !(ARGON2_M_MIN..=ARGON2_M_MAX).contains(&m) {
            return Err(KeyError::Blob(format!("argon2_m={m} outside policy [{ARGON2_M_MIN}, {ARGON2_M_MAX}]")));
        }
        if !(ARGON2_P_MIN..=ARGON2_P_MAX).contains(&p) {
            return Err(KeyError::Blob(format!("argon2_p={p} outside policy [{ARGON2_P_MIN}, {ARGON2_P_MAX}]")));
        }
        if m < 8 * p {
            return Err(KeyError::Blob("argon2_m is too small for argon2_p".into()));
        }
        require_b64(blob, "argon2_salt", 16)?;
        require_b64(blob, "key_nonce", 12)?;
        require_b64(blob, "key_ct", 48)?;
    }
    match blob.get("blob_mac") {
        None | Some(Value::Null) => {}
        Some(Value::String(s)) if s.chars().count() <= 128 => {}
        Some(_) => return Err(KeyError::Blob("blob_mac is malformed".into())),
    }
    Ok(())
}

/// `_canonical_blob_bytes`.
pub fn canonical_blob_bytes(blob: &Map<String, Value>) -> Vec<u8> {
    let payload: Map<String, Value> =
        AUTH_FIELDS.iter().filter_map(|k| blob.get(*k).map(|v| (k.to_string(), v.clone()))).collect();
    let mut out = BLOB_AUTH_DOMAIN.to_vec();
    // sort_keys=True, separators=(",", ":"), ensure_ascii=True.
    out.extend_from_slice(pyjson::compact(&J::from_value(&Value::Object(payload), true)).expect("finite").as_bytes());
    out
}

fn blob_mac(blob: &Map<String, Value>, key: &[u8]) -> String {
    let mut m = <Hmac<Sha256> as Mac>::new_from_slice(key).expect("any key length");
    m.update(&canonical_blob_bytes(blob));
    hex(&m.finalize().into_bytes())
}

fn verify_blob_mac(blob: &Map<String, Value>, key: &[u8]) -> bool {
    use subtle::ConstantTimeEq;
    let Some(given) = blob.get("blob_mac").and_then(Value::as_str) else {
        return false;
    };
    let expected = blob_mac(blob, key);
    given.len() == 64 && bool::from(given.as_bytes().ct_eq(expected.as_bytes()))
}

fn hkdf32(ikm: &[u8], salt: &[u8], info: &str) -> Zeroizing<[u8; 32]> {
    let hk = hkdf::Hkdf::<Sha256>::new(if salt.is_empty() { None } else { Some(salt) }, ikm);
    let mut out = Zeroizing::new([0u8; 32]);
    hk.expand(info.as_bytes(), &mut *out).expect("32-byte HKDF output");
    out
}

fn chacha_seal(key: &[u8], plaintext: &[u8]) -> Result<([u8; 12], Vec<u8>), KeyError> {
    let mut nonce = [0u8; 12];
    rng(&mut nonce)?;
    let ct = ChaCha20Poly1305::new_from_slice(key)
        .expect("32-byte key")
        .encrypt(Nonce::from_slice(&nonce), Payload { msg: plaintext, aad: b"" })
        .map_err(|_| KeyError::Invalid("ChaCha20-Poly1305 encryption failed".into()))?;
    Ok((nonce, ct))
}

fn chacha_open(key: &[u8], nonce: &[u8], ct: &[u8]) -> Option<Zeroizing<Vec<u8>>> {
    ChaCha20Poly1305::new_from_slice(key)
        .ok()?
        .decrypt(Nonce::from_slice(nonce), Payload { msg: ct, aad: b"" })
        .ok()
        .map(Zeroizing::new)
}

fn make_verify_blob(master: &[u8], salt: &[u8]) -> Result<([u8; 12], Vec<u8>), KeyError> {
    chacha_seal(&*hkdf32(master, salt, "ozma:v1:verify"), VERIFY_PLAINTEXT)
}

fn verify_master(candidate: &[u8], salt: &[u8], nonce: &[u8], ct: &[u8]) -> bool {
    chacha_open(&*hkdf32(candidate, salt, "ozma:v1:verify"), nonce, ct).is_some_and(|p| p.as_slice() == VERIFY_PLAINTEXT)
}

fn argon2_kek(password: &str, salt: &[u8], t: u32, m: u32, p: u32) -> Result<Zeroizing<[u8; 32]>, KeyError> {
    let params = argon2::Params::new(m, t, p, Some(32)).map_err(|e| KeyError::Blob(format!("argon2 parameters: {e}")))?;
    let a = argon2::Argon2::new(argon2::Algorithm::Argon2id, argon2::Version::V0x13, params);
    let mut out = Zeroizing::new([0u8; 32]);
    a.hash_password_into(password.as_bytes(), salt, &mut *out)
        .map_err(|e| KeyError::Blob(format!("argon2: {e}")))?;
    Ok(out)
}

/// `_calibrate_argon2`: the largest of 64/128/256 MiB that takes at most
/// 1.5 s with t=3, p=4 here (64 MiB at least).
pub fn calibrate_argon2() -> u32 {
    let mut best = 65536;
    for m in [65536u32, 131072, 262144] {
        let t0 = Instant::now();
        if argon2_kek("calibration-test", &[0u8; 16], 3, m, 4).is_err() {
            break;
        }
        if t0.elapsed() <= Duration::from_millis(1500) {
            best = m;
        } else {
            break;
        }
    }
    best
}

fn wall() -> f64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs_f64()).unwrap_or(0.0)
}

impl ZkStore {
    /// `KeyStore(data_dir, controller_id, allow_legacy=...)`: loads the
    /// lockout state and the blob; a rejected blob is reported in
    /// [`ZkStore::status`] (`blob_error`), as Python does.
    pub fn open(dir: &Path, controller_id: &str, allow_legacy: bool) -> Result<Self, KeyError> {
        crate::fsio::ensure_private_dir(dir, false)?;
        let mut s = Self {
            dir: dir.to_path_buf(),
            controller_id: controller_id.to_string(),
            allow_legacy,
            blob: None,
            blob_error: None,
            state: State::Uninitialised,
            method: Method::None,
            hkdf_salt: Vec::new(),
            master: None,
            auth_key: None,
            failed_attempts: 0,
            lockout_until: None,
            argon2_m_override: None,
        };
        s.load_lockout_state();
        s.load()?;
        Ok(s)
    }

    fn blob_path(&self) -> PathBuf {
        self.dir.join(BLOB_FILE)
    }

    pub fn state(&self) -> State {
        self.state
    }

    pub fn method(&self) -> Method {
        self.method
    }

    /// `start`: an ephemeral (`none`) store gets a fresh master.
    pub fn start(&mut self) -> Result<(), KeyError> {
        if self.method == Method::None && self.state == State::Locked {
            let mut m = Zeroizing::new([0u8; 32]);
            rng(&mut *m)?;
            self.master = Some(m);
            self.state = State::Unlocked;
        }
        Ok(())
    }

    /// `get_status` (`injected_session` is always null: BYOK is not ported).
    pub fn status(&self) -> Value {
        let remaining = self.lockout_until.map_or(0.0, |u| u.saturating_duration_since(Instant::now()).as_secs_f64());
        let mut d = json!({
            "state": self.state.as_str(),
            "method": self.method.as_str(),
            "has_blob": self.blob.is_some() || self.blob_error.is_some(),
            "blob_valid": self.blob.is_some() && self.blob_error.is_none(),
            "blob_error": self.blob_error,
            "failed_attempts": self.failed_attempts,
            "rate_limited": remaining > 0.0,
            "lockout_remaining_seconds": remaining as i64,
            "injected_session": null,
        });
        if let Some(b) = &self.blob {
            d["controller_id"] = b.get("controller_id").cloned().unwrap_or(json!(""));
        }
        d
    }

    fn auth_key_path(&self) -> PathBuf {
        self.dir.join(AUTH_KEY_FILE)
    }

    /// `_get_auth_key`: never silently replaces a corrupt key.
    fn get_auth_key(&mut self, create: bool) -> Result<Option<Zeroizing<[u8; 32]>>, KeyError> {
        if let Some(k) = &self.auth_key {
            return Ok(Some(k.clone()));
        }
        let path = self.auth_key_path();
        if std::fs::symlink_metadata(&path).is_ok() {
            let parsed = crate::fsio::read_private(&path, 4096).ok().and_then(|raw| {
                let text = std::str::from_utf8(&raw).ok()?.trim().to_string();
                let key: [u8; 32] = unhex(&text)?.try_into().ok()?;
                Some(Zeroizing::new(key))
            });
            return match parsed {
                Some(k) => {
                    self.auth_key = Some(k.clone());
                    Ok(Some(k))
                }
                None if create => Err(KeyError::Blob("Key blob auth key is corrupt; refusing to overwrite it".into())),
                None => {
                    tracing::error!(path = %path.display(), "key blob auth key is unreadable");
                    Ok(None)
                }
            };
        }
        if !create {
            return Ok(None);
        }
        let mut k = Zeroizing::new([0u8; 32]);
        rng(&mut *k)?;
        let text = Zeroizing::new(format!("{}\n", hex(&*k)));
        write_private(&path, text.as_bytes())?;
        self.auth_key = Some(k.clone());
        Ok(Some(k))
    }

    /// `_atomic_save`.
    fn atomic_save(&mut self, blob: &mut Map<String, Value>) -> Result<(), KeyError> {
        validate_blob(&Value::Object(blob.clone()))?;
        let key = self.get_auth_key(true)?.ok_or_else(|| KeyError::Blob("No key blob auth key available".into()))?;
        let mac = blob_mac(blob, &*key);
        blob.insert("blob_mac".into(), Value::String(mac));
        let text = pyjson::indent2(&J::from_value(&Value::Object(blob.clone()), true)).map_err(|e| KeyError::Blob(e.to_string()))?;
        if text.len() as u64 > MAX_BLOB_BYTES {
            return Err(KeyError::Blob("Key blob exceeds size limit".into()));
        }
        write_private(&self.blob_path(), text.as_bytes())?;
        self.blob_error = None;
        Ok(())
    }

    /// `_load`.
    fn load(&mut self) -> Result<(), KeyError> {
        let path = self.blob_path();
        let Ok(md) = std::fs::symlink_metadata(&path) else {
            return Ok(());
        };
        let parsed = (|| -> Result<Map<String, Value>, String> {
            if md.len() > MAX_BLOB_BYTES {
                return Err("blob exceeds size limit".into());
            }
            let raw = std::fs::read_to_string(&path).map_err(|e| e.to_string())?;
            let v: Value = serde_json::from_str(&raw).map_err(|e| e.to_string())?;
            validate_blob(&v).map_err(|e| match e {
                KeyError::Blob(m) => m,
                other => other.to_string(),
            })?;
            Ok(v.as_object().cloned().unwrap_or_default())
        })();
        let mut blob = match parsed {
            Ok(b) => b,
            Err(e) => {
                tracing::error!(path = %path.display(), error = %e, "rejected key blob");
                self.blob_error = Some(e);
                return Ok(());
            }
        };
        let key = self.get_auth_key(false)?;
        let has_mac = blob.get("blob_mac").is_some_and(Value::is_string);
        let verified = match (&key, has_mac) {
            (Some(k), true) => {
                if !verify_blob_mac(&blob, &**k) {
                    self.blob_error = Some("blob authentication failed (tampered or belongs to a different controller)".into());
                    return Ok(());
                }
                true
            }
            _ => false,
        };
        if !verified {
            if !self.allow_legacy {
                self.blob_error = Some("blob is not authenticated by this controller (legacy; operator migration required)".into());
                return Ok(());
            }
            tracing::warn!(path = %path.display(), "loading UNAUTHENTICATED legacy key blob (operator-confirmed migration)");
            self.atomic_save(&mut blob)?;
        }
        self.method = Method::parse(blob["method"].as_str().unwrap_or_default()).unwrap_or(Method::None);
        self.hkdf_salt = B64.decode(blob["hkdf_salt"].as_str().unwrap_or_default()).unwrap_or_default();
        self.blob = Some(blob);
        self.blob_error = None;
        self.state = State::Locked;
        Ok(())
    }

    fn lockout_path(&self) -> PathBuf {
        self.dir.join(LOCKOUT_STATE_FILE)
    }

    /// `_load_lockout_state`: unreadable state is ignored; a lockout is
    /// never restored for longer than one normal period.
    fn load_lockout_state(&mut self) {
        let path = self.lockout_path();
        if std::fs::symlink_metadata(&path).is_err() {
            return;
        }
        let parsed = (|| -> Option<(i64, f64)> {
            if std::fs::metadata(&path).ok()?.len() > MAX_LOCKOUT_STATE_BYTES {
                return None;
            }
            let v: Value = serde_json::from_str(&std::fs::read_to_string(&path).ok()?).ok()?;
            let o = v.as_object()?;
            let attempts = match o.get("failed_attempts") {
                None => 0,
                v => int_field(v)?,
            };
            let until = match o.get("lockout_until") {
                None => 0.0,
                Some(v) if v.is_number() => v.as_f64()?,
                Some(_) => return None,
            };
            Some((attempts.clamp(0, MAX_ATTEMPTS), until))
        })();
        match parsed {
            Some((attempts, until)) => {
                let remaining = (until - wall()).clamp(0.0, LOCKOUT_SECONDS);
                if remaining > 0.0 {
                    self.failed_attempts = MAX_ATTEMPTS;
                    self.lockout_until = Some(Instant::now() + Duration::from_secs_f64(remaining));
                } else {
                    self.failed_attempts = attempts.min(MAX_ATTEMPTS - 1);
                    self.lockout_until = None;
                }
            }
            None => {
                tracing::warn!(path = %path.display(), "ignoring unreadable unlock state");
                self.failed_attempts = 0;
                self.lockout_until = None;
            }
        }
    }

    fn persist_lockout_state(&self) {
        let remaining = self.lockout_until.map_or(0.0, |u| u.saturating_duration_since(Instant::now()).as_secs_f64());
        let now = wall();
        let data = json!({
            "failed_attempts": self.failed_attempts.min(MAX_ATTEMPTS),
            "lockout_until": now + remaining,
            "updated_at": now,
        });
        let text = pyjson::legacy_v1(&data).expect("finite");
        if let Err(e) = write_private(&self.lockout_path(), text.as_bytes()) {
            tracing::error!(%e, "failed to persist unlock state");
        }
    }

    fn check_rate_limit(&mut self) -> Result<(), KeyError> {
        if let Some(u) = self.lockout_until {
            let now = Instant::now();
            if now < u {
                return Err(KeyError::RateLimited {
                    retry_after_secs: (u - now).as_secs_f64().ceil() as u64,
                });
            }
            self.failed_attempts = 0;
            self.lockout_until = None;
            self.persist_lockout_state();
        }
        Ok(())
    }

    fn record_failure(&mut self) {
        self.failed_attempts = (self.failed_attempts + 1).min(MAX_ATTEMPTS);
        if self.failed_attempts >= MAX_ATTEMPTS {
            self.lockout_until = Some(Instant::now() + Duration::from_secs_f64(LOCKOUT_SECONDS));
            tracing::warn!("key unlock rate limited after {} failures", self.failed_attempts);
        }
        self.persist_lockout_state();
    }

    fn reset_failures(&mut self) {
        self.failed_attempts = 0;
        self.lockout_until = None;
        self.persist_lockout_state();
    }

    fn require_valid_blob(&self) -> Result<Map<String, Value>, KeyError> {
        let blob = self.blob.clone().ok_or_else(|| KeyError::NotInitialised("No key blob found — run init first".into()))?;
        validate_blob(&Value::Object(blob.clone())).map_err(|e| KeyError::Blob(format!("Key blob is invalid: {e}")))?;
        Ok(blob)
    }

    /// `backup_to_connect` without the transport (KEY-BACKUP-BLOB): the
    /// blob is re-saved first, so the copy carries the current controller
    /// MAC, and answered as written on disk. Method `none` is a conflict
    /// (legacy 409): an ephemeral store has nothing to back up.
    pub fn backup_blob(&mut self) -> Result<(Method, Vec<u8>), KeyError> {
        let mut blob = self.require_valid_blob()?;
        if self.method == Method::None {
            return Err(KeyError::Conflict("backup method is none; nothing to back up".into()));
        }
        self.atomic_save(&mut blob)?;
        self.blob = Some(blob);
        let text = std::fs::read(self.blob_path())?;
        Ok((self.method, text))
    }

    /// `restore_from_connect` without the transport: the legacy checks
    /// (size, JSON object, this controller's ID, structure and Argon2
    /// policy, method not `none`, a MAC that verifies here unless
    /// `allow_unauthenticated`), then the blob is re-signed and saved, and
    /// the store is locked until the operator unlocks it.
    pub fn restore_blob(&mut self, bytes: &[u8], allow_unauthenticated: bool) -> Result<Method, KeyError> {
        if bytes.len() as u64 > MAX_BLOB_BYTES {
            return Err(KeyError::Blob("Key blob is oversized".into()));
        }
        let v: Value = serde_json::from_slice(bytes).map_err(|e| KeyError::Blob(format!("Key blob is corrupt: {e}")))?;
        let Value::Object(mut blob) = v else {
            return Err(KeyError::Blob("Key blob is not a JSON object".into()));
        };
        let remote_id = blob.get("controller_id").and_then(Value::as_str).unwrap_or_default();
        {
            use subtle::ConstantTimeEq;
            if !bool::from(remote_id.as_bytes().ct_eq(self.controller_id.as_bytes())) {
                return Err(KeyError::Blob("Key blob controller_id mismatch — this blob belongs to a different controller".into()));
            }
        }
        validate_blob(&Value::Object(blob.clone())).map_err(|e| KeyError::Blob(format!("Key blob rejected: {e}")))?;
        let method = Method::parse(blob["method"].as_str().unwrap_or_default()).unwrap_or(Method::None);
        if method == Method::None {
            return Err(KeyError::Blob("Refusing to restore an ephemeral (method=none) key blob — it would discard the local key".into()));
        }
        let key = self.get_auth_key(false)?;
        let has_mac = blob.get("blob_mac").is_some_and(Value::is_string);
        let authenticated = key.as_ref().is_some_and(|k| has_mac && verify_blob_mac(&blob, &**k));
        if key.is_some() && has_mac && !authenticated {
            return Err(KeyError::Blob("Key blob failed authentication (tampered or belongs to a different controller)".into()));
        }
        if !authenticated {
            if !allow_unauthenticated {
                return Err(KeyError::Blob(
                    "Key blob could not be authenticated by this controller; restore is refused (allow_unauthenticated only after confirming the blob out of band)".into(),
                ));
            }
            tracing::warn!("restoring an UNAUTHENTICATED key blob (operator confirmation)");
        }
        self.atomic_save(&mut blob)?;
        if let Some(m) = self.master.take() {
            drop(m);
        }
        self.method = method;
        self.hkdf_salt = B64.decode(blob["hkdf_salt"].as_str().unwrap_or_default()).unwrap_or_default();
        self.blob = Some(blob);
        self.blob_error = None;
        self.state = State::Locked;
        Ok(method)
    }

    fn field(blob: &Map<String, Value>, k: &str) -> Vec<u8> {
        B64.decode(blob.get(k).and_then(Value::as_str).unwrap_or_default()).unwrap_or_default()
    }

    /// `unlock_password`: `Ok(false)` on a wrong password (counted).
    pub fn unlock_password(&mut self, password: &str) -> Result<bool, KeyError> {
        self.check_rate_limit()?;
        if self.blob.is_none() {
            return Err(KeyError::NotInitialised("No key blob found — run init first".into()));
        }
        if self.state == State::Unlocked {
            return Ok(true);
        }
        if self.method != Method::Password {
            return Err(KeyError::Invalid(format!("Key method is {}, not password", self.method.as_str())));
        }
        let blob = self.require_valid_blob()?;
        let int = |k: &str| int_field(blob.get(k)).unwrap_or_default() as u32;
        let kek = argon2_kek(password, &Self::field(&blob, "argon2_salt"), int("argon2_t"), int("argon2_m"), int("argon2_p"))?;
        let Some(candidate) = chacha_open(&*kek, &Self::field(&blob, "key_nonce"), &Self::field(&blob, "key_ct")) else {
            self.record_failure();
            return Ok(false);
        };
        let salt = Self::field(&blob, "hkdf_salt");
        if !verify_master(&candidate, &salt, &Self::field(&blob, "verify_nonce"), &Self::field(&blob, "verify_ct")) {
            self.record_failure();
            return Ok(false);
        }
        let mut m = Zeroizing::new([0u8; 32]);
        if candidate.len() != 32 {
            self.record_failure();
            return Ok(false);
        }
        m.copy_from_slice(&candidate);
        self.set_unlocked(m, salt);
        self.reset_failures();
        Ok(true)
    }

    /// `unlock_export`: 24 BIP39 words or the hex fallback token.
    pub fn unlock_export(&mut self, words: &[String]) -> Result<bool, KeyError> {
        self.check_rate_limit()?;
        if self.state == State::Unlocked {
            return Ok(true);
        }
        if self.method != Method::Export {
            return Err(KeyError::Invalid(format!("Key method is {}, not export", self.method.as_str())));
        }
        let blob = self.require_valid_blob()?;
        let Some(candidate) = crate::bip39::decode(words) else {
            self.record_failure();
            return Ok(false);
        };
        let salt = Self::field(&blob, "hkdf_salt");
        if !verify_master(&*candidate, &salt, &Self::field(&blob, "verify_nonce"), &Self::field(&blob, "verify_ct")) {
            self.record_failure();
            return Ok(false);
        }
        self.set_unlocked(candidate, salt);
        self.reset_failures();
        Ok(true)
    }

    /// `lock`: evict the master from memory (an ephemeral store keeps its state).
    pub fn lock(&mut self) {
        self.master = None;
        if self.method != Method::None {
            self.state = State::Locked;
        }
    }

    fn set_unlocked(&mut self, master: Zeroizing<[u8; 32]>, salt: Vec<u8>) {
        self.master = Some(master);
        self.hkdf_salt = salt;
        self.state = State::Unlocked;
    }

    fn base_blob(&self, method: Method, salt: &[u8]) -> Map<String, Value> {
        let mut b = Map::new();
        b.insert("version".into(), json!(1));
        b.insert("method".into(), json!(method.as_str()));
        b.insert("controller_id".into(), json!(self.controller_id));
        b.insert("hkdf_salt".into(), json!(b64(salt)));
        b
    }

    fn commit(&mut self, mut blob: Map<String, Value>, master: Zeroizing<[u8; 32]>, salt: Vec<u8>, method: Method) -> Result<(), KeyError> {
        self.atomic_save(&mut blob)?;
        self.blob = Some(blob);
        self.method = method;
        self.blob_error = None;
        self.set_unlocked(master, salt);
        Ok(())
    }

    fn fresh() -> Result<(Zeroizing<[u8; 32]>, Vec<u8>), KeyError> {
        let mut master = Zeroizing::new([0u8; 32]);
        rng(&mut *master)?;
        let mut salt = vec![0u8; 32];
        rng(&mut salt)?;
        Ok((master, salt))
    }

    /// `init_password`.
    pub fn init_password(&mut self, password: &str) -> Result<(), KeyError> {
        if password.is_empty() {
            return Err(KeyError::Invalid("Password must not be empty".into()));
        }
        let (master, salt) = Self::fresh()?;
        let m = self.argon2_m_override.unwrap_or_else(calibrate_argon2);
        let mut argon2_salt = [0u8; 16];
        rng(&mut argon2_salt)?;
        let kek = argon2_kek(password, &argon2_salt, ARGON2_T, m, ARGON2_P)?;
        let (key_nonce, key_ct) = chacha_seal(&*kek, &*master)?;
        let (vn, vc) = make_verify_blob(&*master, &salt)?;
        let mut blob = self.base_blob(Method::Password, &salt);
        blob.insert("verify_nonce".into(), json!(b64(&vn)));
        blob.insert("verify_ct".into(), json!(b64(&vc)));
        blob.insert("argon2_t".into(), json!(ARGON2_T));
        blob.insert("argon2_m".into(), json!(m));
        blob.insert("argon2_p".into(), json!(ARGON2_P));
        blob.insert("argon2_salt".into(), json!(b64(&argon2_salt)));
        blob.insert("key_nonce".into(), json!(b64(&key_nonce)));
        blob.insert("key_ct".into(), json!(b64(&key_ct)));
        self.commit(blob, master, salt, Method::Password)
    }

    /// `init_export`: returns the recovery words (show once).
    pub fn init_export(&mut self) -> Result<ExportWords, KeyError> {
        let (master, salt) = Self::fresh()?;
        let (vn, vc) = make_verify_blob(&*master, &salt)?;
        let mut blob = self.base_blob(Method::Export, &salt);
        blob.insert("verify_nonce".into(), json!(b64(&vn)));
        blob.insert("verify_ct".into(), json!(b64(&vc)));
        let words = ExportWords {
            words: crate::bip39::encode(&master),
            hex: Zeroizing::new(hex(&*master)),
        };
        self.commit(blob, master, salt, Method::Export)?;
        Ok(words)
    }

    /// `init_none(confirm=True)`.
    pub fn init_none(&mut self, confirm: bool) -> Result<(), KeyError> {
        if !confirm {
            return Err(KeyError::Invalid("Pass confirm=True to acknowledge key loss on restart".into()));
        }
        let (master, salt) = Self::fresh()?;
        let blob = self.base_blob(Method::None, &salt);
        self.commit(blob, master, salt, Method::None)
    }

    /// `derive_subkey`: `HKDF(master, hkdf_salt, "ozma:v1:<purpose>")`.
    pub(crate) fn derive_subkey(&self, purpose: &str) -> Result<Zeroizing<[u8; 32]>, KeyError> {
        if self.state == State::Uninitialised {
            return Err(KeyError::NotInitialised("Key store not initialised".into()));
        }
        match (&self.master, self.state) {
            (Some(m), State::Unlocked) => Ok(hkdf32(&**m, &self.hkdf_salt, &format!("ozma:v1:{purpose}"))),
            _ => Err(KeyError::Locked(format!(
                "Key store is {} — unlock before accessing encrypted data",
                self.state.as_str()
            ))),
        }
    }

    /// Fingerprint of a subkey (`camera_recording._key_id`: first 16 hex of
    /// SHA-256(key)); not key material.
    pub fn subkey_id(&self, purpose: &str) -> Result<String, KeyError> {
        use sha2::Digest;
        Ok(hex(&Sha256::digest(*self.derive_subkey(purpose)?))[..16].to_string())
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub(crate) fn fast_store(dir: &Path) -> ZkStore {
        let mut s = ZkStore::open(dir, "ctl-1", false).unwrap();
        s.argon2_m_override = Some(65536);
        s
    }

    #[test]
    fn password_store_round_trip_and_lockout() {
        let d = tempfile::tempdir().unwrap();
        let mut s = fast_store(d.path());
        assert_eq!(s.state(), State::Uninitialised);
        s.init_password("correct horse").unwrap();
        let k1 = s.derive_subkey("footage").unwrap();
        drop(s);
        let mut s = fast_store(d.path());
        assert_eq!(s.state(), State::Locked);
        assert!(matches!(s.derive_subkey("footage"), Err(KeyError::Locked(_))));
        for _ in 0..MAX_ATTEMPTS {
            assert!(!s.unlock_password("wrong").unwrap());
        }
        assert!(matches!(s.unlock_password("correct horse"), Err(KeyError::RateLimited { .. })));
        // A reload restores the lockout.
        let mut s = fast_store(d.path());
        assert!(matches!(s.unlock_password("correct horse"), Err(KeyError::RateLimited { .. })));
        // Expire it (write a past lockout) and unlock.
        std::fs::remove_file(d.path().join(LOCKOUT_STATE_FILE)).unwrap();
        let mut s = fast_store(d.path());
        assert!(s.unlock_password("correct horse").unwrap());
        assert_eq!(*s.derive_subkey("footage").unwrap(), *k1);
    }

    #[test]
    fn tampered_or_downgraded_blob_is_rejected() {
        let d = tempfile::tempdir().unwrap();
        let mut s = fast_store(d.path());
        s.init_password("pw-1").unwrap();
        let path = d.path().join(BLOB_FILE);
        let text = std::fs::read_to_string(&path).unwrap();
        let mut v: Value = serde_json::from_str(&text).unwrap();
        v["argon2_t"] = json!(2);
        std::fs::write(&path, serde_json::to_string(&v).unwrap()).unwrap();
        let s = fast_store(d.path());
        assert_eq!(s.state(), State::Uninitialised);
        assert!(s.status()["blob_error"].as_str().unwrap().contains("authentication failed"));
        v["argon2_t"] = json!(1);
        std::fs::write(&path, serde_json::to_string(&v).unwrap()).unwrap();
        let s = fast_store(d.path());
        assert!(s.status()["blob_error"].as_str().unwrap().contains("outside policy"));
        // Unauthenticated (no MAC): refused unless legacy migration is allowed.
        let mut v: Value = serde_json::from_str(&text).unwrap();
        v.as_object_mut().unwrap().remove("blob_mac");
        std::fs::write(&path, serde_json::to_string(&v).unwrap()).unwrap();
        assert!(fast_store(d.path()).status()["blob_error"].as_str().unwrap().contains("legacy"));
        let s = ZkStore::open(d.path(), "ctl-1", true).unwrap();
        assert_eq!(s.state(), State::Locked);
        assert!(fast_store(d.path()).status()["blob_error"].is_null(), "re-signed once");
    }

    #[test]
    fn export_and_none_methods() {
        let d = tempfile::tempdir().unwrap();
        let mut s = fast_store(d.path());
        let w = s.init_export().unwrap();
        assert_eq!(w.words.len(), 24);
        let k = s.derive_subkey("footage").unwrap();
        let mut s = fast_store(d.path());
        let mut wrong = w.words.clone();
        wrong.swap(0, 1);
        assert!(!s.unlock_export(&wrong).unwrap());
        assert!(s.unlock_export(&w.words).unwrap());
        assert_eq!(*s.derive_subkey("footage").unwrap(), *k);
        let mut s = fast_store(d.path());
        assert!(s.unlock_export(std::slice::from_ref(&*w.hex)).unwrap());
        let d2 = tempfile::tempdir().unwrap();
        let mut s = fast_store(d2.path());
        s.init_none(true).unwrap();
        let mut s = fast_store(d2.path());
        s.start().unwrap();
        assert_eq!(s.state(), State::Unlocked);
    }
}
