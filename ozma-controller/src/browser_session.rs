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
        let session = self.0.sessions.get(cookie_value)?;
        let user = self.0.users.get(&session.user_id)?;
        Some(SessionRecord {
            user: user.id.clone(),
            scopes: user.role().scopes().to_vec(),
            session: session_reference(cookie_value),
            authenticated_at_ms: session.authenticated_at_ms,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_auth() -> (tempfile::TempDir, CoreAuth) {
        use ozma_controller_auth::authn::{AuthConfig, NodeTokenFile};
        use ozma_controller_auth::sessions::SessionStore;
        use ozma_controller_auth::users::UserStore;
        use ozma_controller_keystore::{revocation::RevocationList, JwtKeyRing, KeyPaths};
        use std::sync::Arc;

        let dir = tempfile::tempdir().unwrap();
        let users = Arc::new(UserStore::open(dir.path().join("users.json")));
        let mut paths = KeyPaths::in_dir(dir.path());
        paths.jwt_key = dir.path().join("jwt.key");
        std::fs::write(&paths.jwt_key, [3u8; 32]).unwrap();
        std::fs::set_permissions(
            &paths.jwt_key,
            std::os::unix::fs::PermissionsExt::from_mode(0o600),
        )
        .unwrap();
        let jwt = Arc::new(JwtKeyRing::open(&paths).unwrap());
        let revocations = Arc::new(RevocationList::open(paths.jwt_revocations()).unwrap());
        let token_path = dir.path().join("node_tokens.json");
        std::fs::write(&token_path, r#"{"nodes": {}, "revoked": []}"#).unwrap();
        let auth = CoreAuth::new(
            AuthConfig::default(),
            users,
            jwt,
            revocations,
            Arc::new(SessionStore::new(3600)),
            Arc::new(NodeTokenFile::new(token_path)),
        );
        (dir, auth)
    }

    #[test]
    fn core_session_authentication_time_is_optional_and_not_creation_time() {
        let (_dir, auth) = test_auth();
        let user = auth.users.create_user("auth-time", "Auth Time", "pw", "", "member").unwrap();
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs_f64();
        let cookie = auth
            .sessions
            .create_with(&user.id, "", "password", None, None, now)
            .0;
        let record = CoreSessions(auth).lookup(&cookie).unwrap();
        assert_eq!(record.authenticated_at_ms, None);
    }

    #[test]
    fn verified_authentication_time_is_forwarded_without_replacement() {
        let (_dir, auth) = test_auth();
        let user = auth.users.create_user("auth-time", "Auth Time", "pw", "", "member").unwrap();
        let evidence_ms = 1_700_000_000_123;
        let cookie = auth
            .sessions
            .create_with(&user.id, "", "federated:google", None, Some(evidence_ms), 1_800_000_000.0)
            .0;

        let record = CoreSessions(auth).lookup(&cookie).unwrap();
        assert_eq!(record.authenticated_at_ms, Some(evidence_ms));
        assert_ne!(record.authenticated_at_ms, Some((1_800_000_000.0 * 1000.0) as u64));
    }

    #[test]
    fn the_reference_hides_the_cookie() {
        let r = session_reference("secret-cookie-value");
        assert!(r.starts_with("sess-") && r.len() == 5 + 32);
        assert!(!r.contains("secret"));
        assert_eq!(r, session_reference("secret-cookie-value"));
        assert_ne!(r, session_reference("other"));
    }
}
