// SPDX-License-Identifier: AGPL-3.0-only
//! IdP browser sessions (the `ozma_session` cookie): `idp.IdentityProvider`
//! `create_session`, `validate_session`, `revoke_session`, `_cleanup_expired`.
//!
//! In memory, as in Python (lost on restart): a random 32-byte ID
//! (`secrets.token_urlsafe(32)`, 43 characters), the TTL of the IdP
//! configuration at creation, at most 10 000 sessions and 50 per user with
//! the oldest evicted first. The same format and caps as the core's
//! `ozma-controller-auth::sessions` (C1), so either store can serve the
//! cookie. A session names a user; it is never an API credential: the edge
//! turns it into a principal only on `browser_session` routes, through
//! [`SessionStore::validate`] (`idp.validate_session`).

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
}

#[derive(Debug, Default)]
pub struct SessionStore {
    sessions: Mutex<HashMap<String, Session>>,
}

impl SessionStore {
    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<String, Session>> {
        crate::lock(&self.sessions)
    }

    /// `create_session(user_id, ip_address)` with the TTL in force.
    pub fn create(&self, user_id: &str, ip: &str, ttl_seconds: f64) -> String {
        self.create_at(user_id, ip, ttl_seconds, crate::util::now())
    }

    pub fn create_at(&self, user_id: &str, ip: &str, ttl_seconds: f64, now: f64) -> String {
        let mut s = self.lock();
        // _cleanup_expired: `expires_at < now`.
        s.retain(|_, v| v.expires_at >= now);
        if s.len() >= MAX_SESSIONS {
            let excess = s.len() - MAX_SESSIONS + 1;
            let mut all: Vec<(f64, String)> = s.values().map(|v| (v.created_at, v.id.clone())).collect();
            all.sort_by(|a, b| a.0.total_cmp(&b.0));
            for (_, id) in all.into_iter().take(excess) {
                s.remove(&id);
            }
        }
        let mut mine: Vec<(f64, String)> = s.values().filter(|v| v.user_id == user_id).map(|v| (v.created_at, v.id.clone())).collect();
        if mine.len() >= MAX_SESSIONS_PER_USER {
            mine.sort_by(|a, b| a.0.total_cmp(&b.0));
            let excess = mine.len() - MAX_SESSIONS_PER_USER + 1;
            for (_, id) in mine.into_iter().take(excess) {
                s.remove(&id);
            }
        }
        let id = loop {
            let id = crate::util::token_urlsafe(32);
            if !s.contains_key(&id) {
                break id;
            }
        };
        s.insert(
            id.clone(),
            Session { id: id.clone(), user_id: user_id.into(), created_at: now, expires_at: now + ttl_seconds, ip_address: ip.into() },
        );
        tracing::info!("Session created for user {user_id}");
        id
    }

    /// `validate_session`: the user ID, or `None`. An expired session
    /// (`time.time() > expires_at`) is deleted.
    pub fn validate(&self, id: &str) -> Option<String> {
        self.validate_at(id, crate::util::now())
    }

    pub fn validate_at(&self, id: &str, now: f64) -> Option<String> {
        let mut s = self.lock();
        match s.get(id) {
            Some(v) if now <= v.expires_at => Some(v.user_id.clone()),
            Some(_) => {
                s.remove(id);
                None
            }
            None => None,
        }
    }

    /// `revoke_session`.
    pub fn revoke(&self, id: &str) -> bool {
        self.lock().remove(id).is_some()
    }

    /// `active_session_count`.
    pub fn active_count(&self) -> usize {
        let now = crate::util::now();
        let mut s = self.lock();
        s.retain(|_, v| v.expires_at >= now);
        s.len()
    }

    /// Set a session's expiry (tests: the capture's `expires_at = 0`).
    pub fn set_expiry(&self, id: &str, expires_at: f64) -> bool {
        match self.lock().get_mut(id) {
            Some(v) => {
                v.expires_at = expires_at;
                true
            }
            None => false,
        }
    }

    pub fn get(&self, id: &str) -> Option<Session> {
        self.lock().get(id).cloned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lifecycle_and_caps() {
        let store = SessionStore::default();
        let id = store.create_at("u1", "10.0.0.1", 100.0, 1000.0);
        assert_eq!(id.len(), 43);
        assert!(id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_'));
        assert_eq!(store.validate_at(&id, 1100.0).as_deref(), Some("u1"), "valid up to and including expires_at");
        assert_eq!(store.validate_at(&id, 1100.5), None);
        assert_eq!(store.validate_at(&id, 1050.0), None, "expired sessions are dropped");
        let first = store.create_at("u2", "", 1000.0, 2000.0);
        for i in 0..MAX_SESSIONS_PER_USER {
            store.create_at("u2", "", 1000.0, 2001.0 + i as f64);
        }
        assert_eq!(store.validate_at(&first, 2100.0), None, "oldest evicted at the per-user cap");
        assert!(store.revoke(&store.create_at("u3", "", 10.0, 3000.0)));
        assert!(!store.revoke("nope"));
    }

    #[test]
    fn global_cap() {
        let store = SessionStore::default();
        let oldest = store.create_at("x0", "", 1e9, 0.0);
        for i in 1..MAX_SESSIONS {
            store.create_at(&format!("x{i}"), "", 1e9, i as f64);
        }
        store.create_at("y", "", 1e9, 1e6);
        assert_eq!(store.validate_at(&oldest, 1e6), None);
        assert_eq!(crate::lock(&store.sessions).len(), MAX_SESSIONS);
    }
}
