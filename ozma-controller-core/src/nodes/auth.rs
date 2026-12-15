// SPDX-License-Identifier: AGPL-3.0-only
//! Minimal auth shim for the node routes. C1 owns real auth (users, JWTs,
//! scope tables from manifests); until then the router asks an
//! [`Authenticator`] who the caller is and checks the route's scope itself.

use std::collections::BTreeMap;

use super::tokens::ct_eq;

/// Scope hierarchy admin ⊇ write ⊇ read (capability contract revision 2).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Scope {
    Read,
    Write,
    Admin,
}

impl Scope {
    pub fn as_str(self) -> &'static str {
        match self {
            Scope::Read => "read",
            Scope::Write => "write",
            Scope::Admin => "admin",
        }
    }

    pub fn parse(s: &str) -> Option<Scope> {
        match s {
            "read" => Some(Scope::Read),
            "write" => Some(Scope::Write),
            "admin" => Some(Scope::Admin),
            _ => None,
        }
    }
}

/// An authenticated caller.
#[derive(Debug, Clone, PartialEq)]
pub struct Principal {
    /// Stable user ID; empty for the legacy password-only admin and for
    /// auth-disabled callers (Python `AuthContext.user_id`).
    pub user_id: String,
    pub scopes: Vec<Scope>,
    /// `none`, `jwt`, `static`, ... (Python `AuthContext.auth_method`).
    pub auth_method: String,
    pub source_ip: String,
}

impl Principal {
    /// The auth-disabled caller: every scope, no user (Python `auth_method="none"`).
    pub fn unauthenticated_all(source_ip: &str) -> Self {
        Principal {
            user_id: String::new(),
            scopes: vec![Scope::Read, Scope::Write, Scope::Admin],
            auth_method: "none".into(),
            source_ip: source_ip.into(),
        }
    }

    pub fn has(&self, required: Scope) -> bool {
        self.scopes.iter().any(|s| *s >= required)
    }
}

/// Resolves the caller of a node route.
pub trait Authenticator: Send + Sync {
    /// Whether controller auth is enabled. When it is not, every request is
    /// served as [`Principal::unauthenticated_all`].
    fn enabled(&self) -> bool;

    /// The principal for a bearer credential, `None` when it is not valid.
    fn authenticate_bearer(&self, token: &str, source_ip: &str) -> Option<Principal>;

    /// The principal for a request with auth enabled: by default its
    /// `Authorization: Bearer` credential. The core's authenticator (C1)
    /// overrides this to apply its whole rule set (WireGuard bypass, JWTs
    /// checked against the user store).
    fn authenticate_request(&self, headers: &axum::http::HeaderMap, source_ip: &str) -> Option<Principal> {
        let header = headers.get("authorization").and_then(|v| v.to_str().ok()).unwrap_or("");
        header
            .strip_prefix("Bearer ")
            .and_then(|token| self.authenticate_bearer(token, source_ip))
    }
}

/// Auth disabled (Python `AuthConfig(enabled=False)`).
pub struct AuthDisabled;

impl Authenticator for AuthDisabled {
    fn enabled(&self) -> bool {
        false
    }

    fn authenticate_bearer(&self, _token: &str, _source_ip: &str) -> Option<Principal> {
        None
    }
}

/// Auth enabled with a fixed set of bearer tokens, each mapped to a
/// configured user and scopes. Tokens are compared in constant time.
#[derive(Default)]
pub struct StaticTokens {
    tokens: BTreeMap<String, (String, Vec<Scope>)>,
}

impl StaticTokens {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with(mut self, token: impl Into<String>, user_id: impl Into<String>, scopes: Vec<Scope>) -> Self {
        self.tokens.insert(token.into(), (user_id.into(), scopes));
        self
    }
}

impl Authenticator for StaticTokens {
    fn enabled(&self) -> bool {
        true
    }

    fn authenticate_bearer(&self, token: &str, source_ip: &str) -> Option<Principal> {
        let mut found = None;
        for (t, (user, scopes)) in &self.tokens {
            if ct_eq(t.as_bytes(), token.as_bytes()) && found.is_none() {
                found = Some(Principal {
                    user_id: user.clone(),
                    scopes: scopes.clone(),
                    auth_method: "static".into(),
                    source_ip: source_ip.into(),
                });
            }
        }
        found
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scope_hierarchy() {
        let p = Principal {
            user_id: String::new(),
            scopes: vec![Scope::Write],
            auth_method: "static".into(),
            source_ip: String::new(),
        };
        assert!(p.has(Scope::Read));
        assert!(p.has(Scope::Write));
        assert!(!p.has(Scope::Admin));
    }

    #[test]
    fn static_tokens() {
        let a = StaticTokens::new().with("t1", "u1", vec![Scope::Read]);
        assert!(a.enabled());
        assert_eq!(a.authenticate_bearer("t1", "127.0.0.1").unwrap().user_id, "u1");
        assert!(a.authenticate_bearer("t2", "127.0.0.1").is_none());
        assert!(!AuthDisabled.enabled());
    }
}
