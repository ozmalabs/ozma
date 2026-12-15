// SPDX-License-Identifier: AGPL-3.0-only
//! The audit log: v2 hash chain compatible with `controller/audit_log.py`.
//!
//! * Daily JSONL files `audit-YYYYMMDD.jsonl` (local date), mode 0600 in a
//!   0700 directory, one `O_APPEND` write plus fsync per entry.
//! * v2 entry: `{"v": 2, "alg", "ts", "type", "source", "severity", "data",
//!   "prev_hash", "hash"}`; `hash` is SHA-256 (`alg: "sha256"`) or
//!   HMAC-SHA-256 (`alg: "hmac-sha256"`, key from `OZMA_AUDIT_HMAC_KEY_FILE`)
//!   over the canonical JSON of every other field ([`crate::pyjson::canonical`]).
//!   The first entry's `prev_hash` is `"genesis"`.
//! * Head state sidecar `audit-YYYYMMDD.head.json`: `{v: 1, file, genesis,
//!   size, entries, head, mode, keyed_from, key_id}` plus, when keyed, `mac`
//!   (HMAC over the canonical state without `mac`).
//! * v1 entries (no `v`/`prev_hash`) verify with the 32-hex truncated hash
//!   of `f"{ts}:{type}:{source}:{json.dumps(data, sort_keys=True)}:{prev}"`,
//!   with genesis restart boundaries counted.
//!
//! [`verify_file`] returns the same fields and reasons as
//! `AuditLogger.verify_chain`, so a file either implementation wrote gives
//! the same verdict in both. [`AuditLog`] appends the same way
//! `AuditLogger.log_event` does and refuses to extend a chain that does not
//! verify.

use std::io::Write;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

use hmac::{Hmac, Mac};
use serde::Serialize;
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};

use crate::keyfile::hex;
use crate::pyjson;

pub const GENESIS: &str = "genesis";
pub const ENTRY_VERSION: u64 = 2;
pub const STATE_VERSION: u64 = 1;
pub const ALG_SHA256: &str = "sha256";
pub const ALG_HMAC_SHA256: &str = "hmac-sha256";
pub const MODE_UNKEYED: &str = "unkeyed";
pub const MODE_KEYED: &str = "keyed";
pub const HMAC_KEY_ENV: &str = "OZMA_AUDIT_HMAC_KEY_FILE";
pub const MIN_HMAC_KEY_BYTES: usize = 32;

