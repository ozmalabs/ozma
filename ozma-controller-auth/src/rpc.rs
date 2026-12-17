// SPDX-License-Identifier: AGPL-3.0-only
//! The auth part of the core contract (`org.ozma.controller.core` major 1)
//! as an [`ozma_capability::host::CoreService`]:
//!
//! * `users.authenticate` (allow-list: identity-services, remote-access,
//!   media; A4-GRANT): checks a username and password, answers the
//!   principal and its scopes, never the hash; `denied` on failure; at most
//!   [`MAX_FAILURES_PER_MINUTE`] failures per username and minute, then
//!   `resource_exhausted`;
//! * `users.find`, `users.get`: the public profile (`userView`).
//!
//! `identity.*` and `secrets.*` are the key store's
//! (`ozma_controller_keystore::KeystoreService`, C4).
//!
//! References are `{mesh, id}` (A4-QREF); this controller answers for its
//! own mesh only, and a reference to another mesh is `not_found`. Every
//! other method is `unsupported` (C2 serves `nodes.*`, C4 `secrets.*` and `identity.*`;
//! `audit.append` waits until the core is the audit log's only writer).

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use ozma_capability::fault::{Fault, FaultError};
use ozma_capability::host::{CoreCall, CoreService};
use serde_json::{json, Map, Value};

use crate::authn::CoreAuth;
use crate::users::User;

pub const CORE_CONTRACT: &str = "org.ozma.controller.core";
/// Core minor 5 (IDS-SESSION-OWNER): identity-services no longer calls it;
/// the core serves the password login itself.
pub const AUTHENTICATE_CALLERS: [&str; 2] = ["remote-access", "media"];
/// `sessions.create` (core minor 5).
pub const SESSION_CREATORS: [&str; 1] = ["identity-services"];
pub const MAX_FAILURES_PER_MINUTE: usize = 10;

fn valid_auth_method(method: &str) -> bool {
    let mut parts = method.split(':');
    let base = parts.next().unwrap_or_default();
    if base.is_empty()
        || base.len() > 32
        || !base.as_bytes()[0].is_ascii_lowercase()
        || !base
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
    {
        return false;
    }
    match parts.next() {
        None => true,
        Some(provider) => {
            !provider.is_empty()
                && provider.len() <= 64
                && provider.as_bytes()[0].is_ascii_alphanumeric()
                && provider.bytes().all(|b| {
                    b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'-' | b'.')
                })
                && parts.next().is_none()
        }
    }
}

/// The auth methods of the core contract.
pub struct AuthCoreService {
    auth: CoreAuth,
    /// This controller's mesh ID for qualified references.
    mesh: String,
    failures: Mutex<HashMap<String, Vec<Instant>>>,
}

impl AuthCoreService {
    pub fn new(auth: CoreAuth, mesh: impl Into<String>) -> Self {
        Self {
            auth,
            mesh: mesh.into(),
            failures: Mutex::new(HashMap::new()),
        }
    }

    fn user_view(&self, u: &User) -> Value {
        json!({
            "user": {"mesh": self.mesh, "id": u.id},
            "username": u.username,
            "display_name": u.display_name,
            "role": u.role,
            "scopes": crate::scopes::names(u.role().scopes()),
            "email": u.email,
        })
    }

