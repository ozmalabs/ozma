// SPDX-License-Identifier: AGPL-3.0-only
//! Local login sessions (the `ozma_session` cookie), moved out of
//! `idp.IdentityProvider`.
//!
//! In memory, as in Python: a random 32-byte ID (`secrets.token_urlsafe`),
//! a TTL (`session_ttl_seconds`, default 24 h), at most 10 000 sessions and
//! 50 per user, oldest evicted first. A session names a user; it is not an
//! API credential (the Python middleware never accepted the cookie for API
//! routes, and the core does not either, which keeps cookie-borne CSRF off
//! the API). The core uses it for `/auth/userinfo`, `/auth/logout` and the
//! service-proxy login gate.

use std::collections::HashMap;
use std::sync::Mutex;

pub const SESSION_COOKIE: &str = "ozma_session";
pub const MAX_SESSIONS: usize = 10_000;
pub const MAX_SESSIONS_PER_USER: usize = 50;

#[derive(Debug, Clone)]
pub struct Session {
    pub id: String,
    pub user_id: String,
    pub created_at: f64,
    pub expires_at: f64,
    pub ip_address: String,
    /// How the user signed in (`password` for the core's own login, the
    /// caller's value for `sessions.create`).
    pub auth_method: String,
    /// End-user authentication time, distinct from session creation. None
    /// when the upstream identity did not provide verified evidence.
    pub authenticated_at_ms: Option<u64>,
}

#[derive(Debug)]
pub struct SessionStore {
    ttl_seconds: f64,
    sessions: Mutex<HashMap<String, Session>>,
}

impl SessionStore {
    pub fn new(ttl_seconds: u64) -> Self {
        Self {
            ttl_seconds: ttl_seconds as f64,
            sessions: Mutex::new(HashMap::new()),
        }
    }

    pub fn ttl_seconds(&self) -> u64 {
        self.ttl_seconds as u64
    }

    /// `create_session` after successful local password authentication.
    pub fn create(&self, user_id: &str, ip: &str) -> String {
        let authenticated_at = crate::jwt::now_secs();
        self.create_with(user_id, ip, "password", None, Some((authenticated_at * 1000.0) as u64), authenticated_at).0
    }

    pub fn create_at(&self, user_id: &str, ip: &str, now: f64) -> String {
        self.create_with(user_id, ip, "password", None, None, now).0
    }

    /// A session with its `auth_method` and an optional shorter lifetime
    /// (`sessions.create`); the store's caps apply. Returns the ID and the
    /// expiry (seconds).
    pub fn create_with(&self, user_id: &str, ip: &str, auth_method: &str, ttl_seconds: Option<f64>, authenticated_at_ms: Option<u64>, now: f64) -> (String, f64) {
        let ttl = ttl_seconds.map_or(self.ttl_seconds, |t| t.min(self.ttl_seconds));
        let mut s = self.sessions.lock().unwrap();
        s.retain(|_, v| v.expires_at >= now);
        if s.len() >= MAX_SESSIONS {
            let excess = s.len() - MAX_SESSIONS + 1;
            let mut all: Vec<(f64, String)> = s.values().map(|v| (v.created_at, v.id.clone())).collect();
            all.sort_by(|a, b| a.0.total_cmp(&b.0));
            for (_, id) in all.into_iter().take(excess) {
                s.remove(&id);
            }
        }
        let mine: Vec<(f64, String)> = {
            let mut m: Vec<(f64, String)> = s.values().filter(|v| v.user_id == user_id).map(|v| (v.created_at, v.id.clone())).collect();
            m.sort_by(|a, b| a.0.total_cmp(&b.0));
            m
        };
        if mine.len() >= MAX_SESSIONS_PER_USER {
            for (_, id) in mine.iter().take(mine.len() - MAX_SESSIONS_PER_USER + 1) {
                s.remove(id);
            }
        }
        let mut raw = [0u8; 32];
        getrandom::getrandom(&mut raw).expect("OS random source");
        let id = crate::jwt::b64url(&raw);
        s.insert(
            id.clone(),
            Session {
                id: id.clone(),
                user_id: user_id.into(),
                created_at: now,
                expires_at: now + ttl,
                ip_address: ip.into(),
                auth_method: auth_method.into(),
                authenticated_at_ms,
            },
        );
        (id, now + ttl)
    }

    /// `validate_session`: the user ID, or `None` (an expired session is dropped).
    pub fn validate(&self, id: &str) -> Option<String> {
        self.validate_at(id, crate::jwt::now_secs())
    }