#[derive(Debug, thiserror::Error)]
pub enum AuditError {
    /// `AuditIntegrityError`.
    #[error("{0}")]
    Integrity(String),
    /// `AuditConfigError`.
    #[error("{0}")]
    Config(String),
    #[error("{0}")]
    Io(#[from] std::io::Error),
}

type HmacSha256 = Hmac<Sha256>;

fn hmac_hex(key: &[u8], data: &[u8]) -> String {
    let mut m = HmacSha256::new_from_slice(key).expect("HMAC takes any key length");
    m.update(data);
    hex(&m.finalize().into_bytes())
}

fn sha_hex(data: &[u8]) -> String {
    hex(&Sha256::digest(data))
}

fn ct_eq(a: &str, b: &str) -> bool {
    use subtle::ConstantTimeEq;
    a.len() == b.len() && bool::from(a.as_bytes().ct_eq(b.as_bytes()))
}

/// `_key_id`.
pub fn key_id(key: &[u8]) -> String {
    let mut d = b"ozma-audit-key-id:".to_vec();
    d.extend_from_slice(key);
    sha_hex(&d)[..16].to_string()
}

/// `_state_path`: `audit-YYYYMMDD.head.json` beside the log.
pub fn state_path(log: &Path) -> PathBuf {
    let stem = log.file_stem().and_then(|s| s.to_str()).unwrap_or_default();
    log.with_file_name(format!("{stem}.head.json"))
}

fn state_mac(state: &Map<String, Value>, key: &[u8]) -> Result<String, AuditError> {
    let mut payload = state.clone();
    payload.remove("mac");
    let text = pyjson::canonical(&Value::Object(payload)).map_err(|e| AuditError::Integrity(e.to_string()))?;
    Ok(hmac_hex(key, text.as_bytes()))
}

/// `_legacy_hash`.
fn legacy_hash(ts: &Value, event_type: &Value, source: &Value, data: &Value, prev: &str) -> Option<String> {
    let content = format!(
        "{}:{}:{}:{}:{}",
        pyjson::py_str(ts),
        pyjson::py_str(event_type),
        pyjson::py_str(source),
        pyjson::legacy_v1(data).ok()?,
        prev
    );
    Some(sha_hex(content.as_bytes())[..32].to_string())
}

/// Load the HMAC key named by `OZMA_AUDIT_HMAC_KEY_FILE` (`_load_hmac_key`).
pub fn load_hmac_key_from_env() -> Result<Option<Vec<u8>>, AuditError> {
    match std::env::var(HMAC_KEY_ENV).ok().map(|s| s.trim().to_string()).filter(|s| !s.is_empty()) {
        None => Ok(None),
        Some(p) => load_hmac_key(Path::new(&p)).map(Some),
    }
}

/// Read an HMAC key file: regular, 0600, at most 64 KiB, at least 32 bytes.
pub fn load_hmac_key(path: &Path) -> Result<Vec<u8>, AuditError> {
    let f = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(path)
        .map_err(|e| AuditError::Config(format!("audit HMAC key file {} is unavailable: {e}", path.display())))?;
    let md = f.metadata()?;
    if !md.is_file() {
        return Err(AuditError::Config(format!("audit HMAC key file {} is not a regular file", path.display())));
    }
    if md.mode() & 0o077 != 0 {
        return Err(AuditError::Config(format!(
            "audit HMAC key file {} must be mode 0600 (not group/other accessible)",
            path.display()
        )));
    }
    if md.len() > 65536 {
        return Err(AuditError::Config(format!("audit HMAC key file {} is too large", path.display())));
    }
    let data = std::fs::read(path)?;
    if data.len() < MIN_HMAC_KEY_BYTES {
        return Err(AuditError::Config(format!(
            "audit HMAC key file {} must contain at least {MIN_HMAC_KEY_BYTES} bytes",
            path.display()
        )));
    }
    Ok(data)
}

/// `_read_entries`.
pub fn read_entries(path: &Path) -> Result<Vec<Map<String, Value>>, AuditError> {
    let raw = std::fs::read(path).map_err(|e| AuditError::Integrity(format!("could not read audit log {}: {e}", path.display())))?;
    if raw.is_empty() {
        return Ok(Vec::new());
    }
    if !raw.ends_with(b"\n") {
        return Err(AuditError::Integrity(format!("audit log {} ends with a partial entry", path.display())));
    }
    let mut entries = Vec::new();
    for (i, line) in split_lines(&raw).into_iter().enumerate() {
        let n = i + 1;
        if line.iter().all(u8::is_ascii_whitespace) {
            return Err(AuditError::Integrity(format!("audit log {} has a blank line at {n}", path.display())));
        }
        let v: Value = serde_json::from_slice(line)
            .map_err(|e| AuditError::Integrity(format!("audit log {} has invalid JSON at line {n}: {e}", path.display())))?;
        match v {
            Value::Object(m) => entries.push(m),
            _ => return Err(AuditError::Integrity(format!("audit log {} line {n} is not an object", path.display()))),
        }
    }
    Ok(entries)
}

/// `bytes.splitlines()`: `\n`, `\r\n` and `\r`.
fn split_lines(raw: &[u8]) -> Vec<&[u8]> {
    let mut out = Vec::new();
    let mut start = 0;
    let mut i = 0;
    while i < raw.len() {
        match raw[i] {
            b'\n' => {
                out.push(&raw[start..i]);
                start = i + 1;
            }
            b'\r' => {
                out.push(&raw[start..i]);
                if raw.get(i + 1) == Some(&b'\n') {
                    i += 1;
                }
                start = i + 1;
            }
            _ => {}
        }
        i += 1;
    }
    if start < raw.len() {
        out.push(&raw[start..]);
    }
    out
}

/// `_read_state`.
pub fn read_state(path: &Path) -> Result<Map<String, Value>, AuditError> {
    let raw = std::fs::read(path).map_err(|e| AuditError::Integrity(format!("audit head state {} is unreadable: {e}", path.display())))?;
    let v: Value = serde_json::from_slice(&raw)
        .map_err(|e| AuditError::Integrity(format!("audit head state {} is unreadable: {e}", path.display())))?;
    let Value::Object(state) = v else {
        return Err(AuditError::Integrity(format!("audit head state {} is not an object", path.display())));
    };
    if state.get("v") != Some(&json!(STATE_VERSION)) {
        return Err(AuditError::Integrity(format!(
            "audit head state {} has unsupported version {:?}",
            path.display(),
            state.get("v")
        )));
    }
    match state.get("mode").and_then(Value::as_str) {
        Some(MODE_UNKEYED | MODE_KEYED) => Ok(state),
        other => Err(AuditError::Integrity(format!("audit head state {} has invalid mode {other:?}", path.display()))),
    }
}

/// The result of verifying one file (`verify_chain`'s dict).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Verification {
    pub ok: bool,
    pub entries: usize,
    pub broken_at: Option<usize>,
    pub reason: Option<String>,
    pub truncated: bool,
    pub head_verified: bool,
    pub state_stale: bool,
    pub keyed: bool,
    pub legacy: bool,
    pub legacy_boundaries: usize,
    pub keyed_from: Option<i64>,
    pub warnings: Vec<String>,
    pub file: String,
    pub warning: Option<String>,
}