    /// `sessions.create` (IDS-SESSION-OWNER): a browser session for an
    /// existing local user after a federated login; `password` is the
    /// core's own login's method and refused here.
    fn create_session(&self, call: &CoreCall) -> Result<Value, FaultError> {
        if !SESSION_CREATORS.contains(&call.caller.capability.as_str()) {
            return Err(FaultError::new(
                Fault::Denied,
                "sessions.create is limited by local policy",
            ));
        }
        Self::only(
            &call.args,
            &[
                "user_id",
                "auth_method",
                "expires_ms",
                "authenticated_at_ms",
            ],
        )?;
        let user_id = Self::str_arg(&call.args, "user_id", 256)?;
        if user_id.is_empty() {
            return Err(FaultError::new(
                Fault::InvalidRequest,
                "user_id must not be empty",
            ));
        }
        let method = Self::str_arg(&call.args, "auth_method", 97)?;
        if !valid_auth_method(method) {
            return Err(FaultError::new(
                Fault::InvalidRequest,
                "auth_method does not match the core contract",
            ));
        }
        if method == "password" || method.starts_with("password:") {
            return Err(FaultError::new(
                Fault::Denied,
                "auth_method password is recorded only by the core's own login",
            ));
        }
        let ttl = match call.args.get("expires_ms") {
            None => None,
            Some(v) => Some(
                v.as_u64().filter(|ms| *ms >= 1000).ok_or_else(|| {
                    FaultError::new(Fault::InvalidRequest, "expires_ms must be at least 1000")
                })? as f64
                    / 1000.0,
            ),
        };
        if self.auth.users.get(user_id).is_none() {
            return Err(FaultError::new(Fault::NotFound, "no such user"));
        }
        if let Some(value) = call.args.get("authenticated_at_ms") {
            if value.as_u64().is_none() {
                return Err(FaultError::new(
                    Fault::InvalidRequest,
                    "authenticated_at_ms must be a non-negative integer",
                ));
            }
        }
        let now = crate::jwt::now_secs();
        let authenticated_at_ms = match call.args.get("authenticated_at_ms") {
            None => None,
            Some(v) => {
                let ms = v.as_u64().ok_or_else(|| {
                    FaultError::new(
                        Fault::InvalidRequest,
                        "authenticated_at_ms must be a non-negative integer",
                    )
                })?;
                let at = ms as f64 / 1000.0;
                if at > now + 60.0 {
                    return Err(FaultError::new(
                        Fault::InvalidRequest,
                        "authenticated_at_ms is in the future",
                    ));
                }
                Some(ms)
            }
        };
        let (id, expires_at) =
            self.auth
                .sessions
                .create_with(user_id, "", method, ttl, authenticated_at_ms, now);
        tracing::info!(target: "ozma_controller::audit", capability = %call.caller.capability, user_id, auth_method = method, "browser session created");
        let max_age = ((expires_at - now).floor() as u64).max(1);
        Ok(
            json!({"session_id": id, "expires_at_ms": (expires_at * 1000.0) as u64, "max_age_seconds": max_age}),
        )
    }

    fn str_arg<'a>(
        args: &'a Map<String, Value>,
        k: &str,
        max: usize,
    ) -> Result<&'a str, FaultError> {
        args.get(k)
            .and_then(Value::as_str)
            .filter(|s| s.chars().count() <= max)
            .ok_or_else(|| {
                FaultError::new(
                    Fault::InvalidRequest,
                    format!("{k} must be a string of at most {max} characters"),
                )
            })
    }

    fn only(args: &Map<String, Value>, keys: &[&str]) -> Result<(), FaultError> {
        match args.keys().find(|k| !keys.contains(&k.as_str())) {
            Some(k) => Err(FaultError::new(
                Fault::InvalidRequest,
                format!("unknown field {k}"),
            )),
            None => Ok(()),
        }
    }

    fn throttled(&self, username: &str) -> bool {
        let mut f = self.failures.lock().unwrap();
        let now = Instant::now();
        let list = f.entry(username.to_string()).or_default();
        list.retain(|t| now.duration_since(*t) < Duration::from_secs(60));
        list.len() >= MAX_FAILURES_PER_MINUTE
    }

    fn record_failure(&self, username: &str) {
        self.failures
            .lock()
            .unwrap()
            .entry(username.to_string())
            .or_default()
            .push(Instant::now());
    }

    async fn authenticate(&self, call: &CoreCall) -> Result<Value, FaultError> {
        if !AUTHENTICATE_CALLERS.contains(&call.caller.capability.as_str()) {
            return Err(FaultError::new(
                Fault::Denied,
                "users.authenticate is limited by local policy",
            ));
        }
        Self::only(&call.args, &["username", "password"])?;
        let username = Self::str_arg(&call.args, "username", 128)?.to_string();
        let password = Self::str_arg(&call.args, "password", 1024)?.to_string();
        if self.throttled(&username) {
            return Err(FaultError::new(
                Fault::ResourceExhausted,
                "too many failed attempts",
            ));
        }
        let users = self.auth.users.clone();
        let name = username.clone();
        let found = tokio::task::spawn_blocking(move || users.authenticate(&name, &password))
            .await
            .map_err(|_| FaultError::new(Fault::Unavailable, "authenticate task failed"))?
            .map_err(|e| FaultError::new(Fault::Unavailable, e.to_string()))?;
        match found {
            Some(u) => Ok(json!({
                "user": {"kind": "user", "ref": {"mesh": self.mesh, "id": u.id}},
                "scopes": crate::scopes::names(u.role().scopes()),
            })),
            None => {
                self.record_failure(&username);
                Err(FaultError::new(Fault::Denied, "invalid credentials"))
            }
        }
    }
}

