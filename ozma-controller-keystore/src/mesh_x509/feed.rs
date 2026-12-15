// SPDX-License-Identifier: AGPL-3.0-only
//! The revocation feed body and wire form, `mesh_revocations.py`'s
//! `canonical_revocation_body`, `signature_entry` and `build_feed`.
//!
//! [`normalise_fingerprint`], [`normalise_serial`], [`canonical_body`],
//! [`signature_entry`] and [`build_feed`] are copied unchanged from
//! `ozma-mesh-connect/src/revocations.rs` (R-mesh-connect, `4929e3b60`), so
//! the core checks a payload against the bytes the port builds (and Python
//! builds: the port's body is byte-identical to Python's, `tests/pki.rs`
//! there). [`check_payload`] is the core's `mesh-revocation-feed-v1` rule.

use serde_json::{json, Value};

use crate::util::{parse_rfc3339, sha256_hex, B64};
use base64::Engine;

pub const FEED_VERSION: u64 = 1;
pub const MAX_FEED_TTL_SECONDS: i64 = 3600;
pub const MAX_REASON_CHARS: usize = 512;
pub const SIGNATURE_ALGORITHM: &str = "ecdsa-p256-sha256";
/// Largest signed body the core accepts (about 6000 entries).
pub const MAX_PAYLOAD_BYTES: usize = 1 << 20;
/// `issued_at` may differ from the core's clock by this much
/// (`mesh_ca.CLOCK_SKEW`).
pub const ISSUED_AT_SKEW_SECONDS: i64 = 300;

/// A typed failure with the legacy `code` and message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CodeError {
    pub code: String,
    pub message: String,
}

impl CodeError {
    pub fn new(code: &str, message: impl Into<String>) -> Self {
        Self { code: code.into(), message: message.into() }
    }
}

/// `normalise_fingerprint`.
pub fn normalise_fingerprint(value: &str) -> Result<String, CodeError> {
    let mut t = value.trim().to_lowercase();
    if let Some(r) = t.strip_prefix("sha256:") {
        t = r.to_string();
    }
    if t.chars().count() != 64 || !t.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err(CodeError::new("mesh_revocation_fingerprint_invalid", "certificate fingerprint must be 64 lowercase hex characters"));
    }
    Ok(t)
}

/// `normalise_serial` for a string.
pub fn normalise_serial(value: &str) -> Result<String, CodeError> {
    let mut t = value.trim().to_lowercase();
    if let Some(r) = t.strip_prefix("0x") {
        t = r.to_string();
    }
    if t.is_empty() || !t.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err(CodeError::new("mesh_revocation_serial_invalid", "certificate serial must be hexadecimal"));
    }
    let s = t.trim_start_matches('0');
    Ok(if s.is_empty() { "0".into() } else { s.into() })
}

fn prefix(s: &str, n: usize) -> String {
    s.chars().take(n).collect()
}

#[derive(Debug, Clone, PartialEq)]
pub struct RevocationEntry {
    pub fingerprint: String,
    pub serial: String,
    pub reason: String,
    pub revoked_at: f64,
}

/// `canonical_revocation_body`: compact UTF-8 JSON with sorted keys, entries
/// sorted by `(serial, fingerprint)`.
pub fn canonical_body(issued_at: &str, expires_at: &str, key_id: &str, entries: &[RevocationEntry]) -> Result<Vec<u8>, CodeError> {
    let mut revoked: Vec<(String, String, String)> = Vec::new();
    for e in entries {
        revoked.push((normalise_serial(&e.serial)?, normalise_fingerprint(&e.fingerprint)?, prefix(&e.reason, MAX_REASON_CHARS)));
    }
    revoked.sort_by(|a, b| (&a.0, &a.1).cmp(&(&b.0, &b.1)));
    let revoked: Vec<Value> = revoked.into_iter().map(|(s, f, r)| json!({"fingerprint": f, "reason": r, "serial": s})).collect();
    let body = json!({"expires_at": expires_at, "issued_at": issued_at, "key_id": normalise_fingerprint(key_id)?,
                      "revoked": revoked, "version": FEED_VERSION});
    Ok(serde_json::to_string(&body).unwrap_or_default().into_bytes())
}

/// `signature_entry`.
pub fn signature_entry(payload: &[u8], key_id: &str, signature: &[u8]) -> Value {
    json!({"key_id": key_id, "content_hash": sha256_hex(payload), "signed_payload": B64.encode(payload),
           "signature": B64.encode(signature), "signature_algorithm": SIGNATURE_ALGORITHM})
}

/// `build_feed` around the current CA's signed payload (plus `signatures`
/// when more than one CA signed).
pub fn build_feed(issued_at: &str, expires_at: &str, primary: &Value, payload: &[u8], all: Vec<Value>) -> Value {
    let revoked = serde_json::from_slice::<Value>(payload).ok().and_then(|v| v.get("revoked").cloned()).unwrap_or(json!([]));
    let mut feed = json!({
        "version": FEED_VERSION, "issued_at": issued_at, "expires_at": expires_at,
        "key_id": primary["key_id"], "revoked": revoked, "content_hash": primary["content_hash"],
        "signed_payload": primary["signed_payload"], "signature": primary["signature"],
        "signature_algorithm": primary["signature_algorithm"],
    });
    if all.len() > 1 {
        feed["signatures"] = Value::Array(all);
    }
    feed
}