    /// Return a live session record without exposing or deriving metadata.
    pub fn get(&self, id: &str) -> Option<Session> {
        let now = crate::jwt::now_secs();
        let mut s = self.sessions.lock().unwrap();
        match s.get(id) {
            Some(v) if now <= v.expires_at => Some(v.clone()),
            Some(_) => {
                s.remove(id);
                None
            }
            None => None,
        }
    }

    pub fn validate_at(&self, id: &str, now: f64) -> Option<String> {
        let mut s = self.sessions.lock().unwrap();
        match s.get(id) {
            Some(v) if now <= v.expires_at => Some(v.user_id.clone()),
            Some(_) => {
                s.remove(id);
                None
            }
            None => None,
        }
    }

    pub fn revoke(&self, id: &str) {
        self.sessions.lock().unwrap().remove(id);
    }

    /// Drop every session of a user (deleted user).
    pub fn revoke_user(&self, user_id: &str) -> usize {
        let mut s = self.sessions.lock().unwrap();
        let before = s.len();
        s.retain(|_, v| v.user_id != user_id);
        before - s.len()
    }

    pub fn active_count(&self) -> usize {
        let now = crate::jwt::now_secs();
        let mut s = self.sessions.lock().unwrap();
        s.retain(|_, v| v.expires_at >= now);
        s.len()
    }
}

/// The value of cookie `name` in a `Cookie` header.
pub fn cookie_value<'a>(header: &'a str, name: &str) -> Option<&'a str> {
    header.split(';').find_map(|part| {
        let (k, v) = part.trim().split_once('=')?;
        (k.trim() == name).then(|| v.trim().trim_matches('"'))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lifecycle_and_caps() {
        let store = SessionStore::new(100);
        let id = store.create_at("u1", "10.0.0.1", 1000.0);
        assert_eq!(id.len(), 43);
        assert_eq!(store.validate_at(&id, 1050.0).as_deref(), Some("u1"));
        assert_eq!(store.validate_at(&id, 1101.0), None);
        assert_eq!(store.validate_at(&id, 1050.0), None, "expired sessions are dropped");
        let first = store.create_at("u2", "", 2000.0);
        for i in 0..MAX_SESSIONS_PER_USER {
            store.create_at("u2", "", 2001.0 + i as f64);
        }
        assert_eq!(store.validate_at(&first, 2100.0), None, "oldest evicted at the per-user cap");
        assert_eq!(store.revoke_user("u2"), MAX_SESSIONS_PER_USER);
    }

    #[test]
    fn replacement_session_does_not_inherit_authentication_time() {
        let store = SessionStore::new(3600);
        let now = crate::jwt::now_secs();
        let first = store.create_with("u1", "", "federated:google", None, Some(1_700_000_000_123), now).0;
        let replacement = store.create_with("u1", "", "federated:google", None, None, now + 1.0).0;

        assert_eq!(store.get(&first).unwrap().authenticated_at_ms, Some(1_700_000_000_123));
        assert_eq!(store.get(&replacement).unwrap().authenticated_at_ms, None);
    }

    #[test]
    fn local_password_session_records_authentication_time_at_login() {
        let store = SessionStore::new(3600);
        let id = store.create("u1", "127.0.0.1");

        let session = store.get(&id).unwrap();
        assert_eq!(session.auth_method, "password");
        assert!(session.created_at > 0.0);
        assert!(session.authenticated_at_ms.is_some());
    }

    #[test]
    fn authentication_time_is_preserved_only_when_explicitly_supplied() {
        let store = SessionStore::new(3600);
        let now = crate::jwt::now_secs();
        let evidence_ms = ((now - 100.0) * 1000.0) as u64;
        let first = store.create_with("u1", "", "federated:google", None, Some(evidence_ms), now - 100.0).0;
        let replacement_without_evidence = store.create_with("u1", "", "federated:google", None, None, now).0;

        assert_eq!(store.get(&first).unwrap().authenticated_at_ms, Some(evidence_ms));
        assert_eq!(store.get(&replacement_without_evidence).unwrap().authenticated_at_ms, None);
    }

    #[test]
    fn cookies() {
        assert_eq!(cookie_value("a=1; ozma_session=abc; b=2", SESSION_COOKIE), Some("abc"));
        assert_eq!(cookie_value("ozma_sessionx=1", SESSION_COOKIE), None);
    }
}