fn unkeyed_warning(key: Option<&[u8]>) -> Option<String> {
    key.is_none().then(|| {
        "audit chain is unkeyed (SHA-256 only); a writer with file access can re-chain it. \
         Configure OZMA_AUDIT_HMAC_KEY_FILE for HMAC mode."
            .to_string()
    })
}

struct Inferred {
    keyed: bool,
    keyed_from: Option<i64>,
}

fn is_v2_value(e: &Map<String, Value>) -> bool {
    e.get("v") == Some(&json!(ENTRY_VERSION))
}

/// `_verification_state`.
fn verification_state(entries: &[Map<String, Value>], state: Option<&Map<String, Value>>) -> Inferred {
    if let Some(s) = state {
        if s.get("mode").and_then(Value::as_str) == Some(MODE_KEYED) {
            let kf = s.get("keyed_from").and_then(|v| if v.is_i64() || v.is_u64() { v.as_i64() } else { None });
            return Inferred {
                keyed: true,
                keyed_from: Some(kf.unwrap_or(0)),
            };
        }
        return Inferred { keyed: false, keyed_from: None };
    }
    if let Some(i) = entries.iter().position(|e| e.get("alg").and_then(Value::as_str) == Some(ALG_HMAC_SHA256)) {
        return Inferred {
            keyed: true,
            keyed_from: Some(i as i64),
        };
    }
    Inferred { keyed: false, keyed_from: None }
}

struct Outcome {
    ok: bool,
    broken_at: Option<usize>,
    reason: Option<String>,
    truncated: bool,
    head_verified: bool,
    state_stale: bool,
    keyed: bool,
    legacy: bool,
    legacy_boundaries: usize,
    keyed_from: Option<i64>,
    warnings: Vec<String>,
}

impl Outcome {
    fn into_verification(self, entries: usize) -> Verification {
        Verification {
            ok: self.ok,
            entries,
            broken_at: self.broken_at,
            reason: self.reason,
            truncated: self.truncated,
            head_verified: self.head_verified,
            state_stale: self.state_stale,
            keyed: self.keyed,
            legacy: self.legacy,
            legacy_boundaries: self.legacy_boundaries,
            keyed_from: self.keyed_from,
            warnings: self.warnings,
            file: String::new(),
            warning: None,
        }
    }
}

/// Raw state value of `keyed_from` as Python's `isinstance(x, int) and x >= 0`.
fn int_field(state: &Map<String, Value>, k: &str) -> Option<i64> {
    state.get(k).filter(|v| v.is_i64() || v.is_u64()).and_then(Value::as_i64)
}