/// The `mesh-revocation-feed-v1` rule: `payload` is exactly
/// `canonical_revocation_body` of its own fields (version 1, the five keys,
/// entries of three string members, normalised, sorted, compact, UTF-8),
/// names `key_id`, was issued within the clock skew of `now` and expires
/// 1..=3600 s after issue. Any other bytes are refused, so the CA key signs
/// only revocation bodies Python would sign.
pub fn check_payload(payload: &[u8], key_id: &str, now: i64) -> Result<(), String> {
    if payload.len() > MAX_PAYLOAD_BYTES {
        return Err("revocation body exceeds the size limit".into());
    }
    let v: Value = serde_json::from_slice(payload).map_err(|_| "revocation body is not JSON".to_string())?;
    let obj = v.as_object().ok_or("revocation body is not an object")?;
    let mut keys: Vec<&str> = obj.keys().map(String::as_str).collect();
    keys.sort_unstable();
    if keys != ["expires_at", "issued_at", "key_id", "revoked", "version"] {
        return Err("revocation body members are not version, issued_at, expires_at, key_id, revoked".into());
    }
    if !(obj["version"].is_u64() && obj["version"].as_u64() == Some(FEED_VERSION)) {
        return Err("revocation body version is not 1".into());
    }
    let text = |k: &str| obj[k].as_str().ok_or_else(|| format!("revocation body {k} is not a string"));
    let (issued_at, expires_at, body_key) = (text("issued_at")?, text("expires_at")?, text("key_id")?);
    if body_key != key_id {
        return Err("revocation body names another CA".into());
    }
    let issued = parse_rfc3339(issued_at).ok_or("revocation body issued_at is not RFC 3339")?;
    let expires = parse_rfc3339(expires_at).ok_or("revocation body expires_at is not RFC 3339")?;
    if !(1..=MAX_FEED_TTL_SECONDS).contains(&(expires - issued)) {
        return Err(format!("revocation body must expire 1..={MAX_FEED_TTL_SECONDS} s after issue"));
    }
    if (issued - now).abs() > ISSUED_AT_SKEW_SECONDS {
        return Err("revocation body issued_at is not now".into());
    }
    let mut entries = Vec::new();
    for e in obj["revoked"].as_array().ok_or("revocation body revoked is not a list")? {
        let m = e.as_object().ok_or("revocation entry is not an object")?;
        let mut ks: Vec<&str> = m.keys().map(String::as_str).collect();
        ks.sort_unstable();
        if ks != ["fingerprint", "reason", "serial"] {
            return Err("revocation entry members are not fingerprint, serial, reason".into());
        }
        let field = |k: &str| m[k].as_str().map(str::to_string).ok_or_else(|| format!("revocation entry {k} is not a string"));
        entries.push(RevocationEntry { fingerprint: field("fingerprint")?, serial: field("serial")?, reason: field("reason")?, revoked_at: 0.0 });
    }
    let want = canonical_body(issued_at, expires_at, key_id, &entries).map_err(|e| e.message)?;
    if want != payload {
        return Err("revocation body is not in canonical form".into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn e(f: &str, s: &str, r: &str) -> RevocationEntry {
        RevocationEntry { fingerprint: f.repeat(32), serial: s.into(), reason: r.into(), revoked_at: 0.0 }
    }

    #[test]
    fn canonical_body_is_sorted_and_compact() {
        let body = canonical_body("2026-01-01T00:00:00Z", "2026-01-01T00:05:00Z", &"cd".repeat(32), &[e("ab", "ff", "lost"), e("cd", "1", "caf\u{e9}")]).unwrap();
        let text = String::from_utf8(body).unwrap();
        assert!(text.starts_with(r#"{"expires_at":"2026-01-01T00:05:00Z","issued_at":"2026-01-01T00:00:00Z","key_id":"cdcd"#));
        assert!(text.contains(r#""revoked":[{"fingerprint":"cdcd"#), "serial 1 sorts before ff: {text}");
        assert!(text.contains("caf\u{e9}") && text.ends_with(r#""version":1}"#));
    }

    #[test]
    fn only_canonical_bodies_for_this_ca_pass() {
        let now = 1_800_000_000;
        let (i, x) = (crate::util::rfc3339(now), crate::util::rfc3339(now + 300));
        let ca = "ab".repeat(32);
        let ok = canonical_body(&i, &x, &ca, &[e("cd", "0x0F", "caf\u{e9} \"q\"\n")]).unwrap();
        check_payload(&ok, &ca, now).unwrap();
        assert!(check_payload(&ok, &"cd".repeat(32), now).unwrap_err().contains("another CA"));
        assert!(check_payload(&ok, &ca, now + 3600).is_err(), "stale issued_at");
        // Same content, other bytes: spaces, unsorted entries, escaped non-ASCII, unnormalised serial.
        let s = String::from_utf8(ok.clone()).unwrap();
        for bad in [s.replace(",\"", ", \""), s.replace("caf\u{e9}", "caf\\u00e9"), s.replace("\"serial\":\"f\"", "\"serial\":\"0f\"")] {
            assert!(check_payload(bad.as_bytes(), &ca, now).is_err(), "{bad}");
        }
        let two = canonical_body(&i, &x, &ca, &[e("cd", "1", ""), e("ab", "2", "")]).unwrap();
        let v: Value = serde_json::from_slice(&two).unwrap();
        let mut swapped = v.clone();
        swapped["revoked"] = json!([v["revoked"][1], v["revoked"][0]]);
        assert!(check_payload(serde_json::to_string(&swapped).unwrap().as_bytes(), &ca, now).is_err());
        let long = canonical_body(&i, &crate::util::rfc3339(now + 3601), &ca, &[]).unwrap();
        assert!(check_payload(&long, &ca, now).is_err(), "TTL over an hour");
        assert!(check_payload(b"{\"version\":1}", &ca, now).is_err());
        let extra = s.replacen('{', "{\"x\":1,", 1);
        assert!(check_payload(extra.as_bytes(), &ca, now).is_err());
    }
}