#[async_trait]
impl CoreService for AuthCoreService {
    async fn call(&self, call: CoreCall) -> Result<Value, FaultError> {
        if call.contract != CORE_CONTRACT || call.major != 1 {
            return Err(FaultError::new(
                Fault::Unsupported,
                format!("{}/{} is not served", call.contract, call.major),
            ));
        }
        match call.method.as_str() {
            "users.authenticate" => self.authenticate(&call).await,
            "sessions.create" => self.create_session(&call),
            "users.find" => {
                Self::only(&call.args, &["mesh", "username"])?;
                let mesh = Self::str_arg(&call.args, "mesh", 128)?;
                let username = Self::str_arg(&call.args, "username", 128)?;
                let u = (mesh == self.mesh)
                    .then(|| self.auth.users.find_by_username(username))
                    .flatten();
                u.map(|u| self.user_view(&u))
                    .ok_or_else(|| FaultError::new(Fault::NotFound, "no such user"))
            }
            "users.get" => {
                Self::only(&call.args, &["user"])?;
                let r = call
                    .args
                    .get("user")
                    .and_then(Value::as_object)
                    .ok_or_else(|| {
                        FaultError::new(Fault::InvalidRequest, "user must be {mesh, id}")
                    })?;
                Self::only(r, &["mesh", "id"])?;
                let mesh = Self::str_arg(r, "mesh", 128)?;
                let id = Self::str_arg(r, "id", 256)?;
                let u = (mesh == self.mesh)
                    .then(|| self.auth.users.get(id))
                    .flatten();
                u.map(|u| self.user_view(&u))
                    .ok_or_else(|| FaultError::new(Fault::NotFound, "no such user"))
            }
            other => Err(FaultError::new(
                Fault::Unsupported,
                format!("{CORE_CONTRACT}.{other} is not implemented by this core"),
            )),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ozma_capability::context::Caller;

    fn call(cap: &str, method: &str, args: Value) -> CoreCall {
        CoreCall {
            caller: Caller {
                capability: cap.into(),
                generation: 1,
            },
            contract: CORE_CONTRACT.into(),
            major: 1,
            method: method.into(),
            args: args.as_object().unwrap().clone(),
            delegated: None,
            timeout_ms: 30_000,
        }
    }

    #[tokio::test]
    async fn sessions_create_enforces_contract_and_single_authority() {
        let (_dir, auth) = crate::authn::tests::test_auth(true);
        let user = auth
            .users
            .create_user("federated-user", "Federated User", "pw", "", "member")
            .unwrap();
        let svc = AuthCoreService::new(auth.clone(), "mesh-a");
        let max_method = format!("{}:{}", "a".repeat(32), "b".repeat(64));
        let before_unauthorized = auth.sessions.active_count();
        let unauthorized = svc
            .call(call(
                "media",
                "sessions.create",
                json!({
                    "user_id": user.id,
                    "auth_method": "federated:google",
                    "authenticated_at_ms": 1_700_000_000_123_u64
                }),
            ))
            .await
            .unwrap_err();
        assert_eq!(
            unauthorized.fault,
            Fault::Denied,
            "only the approved identity provider can establish a federated session"
        );
        assert_eq!(
            auth.sessions.active_count(),
            before_unauthorized,
            "refused caller creates no session"
        );

        let created = svc
            .call(call(
                "identity-services",
                "sessions.create",
                json!({
                    "user_id": user.id,
                    "auth_method": max_method,
                    "expires_ms": 60_000
                }),
            ))
            .await
            .unwrap();
        assert_eq!(
            auth.sessions
                .validate(created["session_id"].as_str().unwrap()),
            Some(user.id.clone())
        );
        assert!(created["max_age_seconds"]
            .as_u64()
            .is_some_and(|age| age <= 60));
        let created_session = auth
            .sessions
            .get(created["session_id"].as_str().unwrap())
            .unwrap();
        assert_eq!(
            created_session.authenticated_at_ms, None,
            "no provider evidence stays absent"
        );

        let authenticated = svc
            .call(call(
                "identity-services",
                "sessions.create",
                json!({
                    "user_id": user.id,
                    "auth_method": "federated:google",
                    "authenticated_at_ms": 1_700_000_000_123_u64
                }),
            ))
            .await
            .unwrap();
        assert_eq!(
            auth.sessions
                .get(authenticated["session_id"].as_str().unwrap())
                .unwrap()
                .authenticated_at_ms,
            Some(1_700_000_000_123)
        );

        for bad in [json!(-1), json!("1700000000000"), json!(u64::MAX)] {
            let error = svc
                .call(call(
                    "identity-services",
                    "sessions.create",
                    json!({
                        "user_id": user.id,
                        "auth_method": "federated:google",
                        "authenticated_at_ms": bad
                    }),
                ))
                .await
                .unwrap_err();
            assert_eq!(error.fault, Fault::InvalidRequest);
        }

        let too_long_method = format!("{}:{}", "a".repeat(32), "b".repeat(65));
        for method in [
            "Federated:google",
            "federated:Google",
            "federated:",
            "federated:google:extra",
            too_long_method.as_str(),
        ] {
            let error = svc
                .call(call(
                    "identity-services",
                    "sessions.create",
                    json!({
                        "user_id": user.id,
                        "auth_method": method
                    }),
                ))
                .await
                .unwrap_err();
            assert_eq!(error.fault, Fault::InvalidRequest, "{method}");
        }
        let error = svc
            .call(call(
                "identity-services",
                "sessions.create",
                json!({
                    "user_id": "",
                    "auth_method": "federated:google"
                }),
            ))
            .await
            .unwrap_err();
        assert_eq!(error.fault, Fault::InvalidRequest);
        let error = svc
            .call(call(
                "identity-services",
                "sessions.create",
                json!({
                    "user_id": user.id,
                    "auth_method": "password"
                }),
            ))
            .await
            .unwrap_err();
        assert_eq!(
            error.fault,
            Fault::Denied,
            "password authentication remains core-owned"
        );
        assert_eq!(
            auth.sessions
                .validate(created["session_id"].as_str().unwrap()),
            Some(user.id)
        );
    }

    #[tokio::test]
    async fn users_and_keys() {
        let (_d, auth) = crate::authn::tests::test_auth(true);
        let u = auth
            .users
            .create_user("olga", "Olga", "o-1", "", "owner")
            .unwrap();
        let svc = AuthCoreService::new(auth, "mesh-a");
        let ok = svc
            .call(call(
                "remote-access",
                "users.authenticate",
                json!({"username": "olga", "password": "o-1"}),
            ))
            .await
            .unwrap();
        assert_eq!(ok["user"]["ref"]["id"], u.id.as_str());
        assert_eq!(ok["scopes"], json!(["read", "write", "admin"]));
        assert!(ok.to_string().find("argon2").is_none());
        let denied = svc
            .call(call(
                "grid",
                "users.authenticate",
                json!({"username": "olga", "password": "o-1"}),
            ))
            .await
            .unwrap_err();
        assert_eq!(denied.fault, Fault::Denied);
        for _ in 0..MAX_FAILURES_PER_MINUTE {
            let e = svc
                .call(call(
                    "media",
                    "users.authenticate",
                    json!({"username": "olga", "password": "x"}),
                ))
                .await
                .unwrap_err();
            assert_eq!(e.fault, Fault::Denied);
        }
        let e = svc
            .call(call(
                "media",
                "users.authenticate",
                json!({"username": "olga", "password": "o-1"}),
            ))
            .await
            .unwrap_err();
        assert_eq!(e.fault, Fault::ResourceExhausted);
        let v = svc
            .call(call(
                "grid",
                "users.find",
                json!({"mesh": "mesh-a", "username": "olga"}),
            ))
            .await
            .unwrap();
        assert_eq!(v["user"], json!({"mesh": "mesh-a", "id": u.id}));
        let other = svc
            .call(call(
                "grid",
                "users.get",
                json!({"user": {"mesh": "mesh-b", "id": u.id}}),
            ))
            .await
            .unwrap_err();
        assert_eq!(
            other.fault,
            Fault::NotFound,
            "equal local IDs on another mesh are a different user"
        );
        let e = svc
            .call(call("grid", "secrets.open", json!({})))
            .await
            .unwrap_err();
        assert_eq!(e.fault, Fault::Unsupported);
    }
}