/// `_verify_entries`.
fn verify_entries(
    entries: &[Map<String, Value>],
    state: Option<&Map<String, Value>>,
    key: Option<&[u8]>,
    path: Option<&Path>,
    state_file: Option<&Path>,
) -> Outcome {
    let mut warnings: Vec<String> = Vec::new();
    let mut legacy_boundaries = 0usize;
    let mut legacy_seen = false;
    let mut broken_at: Option<usize> = None;
    let mut reason: Option<String> = None;
    let mut head_verified = false;
    let mut truncated = false;
    let mut state_stale = false;

    let inferred = verification_state(entries, state);
    let keyed = inferred.keyed;
    let keyed_from = inferred.keyed_from;

    macro_rules! fail {
        ($reason:expr, $truncated:expr, $keyed:expr) => {
            return Outcome {
                ok: false,
                broken_at: Some(0),
                reason: Some($reason.to_string()),
                truncated: $truncated,
                head_verified: false,
                state_stale,
                keyed: $keyed,
                legacy: legacy_seen,
                legacy_boundaries,
                keyed_from,
                warnings,
            }
        };
    }

    if let Some(s) = state {
        if s.get("mode").and_then(Value::as_str) == Some(MODE_KEYED) {
            let Some(key) = key else {
                fail!(format!("audit chain is keyed but no HMAC key is configured ({HMAC_KEY_ENV})"), false, true);
            };
            let mac_ok = match (s.get("mac").and_then(Value::as_str), state_mac(s, key)) {
                (Some(stored), Ok(expected)) => ct_eq(stored, &expected),
                _ => false,
            };
            if !mac_ok {
                fail!("audit head state authentication failed (wrong key or tampered state)", false, true);
            }
            if s.get("key_id").and_then(Value::as_str) != Some(key_id(key).as_str()) {
                fail!("audit HMAC key does not match keyed state", false, true);
            }
            if let Some(p) = path {
                let name = p.file_name().and_then(|n| n.to_str()).unwrap_or_default();
                if s.get("file").and_then(Value::as_str) != Some(name) {
                    fail!("audit head state belongs to a different file", false, true);
                }
            }
            // verification_state gives 0 for a non-int keyed_from; Python
            // then sees the int 0 and accepts it, so mirror that.
            if keyed_from.is_none_or(|k| k < 0) {
                fail!("audit head state has invalid keyed_from", false, true);
            }
        } else {
            if keyed {
                fail!("keyed audit entries found with an unkeyed head state (possible downgrade)", false, true);
            }
            if key.is_some() {
                warnings.push("key configured but stored chain mode is unkeyed; append will upgrade it".into());
            }
        }
    }

    if state.is_none() {
        warnings.push("no head state file; truncation and whole-file re-chaining cannot be detected".into());
        if key.is_some() && entries.iter().any(is_v2_value) && keyed_from.is_none() {
            fail!("v2 audit chain has no keyed state while an HMAC key is configured (possible downgrade)", false, false);
        }
        if keyed && key.is_none() {
            fail!("keyed audit entries found but no HMAC key is configured", false, true);
        }
    }

    let mut actual_size = 0u64;
    if let Some(p) = path.filter(|p| p.exists()) {
        if let Ok(md) = std::fs::metadata(p) {
            actual_size = md.len();
            let mode = md.mode() & 0o7777;
            if mode & 0o077 != 0 {
                warnings.push(format!("audit log mode is 0o{mode:o}; expected 0600"));
            }
        }
    }
    if let Some(s) = state {
        let state_size = int_field(s, "size");
        let state_entries = int_field(s, "entries");
        if let Some(sz) = state_size {
            if (actual_size as i64) < sz {
                truncated = true;
            } else if (actual_size as i64) > sz {
                state_stale = true;
                warnings.push("audit head state is behind the log (possible crash after append); full chain will be re-verified".into());
            }
        }
        if let Some(n) = state_entries {
            if (entries.len() as i64) < n {
                truncated = true;
            } else if (entries.len() as i64) > n {
                state_stale = true;
                warnings.push("audit head state entry count is behind the log".into());
            }
        }
    }
    if let Some(sp) = state_file.filter(|p| p.exists()) {
        if let Ok(md) = std::fs::metadata(sp) {
            let mode = md.mode() & 0o7777;
            if mode & 0o077 != 0 {
                warnings.push(format!("audit head state mode is 0o{mode:o}; expected 0600"));
            }
        }
    }
    if truncated {
        fail!("audit log is shorter than persisted head state (truncated)", true, keyed);
    }

    for (index, entry) in entries.iter().enumerate() {
        let null = Value::Null;
        let get = |k: &str| entry.get(k).unwrap_or(&null);
        let (ts, event_type, source, data) = (get("ts"), get("type"), get("source"), get("data"));
        let stored_hash = entry.get("hash").and_then(Value::as_str);
        if ts.is_null() || event_type.is_null() || source.is_null() || data.is_null() || stored_hash.is_none() {
            broken_at = Some(index);
            reason = Some("audit entry is missing required fields".into());
            break;
        }
        let stored_hash = stored_hash.expect("checked");
        let is_v2 = entry.contains_key("v") || entry.contains_key("prev_hash");
        if is_v2 {
            const ALLOWED: [&str; 9] = ["v", "alg", "ts", "type", "source", "severity", "data", "prev_hash", "hash"];
            let mut unexpected: Vec<&str> = entry.keys().map(String::as_str).filter(|k| !ALLOWED.contains(k)).collect();
            if !unexpected.is_empty() {
                unexpected.sort();
                broken_at = Some(index);
                reason = Some(format!("audit v2 entry contains unexpected fields: {}", unexpected.join(", ")));
                break;
            }
            if !is_v2_value(entry) {
                broken_at = Some(index);
                reason = Some(format!("unsupported audit entry version {}", py_repr(get("v"))));
                break;
            }
            if !entry.contains_key("severity") {
                broken_at = Some(index);
                reason = Some("audit v2 entry is missing severity".into());
                break;
            }
            if index == 0 {
                if get("prev_hash").as_str() != Some(GENESIS) {
                    broken_at = Some(index);
                    reason = Some("audit chain does not start at genesis (prefix truncation or missing first entry)".into());
                    break;
                }
            } else if get("prev_hash") != entries[index - 1].get("hash").unwrap_or(&null) {
                broken_at = Some(index);
                reason = Some("audit chain prev_hash does not match previous entry".into());
                break;
            }
            let algorithm = get("alg");
            let canonical = json!({
                "v": get("v"), "alg": algorithm, "ts": ts, "type": event_type, "source": source,
                "severity": get("severity"), "data": data, "prev_hash": get("prev_hash"),
            });
            let Ok(encoded) = pyjson::canonical(&canonical) else {
                broken_at = Some(index);
                reason = Some("audit entry is not canonical JSON".into());
                break;
            };
            let expected = match algorithm.as_str() {
                Some(ALG_HMAC_SHA256) => {
                    let Some(key) = key else {
                        broken_at = Some(index);
                        reason = Some(format!("keyed audit entry found but no HMAC key is configured ({HMAC_KEY_ENV})"));
                        break;
                    };
                    if keyed_from.is_some_and(|k| (index as i64) < k) {
                        broken_at = Some(index);
                        reason = Some("keyed audit entry appears before recorded keyed boundary".into());
                        break;
                    }
                    hmac_hex(key, encoded.as_bytes())
                }
                Some(ALG_SHA256) => {
                    if keyed && keyed_from.is_some_and(|k| index as i64 >= k) {
                        broken_at = Some(index);
                        reason = Some("audit chain downgraded to unkeyed SHA-256 after keyed state".into());
                        break;
                    }
                    sha_hex(encoded.as_bytes())
                }
                _ => {
                    broken_at = Some(index);
                    reason = Some(format!("unsupported audit algorithm {}", py_repr(algorithm)));
                    break;
                }
            };
            if !ct_eq(&expected, stored_hash) {
                broken_at = Some(index);
                reason = Some("audit entry hash mismatch (field tampering)".into());
                break;
            }
        } else {
            legacy_seen = true;
            let expected_prev = if index == 0 {
                GENESIS.to_string()
            } else {
                entries[index - 1].get("hash").and_then(Value::as_str).unwrap_or_default().to_string()
            };
            let expected = legacy_hash(ts, event_type, source, data, &expected_prev);
            if expected.as_deref().is_some_and(|e| ct_eq(e, stored_hash)) {
                // linked
            } else if index > 0 {
                let genesis = legacy_hash(ts, event_type, source, data, GENESIS);
                if genesis.as_deref().is_some_and(|g| ct_eq(g, stored_hash)) {
                    legacy_boundaries += 1;
                } else {
                    broken_at = Some(index);
                    reason = Some("legacy audit entry hash mismatch".into());
                    break;
                }
            } else {
                broken_at = Some(index);
                reason = Some("legacy audit entry does not start at genesis".into());
                break;
            }
        }
    }

    if reason.is_none() {
        if let Some(s) = state {
            if let Some(p) = path.filter(|p| p.exists()) {
                actual_size = std::fs::metadata(p).map(|m| m.len()).unwrap_or(actual_size);
            }
            if !state_stale {
                if int_field(s, "size").is_some_and(|sz| actual_size as i64 != sz) {
                    broken_at = None;
                    reason = Some("audit log size does not match persisted head state".into());
                } else if int_field(s, "entries").is_some_and(|n| entries.len() as i64 != n) {
                    broken_at = None;
                    reason = Some("audit entry count does not match persisted head state".into());
                } else if entries.last().is_some_and(|e| s.get("head") != e.get("hash")) {
                    broken_at = None;
                    reason = Some("audit head hash does not match persisted head state (log re-chained or rewritten)".into());
                } else {
                    head_verified = true;
                }
            } else {
                let state_entries = int_field(s, "entries");
                let prefix_intact = (state_entries == Some(0) && s.get("head").and_then(Value::as_str) == Some(GENESIS))
                    || state_entries.is_some_and(|n| {
                        n > 0 && (n as usize) <= entries.len() && entries[n as usize - 1].get("hash") == s.get("head")
                    });
                if !prefix_intact {
                    broken_at = None;
                    reason = Some(
                        "audit head state is stale but its persisted head is not at the recorded position (log re-chained or rewritten)"
                            .into(),
                    );
                } else {
                    warnings.push("head state was stale; verified the recorded prefix and accepted the appended tail".into());
                    head_verified = false;
                }
            }
        }
    }
    if legacy_seen {
        warnings.push(
            "legacy v1 entries authenticate ts/type/source/data/prev only; their severity and prev_hash were not persisted in the hash"
                .into(),
        );
    }
    Outcome {
        ok: broken_at.is_none() && reason.is_none(),
        broken_at,
        reason,
        truncated,
        head_verified,
        state_stale,
        keyed,
        legacy: legacy_seen,
        legacy_boundaries,
        keyed_from,
        warnings,
    }
}

