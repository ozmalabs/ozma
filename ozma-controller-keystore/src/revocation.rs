// SPDX-License-Identifier: AGPL-3.0-only
//! JWT revocation: a deny-list with expiry (`<jwt key>.revoked.json`, 0600).
//!
//! Entries:
//!
//! * `{"jti": ..., "exp": ...}`: one token the core issued (they carry `jti`);
//! * `{"token_sha256": ..., "exp": ...}`: one token without `jti` (Python-issued);
//! * `{"sub": ..., "not_after_iat": T, "exp": ...}`: every token of a subject
//!   issued at or before second `T` (a session-wide logout; a token without
//!   `iat` counts as issued before). `exp` is `T` plus the longest token
//!   lifetime, after which no such token can still verify.
//!
//! Entries are dropped once `exp` has passed, so the list stays bounded by
//! the tokens that could still verify. The list is re-read when the file
//! changes (checked at most once a second), so `ozma-keystore jwt-revoke`
//! applies to a running core. A file that does not parse fails closed:
//! every token is treated as revoked until it is fixed.

use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};

use crate::error::KeyError;
use crate::fsio::{hex, read_private, stamp, write_private, Stamp};

pub const MAX_ENTRIES: usize = 100_000;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Entry {
    Jti { jti: String, exp: i64 },
    Token { token_sha256: String, exp: i64 },
    Subject { sub: String, not_after_iat: i64, exp: i64 },
}

impl Entry {
    fn exp(&self) -> i64 {
        match self {
            Entry::Jti { exp, .. } | Entry::Token { exp, .. } | Entry::Subject { exp, .. } => *exp,
        }
    }
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct ListFile {
    version: u32,
    entries: Vec<Entry>,
}

struct Loaded {
    entries: Vec<Entry>,
    stamp: Option<Stamp>,
    broken: bool,
    checked: Instant,
}

/// The deny-list.
pub struct RevocationList {
    path: PathBuf,
    state: Mutex<Loaded>,
}

impl std::fmt::Debug for RevocationList {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RevocationList").field("path", &self.path).finish_non_exhaustive()
    }
}

pub fn token_digest(token: &str) -> String {
    hex(&Sha256::digest(token.as_bytes()))
}

fn read_file(path: &Path) -> Result<Vec<Entry>, KeyError> {
    match read_private(path, 64 << 20) {
        Ok(raw) => serde_json::from_slice::<ListFile>(&raw)
            .map(|f| f.entries)
            .map_err(|e| KeyError::Invalid(format!("{}: {e}", path.display()))),
        Err(KeyError::Missing(_)) => Ok(Vec::new()),
        Err(e) => Err(e),
    }
}

fn int(v: Option<&Value>) -> Option<i64> {
    v.and_then(|v| v.as_i64().or_else(|| v.as_f64().map(|f| f.floor() as i64)))
}

impl RevocationList {
    pub fn open(path: impl Into<PathBuf>) -> Result<Self, KeyError> {
        let path = path.into();
        let st = stamp(&path);
        let entries = read_file(&path)?;
        Ok(Self {
            path,
            state: Mutex::new(Loaded {
                entries,
                stamp: st,
                broken: false,
                checked: Instant::now(),
            }),
        })
    }

    fn refresh(&self, st: &mut Loaded, force: bool) {
        if !force && st.checked.elapsed() < Duration::from_secs(1) {
            return;
        }
        st.checked = Instant::now();
        let now_stamp = stamp(&self.path);
        if now_stamp == st.stamp && !st.broken {
            return;
        }
        match read_file(&self.path) {
            Ok(e) => {
                st.entries = e;
                st.broken = false;
            }
            Err(e) => {
                tracing::error!(%e, "JWT revocation list does not load; refusing every JWT until it is fixed");
                st.broken = true;
            }
        }
        st.stamp = now_stamp;
    }

    /// Whether a verified token is revoked. `claims` is its payload.
    pub fn is_revoked(&self, token: &str, claims: &Map<String, Value>, now: i64) -> bool {
        let mut st = self.state.lock().unwrap();
        self.refresh(&mut st, false);
        if st.broken {
            return true;
        }
        if st.entries.is_empty() {
            return false;
        }
        let jti = claims.get("jti").and_then(Value::as_str);
        let sub = claims.get("sub").and_then(Value::as_str);
        let iat = int(claims.get("iat"));
        let mut digest = None;
        st.entries.iter().filter(|e| e.exp() >= now).any(|e| match e {
            Entry::Jti { jti: j, .. } => jti == Some(j.as_str()),
            Entry::Token { token_sha256, .. } => digest.get_or_insert_with(|| token_digest(token)) == token_sha256,
            Entry::Subject { sub: s, not_after_iat, .. } => sub == Some(s.as_str()) && iat.is_none_or(|i| i <= *not_after_iat),
        })
    }

