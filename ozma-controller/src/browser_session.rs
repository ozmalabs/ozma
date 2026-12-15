// SPDX-License-Identifier: AGPL-3.0-only
//! The core's browser-session store as the edge consults it on
//! `browser_session: optional` routes (ABI 1.4, revision 7): the
//! `ozma_session` cookie value names a C1 session; a valid one gives the
//! user principal and the user's current scopes (from the user's role),
//! and the session's reference.
//!
//! The reference is not the cookie value, which is a secret the capability
//! must never see: it is `sess-` and the first 16 bytes of the value's
//! SHA-256 in hex, stable per session, so a capability can tell sessions
//! apart and the core can name it ([`session_reference`]).

use ozma_capability::edge_rules::{SessionRecord, SessionStore};
use ozma_controller_auth::authn::CoreAuth;
use sha2::{Digest, Sha256};

/// The session reference the core sends for a cookie value.
pub fn session_reference(cookie_value: &str) -> String {
    let digest = Sha256::digest(cookie_value.as_bytes());
    format!("sess-{}", crate::devkey::hex(&digest[..16]))
}

/// C1's session and user stores behind [`SessionStore`].
pub struct CoreSessions(pub CoreAuth);

impl SessionStore for CoreSessions {
    fn lookup(&self, cookie_value: &str) -> Option<SessionRecord> {
        let user_id = self.0.sessions.validate(cookie_value)?;
        let user = self.0.users.get(&user_id)?;
        Some(SessionRecord {
            user: user.id.clone(),
            scopes: user.role().scopes().to_vec(),
            session: session_reference(cookie_value),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_reference_hides_the_cookie() {
        let r = session_reference("secret-cookie-value");
        assert!(r.starts_with("sess-") && r.len() == 5 + 32);
        assert!(!r.contains("secret"));
        assert_eq!(r, session_reference("secret-cookie-value"));
        assert_ne!(r, session_reference("other"));
    }
}