/// Python's `repr` for the values interpolated into reasons.
fn py_repr(v: &Value) -> String {
    match v {
        Value::String(s) => format!("'{s}'"),
        other => pyjson::py_str(other),
    }
}

fn failed(path: &Path, reason: String, key: Option<&[u8]>) -> Verification {
    Verification {
        ok: false,
        entries: 0,
        broken_at: None,
        reason: Some(reason),
        truncated: false,
        head_verified: false,
        state_stale: false,
        keyed: key.is_some(),
        legacy: false,
        legacy_boundaries: 0,
        keyed_from: None,
        warnings: Vec::new(),
        file: path.display().to_string(),
        warning: unkeyed_warning(key),
    }
}

/// `AuditLogger.verify_chain(path, key=key)`.
pub fn verify_file(path: &Path, key: Option<&[u8]>) -> Verification {
    if !path.exists() {
        return Verification {
            ok: true,
            entries: 0,
            broken_at: None,
            reason: None,
            truncated: false,
            head_verified: false,
            state_stale: false,
            keyed: key.is_some(),
            legacy: false,
            legacy_boundaries: 0,
            keyed_from: None,
            warnings: Vec::new(),
            file: path.display().to_string(),
            warning: unkeyed_warning(key),
        };
    }
    let sp = state_path(path);
    let entries = match read_entries(path) {
        Ok(e) => e,
        Err(e) => return failed(path, e.to_string(), key),
    };
    let state = if sp.exists() {
        match read_state(&sp) {
            Ok(s) => Some(s),
            Err(e) => return failed(path, e.to_string(), key),
        }
    } else {
        None
    };
    let mut v = verify_entries(&entries, state.as_ref(), key, Some(path), Some(&sp)).into_verification(entries.len());
    v.file = path.display().to_string();
    v.warning = unkeyed_warning(key);
    v
}