    fn add(&self, entry: Entry, now: i64) -> Result<(), KeyError> {
        let mut st = self.state.lock().unwrap();
        self.refresh(&mut st, true);
        if st.broken {
            return Err(KeyError::Invalid(format!("{} does not load; fix or remove it first", self.path.display())));
        }
        let mut entries: Vec<Entry> = st.entries.iter().filter(|e| e.exp() >= now).cloned().collect();
        if !entries.contains(&entry) {
            entries.push(entry);
        }
        if entries.len() > MAX_ENTRIES {
            return Err(KeyError::Invalid(format!("more than {MAX_ENTRIES} unexpired revocations")));
        }
        let file = ListFile { version: 1, entries };
        let text = serde_json::to_string(&file).map_err(|e| KeyError::Invalid(e.to_string()))?;
        write_private(&self.path, text.as_bytes())?;
        st.entries = file.entries;
        st.stamp = stamp(&self.path);
        Ok(())
    }

    /// Revoke one token. Its claims are read without verifying the
    /// signature (revoking a forged token is harmless); `jti` is used when
    /// present, else the token's SHA-256. A token without `exp` is kept for
    /// `max_lifetime` seconds.
    pub fn revoke_token(&self, token: &str, max_lifetime: i64, now: i64) -> Result<(), KeyError> {
        use base64::Engine;
        let claims = token
            .split('.')
            .nth(1)
            .and_then(|p| base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(p.trim_end_matches('=')).ok())
            .and_then(|b| serde_json::from_slice::<Map<String, Value>>(&b).ok())
            .ok_or_else(|| KeyError::Invalid("not a JWT".into()))?;
        let exp = int(claims.get("exp")).unwrap_or(now + max_lifetime);
        let entry = match claims.get("jti").and_then(Value::as_str) {
            Some(j) => Entry::Jti { jti: j.to_string(), exp },
            None => Entry::Token {
                token_sha256: token_digest(token),
                exp,
            },
        };
        self.add(entry, now)
    }

    pub fn revoke_jti(&self, jti: &str, exp: i64, now: i64) -> Result<(), KeyError> {
        self.add(Entry::Jti { jti: jti.to_string(), exp }, now)
    }

    /// Revoke every token of `sub` issued up to now.
    pub fn revoke_subject(&self, sub: &str, max_lifetime: i64, now: i64) -> Result<(), KeyError> {
        self.add(
            Entry::Subject {
                sub: sub.to_string(),
                not_after_iat: now,
                exp: now + max_lifetime,
            },
            now,
        )
    }

    pub fn len(&self) -> usize {
        self.state.lock().unwrap().entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::Engine;

    fn tok(claims: Value) -> (String, Map<String, Value>) {
        let p = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(claims.to_string());
        (format!("h.{p}.s"), claims.as_object().unwrap().clone())
    }

    #[test]
    fn deny_list_by_jti_digest_and_subject_with_expiry() {
        let d = tempfile::tempdir().unwrap();
        let list = RevocationList::open(d.path().join("r.json")).unwrap();
        let (a, ca) = tok(serde_json::json!({"sub": "u1", "jti": "j-1", "iat": 100, "exp": 200}));
        let (b, cb) = tok(serde_json::json!({"sub": "u2", "iat": 100, "exp": 300}));
        let (c, cc) = tok(serde_json::json!({"sub": "u3", "iat": 100, "exp": 300}));
        let (c2, cc2) = tok(serde_json::json!({"sub": "u3", "iat": 151, "exp": 300}));
        assert!(!list.is_revoked(&a, &ca, 120));
        list.revoke_token(&a, 86400, 120).unwrap();
        list.revoke_token(&b, 86400, 120).unwrap();
        list.revoke_subject("u3", 1000, 150).unwrap();
        assert!(list.is_revoked(&a, &ca, 120));
        assert!(list.is_revoked(&b, &cb, 120));
        assert!(list.is_revoked(&c, &cc, 160));
        assert!(!list.is_revoked(&c2, &cc2, 160), "tokens issued after the logout stay valid");
        // Another instance (the CLI) sees the same list; expired entries are pruned on write.
        let other = RevocationList::open(d.path().join("r.json")).unwrap();
        assert!(other.is_revoked(&b, &cb, 120));
        other.revoke_jti("j-2", 10, 250).unwrap();
        assert_eq!(other.len(), 3, "the jti entry that expired at 200 was dropped");
        // A broken file fails closed.
        std::fs::write(d.path().join("r.json"), "{").unwrap();
        let (x, cx) = tok(serde_json::json!({"sub": "u9", "iat": 1, "exp": 9}));
        std::thread::sleep(Duration::from_millis(1100));
        assert!(list.is_revoked(&x, &cx, 1));
    }
}