fn atomic_write(path: &Path, data: &[u8]) -> Result<(), AuditError> {
    let dir = path.parent().unwrap_or(Path::new("."));
    let mut tmp = tempfile::Builder::new()
        .prefix(&format!(".{}.", path.file_name().and_then(|n| n.to_str()).unwrap_or("state")))
        .suffix(".tmp")
        .tempfile_in(dir)?;
    tmp.as_file().set_permissions(std::fs::Permissions::from_mode(0o600))?;
    tmp.write_all(data)?;
    tmp.as_file().sync_all()?;
    tmp.persist(path).map_err(|e| AuditError::Io(e.error))?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    if let Ok(d) = std::fs::File::open(dir) {
        let _ = d.sync_all();
    }
    Ok(())
}

fn state_bytes(state: &Map<String, Value>, key: Option<&[u8]>) -> Result<Vec<u8>, AuditError> {
    let mut payload = state.clone();
    if payload.get("mode").and_then(Value::as_str) == Some(MODE_KEYED) {
        let key = key.ok_or_else(|| AuditError::Integrity("refusing to persist keyed audit state without the HMAC key".into()))?;
        let mac = state_mac(&payload, key)?;
        payload.insert("mac".into(), Value::String(mac));
    } else {
        payload.remove("mac");
    }
    let text = pyjson::canonical(&Value::Object(payload)).map_err(|e| AuditError::Integrity(e.to_string()))?;
    Ok(format!("{text}\n").into_bytes())
}

struct Open {
    file: std::fs::File,
    path: PathBuf,
    date: String,
    state: Map<String, Value>,
    prev_hash: String,
    count: usize,
}

/// An appending audit log (`AuditLogger` with `enabled=True`). One writer
/// per directory, as in Python.
pub struct AuditLog {
    dir: PathBuf,
    key: Option<Vec<u8>>,
    open: Option<Open>,
}

impl std::fmt::Debug for AuditLog {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AuditLog").field("dir", &self.dir).field("keyed", &self.key.is_some()).finish()
    }
}

fn today() -> String {
    chrono::Local::now().format("%Y%m%d").to_string()
}

impl AuditLog {
    pub fn new(dir: impl Into<PathBuf>, key: Option<Vec<u8>>) -> Self {
        Self {
            dir: dir.into(),
            key,
            open: None,
        }
    }

    pub fn keyed(&self) -> bool {
        self.key.is_some()
    }

    pub fn current_path(&self) -> Option<&Path> {
        self.open.as_ref().map(|o| o.path.as_path())
    }

    fn prepare_dir(&self) -> Result<(), AuditError> {
        std::fs::DirBuilder::new().recursive(true).mode(0o700).create(&self.dir)?;
        let md = std::fs::symlink_metadata(&self.dir)?;
        if md.file_type().is_symlink() || !md.is_dir() {
            return Err(AuditError::Config(format!("audit directory {} is not a safe directory", self.dir.display())));
        }
        let _ = std::fs::set_permissions(&self.dir, std::fs::Permissions::from_mode(0o700));
        Ok(())
    }

    fn ensure_open(&mut self, date: &str) -> Result<(), AuditError> {
        self.prepare_dir()?;
        if self.open.as_ref().is_some_and(|o| o.date == date) {
            return Ok(());
        }
        self.open = None;
        self.open_date(date)
    }

    /// `_open_date_locked`.
    fn open_date(&mut self, date: &str) -> Result<(), AuditError> {
        let path = self.dir.join(format!("audit-{date}.jsonl"));
        let sp = state_path(&path);
        let entries = if path.exists() { read_entries(&path)? } else { Vec::new() };
        let stored = if sp.exists() { Some(read_state(&sp)?) } else { None };
        let key = self.key.as_deref();
        let v = verify_entries(&entries, stored.as_ref(), key, Some(&path), Some(&sp));
        if !v.ok {
            return Err(AuditError::Integrity(format!(
                "refusing to append to untrusted audit log {}: {}",
                path.display(),
                v.reason.unwrap_or_else(|| "audit chain verification failed".into())
            )));
        }
        let inferred = verification_state(&entries, stored.as_ref());
        let (mode, keyed_from) = match &stored {
            None => {
                let mode = if key.is_some() { MODE_KEYED } else { MODE_UNKEYED };
                let mut kf = inferred.keyed_from;
                if mode == MODE_KEYED && kf.is_none() {
                    kf = Some(entries.len() as i64);
                }
                (mode, kf.map(Value::from).unwrap_or(Value::Null))
            }
            Some(s) => {
                let stored_keyed = s.get("mode").and_then(Value::as_str) == Some(MODE_KEYED);
                let mode = if stored_keyed || key.is_some() { MODE_KEYED } else { MODE_UNKEYED };
                if mode == MODE_KEYED && !stored_keyed {
                    (mode, Value::from(entries.len() as i64))
                } else {
                    (mode, s.get("keyed_from").cloned().unwrap_or(Value::Null))
                }
            }
        };
        if mode == MODE_KEYED && key.is_none() {
            return Err(AuditError::Integrity(format!(
                "audit log {} is keyed but {HMAC_KEY_ENV} is not configured",
                path.display()
            )));
        }
        let head = entries
            .last()
            .and_then(|e| e.get("hash"))
            .and_then(Value::as_str)
            .unwrap_or(GENESIS)
            .to_string();
        let size = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
        let mut state = Map::new();
        state.insert("v".into(), json!(STATE_VERSION));
        state.insert("file".into(), json!(path.file_name().and_then(|n| n.to_str()).unwrap_or_default()));
        state.insert("genesis".into(), json!(GENESIS));
        state.insert("size".into(), json!(size));
        state.insert("entries".into(), json!(entries.len()));
        state.insert("head".into(), json!(head));
        state.insert("mode".into(), json!(mode));
        state.insert("keyed_from".into(), keyed_from);
        state.insert(
            "key_id".into(),
            if mode == MODE_KEYED { json!(key_id(key.expect("checked"))) } else { Value::Null },
        );
        atomic_write(&sp, &state_bytes(&state, key)?)?;
        let file = std::fs::OpenOptions::new()
            .append(true)
            .create(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
            .open(&path)
            .map_err(|e| AuditError::Integrity(format!("could not open audit log {}: {e}", path.display())))?;
        if !file.metadata()?.is_file() {
            return Err(AuditError::Integrity(format!("audit log {} is not a regular file", path.display())));
        }
        file.set_permissions(std::fs::Permissions::from_mode(0o600))?;
        self.open = Some(Open {
            file,
            path,
            date: date.to_string(),
            state,
            prev_hash: head,
            count: entries.len(),
        });
        Ok(())
    }

    /// `log_event`: append one entry; returns its hash.
    pub fn append(&mut self, event_type: &str, source: &str, data: Value, severity: &str) -> Result<String, AuditError> {
        self.append_at(event_type, source, data, severity, crate::jwt::now_secs(), &today())
    }

    /// [`AuditLog::append`] with an explicit time and file date (tests).
    pub fn append_at(&mut self, event_type: &str, source: &str, data: Value, severity: &str, ts: f64, date: &str) -> Result<String, AuditError> {
        if !data.is_object() {
            return Err(AuditError::Integrity("audit data must be an object".into()));
        }
        self.ensure_open(date)?;
        let key = self.key.clone();
        let open = self.open.as_mut().expect("opened");
        let alg = if key.is_some() { ALG_HMAC_SHA256 } else { ALG_SHA256 };
        let mut entry = json!({
            "v": ENTRY_VERSION, "alg": alg, "ts": ts, "type": event_type, "source": source,
            "severity": severity, "data": data, "prev_hash": open.prev_hash,
        });
        let encoded = pyjson::canonical(&entry).map_err(|e| AuditError::Integrity(e.to_string()))?;
        let hash = match &key {
            Some(k) => hmac_hex(k, encoded.as_bytes()),
            None => sha_hex(encoded.as_bytes()),
        };
        entry["hash"] = Value::String(hash.clone());
        let line = format!("{}\n", pyjson::canonical(&entry).map_err(|e| AuditError::Integrity(e.to_string()))?);
        open.file.write_all(line.as_bytes())?;
        open.file.sync_all()?;
        open.prev_hash = hash.clone();
        open.count += 1;
        let size = open.file.metadata()?.len();
        open.state.insert("size".into(), json!(size));
        open.state.insert("entries".into(), json!(open.count));
        open.state.insert("head".into(), json!(hash));
        let sp = state_path(&open.path);
        let bytes = state_bytes(&open.state, key.as_deref())?;
        atomic_write(&sp, &bytes)?;
        Ok(hash)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixtures() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/python/audit")
    }

    fn only_log(dir: &Path) -> PathBuf {
        std::fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().path())
            .find(|p| p.extension().is_some_and(|e| e == "jsonl"))
            .unwrap()
    }

    fn copy_dir(src: &Path) -> tempfile::TempDir {
        let dst = tempfile::tempdir().unwrap();
        for e in std::fs::read_dir(src).unwrap() {
            let p = e.unwrap().path();
            let to = dst.path().join(p.file_name().unwrap());
            std::fs::copy(&p, &to).unwrap();
            std::fs::set_permissions(&to, std::fs::Permissions::from_mode(0o600)).unwrap();
        }
        dst
    }

    fn hmac_key() -> Vec<u8> {
        std::fs::read(fixtures().join("hmac.key")).unwrap()
    }

    #[test]
    fn python_unkeyed_chain_verifies() {
        let v = verify_file(&only_log(&fixtures().join("unkeyed")), None);
        assert!(v.ok, "{v:?}");
        assert_eq!((v.entries, v.head_verified, v.keyed), (4, true, false));
    }

    #[test]
    fn python_keyed_chain_verifies_only_with_its_key() {
        let log = only_log(&fixtures().join("keyed"));
        let v = verify_file(&log, Some(&hmac_key()));
        assert!(v.ok && v.head_verified && v.keyed, "{v:?}");
        let none = verify_file(&log, None);
        assert_eq!(none.reason.as_deref(), Some("audit chain is keyed but no HMAC key is configured (OZMA_AUDIT_HMAC_KEY_FILE)"));
        let wrong = verify_file(&log, Some(&[1u8; 32]));
        assert!(!wrong.ok);
    }

    #[test]
    fn python_legacy_v1_chain_verifies_with_boundary() {
        let v = verify_file(&only_log(&fixtures().join("legacy")), None);
        assert!(v.ok, "{v:?}");
        assert!(v.legacy);
        assert_eq!(v.legacy_boundaries, 1);
    }

    #[test]
    fn tampering_and_truncation_are_detected() {
        let dir = copy_dir(&fixtures().join("unkeyed"));
        let log = only_log(dir.path());
        let text = std::fs::read_to_string(&log).unwrap();
        // Same length, so the head-state size check does not report truncation first.
        std::fs::write(&log, text.replacen("\"reset\"", "\"rebut\"", 1)).unwrap();
        let v = verify_file(&log, None);
        assert_eq!((v.ok, v.broken_at), (false, Some(1)));
        assert_eq!(v.reason.as_deref(), Some("audit entry hash mismatch (field tampering)"));
        let lines: Vec<&str> = text.lines().collect();
        std::fs::write(&log, format!("{}\n", lines[..3].join("\n"))).unwrap();
        let v = verify_file(&log, None);
        assert!(v.truncated && !v.ok, "{v:?}");
    }

    #[test]
    fn appending_continues_python_chains() {
        for (name, key) in [("unkeyed", None), ("keyed", Some(hmac_key()))] {
            let dir = copy_dir(&fixtures().join(name));
            let log = only_log(dir.path());
            let date = log.file_stem().unwrap().to_str().unwrap().trim_start_matches("audit-").to_string();
            let mut a = AuditLog::new(dir.path(), key.clone());
            a.append_at("login", "controller", json!({"user": "olga", "n": 1.5}), "info", 1797295800.125, &date).unwrap();
            a.append_at("logout", "controller", json!({}), "info", 1797295801.0, &date).unwrap();
            let v = verify_file(&log, key.as_deref());
            assert!(v.ok && v.head_verified, "{name}: {v:?}");
            assert_eq!(v.entries, 6);
        }
    }

    #[test]
    fn refuses_to_extend_a_broken_chain_and_upgrades_to_keyed() {
        let dir = copy_dir(&fixtures().join("unkeyed"));
        let log = only_log(dir.path());
        let date = log.file_stem().unwrap().to_str().unwrap().trim_start_matches("audit-").to_string();
        let mut a = AuditLog::new(dir.path(), Some(vec![5u8; 32]));
        a.append_at("x", "controller", json!({}), "info", 1.0, &date).unwrap();
        let v = verify_file(&log, Some(&[5u8; 32]));
        assert!(v.ok && v.keyed, "{v:?}");
        assert_eq!(v.keyed_from, Some(4));
        std::fs::write(&log, std::fs::read_to_string(&log).unwrap().replacen("\"a\"", "\"z\"", 1)).unwrap();
        let mut b = AuditLog::new(dir.path(), Some(vec![5u8; 32]));
        assert!(matches!(b.append_at("x", "c", json!({}), "info", 2.0, &date), Err(AuditError::Integrity(_))));
    }
}
