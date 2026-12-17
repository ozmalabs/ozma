// SPDX-License-Identifier: AGPL-3.0-only
//! Everything identity-services asks of the core (`org.ozma.controller.core`
//! 1.4+, K-core.5 / C4 shapes).
//!
//! Contract methods: `users.authenticate`, `users.get`,
//! `identity.public_keys`, `settings.get`, `secrets.open` (lease form),
//! `extensions.register`. Beyond the contract (README, *Needs from core*):
//! `secrets.seal`, `secrets.unseal`, `secrets.close` for the Vaultwarden
//! secrets, and the **proposed** ID-token signing:
//! `secrets.open {key: "jwt", operations: ["sign"]}` and
//! `identity.sign {handle, domain: "oidc-id-token-v1", claims_b64}`
//! answering `{token}`, where the core writes the JWS header
//! (`{"alg":"EdDSA","typ":"JWT","kid":<current JWT key>}`), checks the claims
//! (an object with `iss`, `sub`, `aud`, `iat`, `exp`, at most 3600 s apart,
//! and no `scopes`, so an ID token is never a controller API credential) and
//! signs with the current JWT key. No call returns private key material and
//! no private key is ever in this process.

use std::time::Duration;

use base64::Engine;
use ozma_capability::client::CallOptions;
use ozma_capability::fault::{Fault, FaultError};
use ozma_capability::CoreClient;
use serde_json::{json, Value};

use crate::util::B64;

pub const CORE: &str = "org.ozma.controller.core";
pub const CORE_MAJOR: u32 = 1;
pub const CONTRACT: &str = "org.ozma.controller.identity-services";

/// Secret leases of the manifest.
pub const LEASE_VAULT_ADMIN_TOKEN: &str = "vault-admin-token";
pub const LEASE_VAULT_OIDC_SECRET: &str = "vault-oidc-client-secret";
/// Proposed lease for social client secrets (not in the contract).
pub const LEASE_SOCIAL_SECRETS: &str = "social-client-secrets";

/// Proposed signing domain and key.
pub const DOMAIN_ID_TOKEN: &str = "oidc-id-token-v1";
pub const KEY_JWT: &str = "jwt";

/// AAD binding a sealed value to its place.
pub fn aad(what: &str) -> String {
    format!("{CONTRACT}/{what}")
}

/// A core call; numbers are restored ([`crate::pyextra::unmagic`]).
pub async fn call(core: &CoreClient, method: &str, args: Value) -> Result<Value, FaultError> {
    call_timeout(core, method, args, None).await
}

pub async fn call_timeout(core: &CoreClient, method: &str, args: Value, timeout: Option<Duration>) -> Result<Value, FaultError> {
    let options = CallOptions { timeout_ms: timeout.map(|t| t.as_millis().max(1) as u64), ..Default::default() };
    let (v, _) = core.call_with(CORE, CORE_MAJOR, method, args, options).await?;
    Ok(crate::pyextra::unmagic(v))
}

fn missing(what: &str) -> FaultError {
    FaultError::new(Fault::BackendUnavailable, format!("core answer without {what}"))
}

/// `settings.get`; `None` when unset.
pub async fn setting(core: &CoreClient, key: &str) -> Result<Option<Value>, FaultError> {
    match call(core, "settings.get", json!({"key": key})).await {
        Ok(v) => Ok(v.get("value").cloned()),
        Err(e) if e.fault == Fault::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

/// A user reference `{mesh, id}`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UserRef {
    pub mesh: String,
    pub id: String,
}

/// Why `users.authenticate` did not answer a user.
#[derive(Debug)]
pub enum AuthFail {
    /// Wrong username or password (`denied`).
    Denied,
    /// The core's rate limit (`resource_exhausted`).
    Throttled,
    Core(FaultError),
}

/// `users.authenticate {username, password}`.
pub async fn authenticate(core: &CoreClient, username: &str, password: &str) -> Result<UserRef, AuthFail> {
    // The contract caps the lengths; longer input cannot be a valid login.
    if username.chars().count() > 128 || password.chars().count() > 1024 {
        return Err(AuthFail::Denied);
    }
    match call(core, "users.authenticate", json!({"username": username, "password": password})).await {
        Ok(v) => {
            let r = v.get("user").and_then(|u| u.get("ref"));
            let mesh = r.and_then(|r| r.get("mesh")).and_then(Value::as_str);
            let id = r.and_then(|r| r.get("id")).and_then(Value::as_str);
            match (mesh, id) {
                (Some(m), Some(i)) => Ok(UserRef { mesh: m.into(), id: i.into() }),
                _ => Err(AuthFail::Core(missing("user.ref"))),
            }
        }
        Err(e) if e.fault == Fault::Denied => Err(AuthFail::Denied),
        Err(e) if e.fault == Fault::ResourceExhausted => Err(AuthFail::Throttled),
        Err(e) => Err(AuthFail::Core(e)),
    }
}

/// `users.get {user: {mesh, id}}`: the `userView`, `None` for an unknown user.
pub async fn user_get(core: &CoreClient, user: &UserRef) -> Result<Option<Value>, FaultError> {
    match call(core, "users.get", json!({"user": {"mesh": user.mesh, "id": user.id}})).await {
        Ok(v) => Ok(Some(v)),
        Err(e) if e.fault == Fault::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

/// `sessions.create` for an authenticated federated user. Authentication
/// time is passed only when verified by the provider's signed ID token.
pub async fn create_session(core: &CoreClient, user_id: &str, auth_method: &str, authenticated_at_ms: Option<u64>, expires_ms: Option<u64>) -> Result<(String, u64), FaultError> {
    let mut args = serde_json::Map::new();
    args.insert("user_id".into(), json!(user_id));
    args.insert("auth_method".into(), json!(auth_method));
    if let Some(time) = authenticated_at_ms {
        args.insert("authenticated_at_ms".into(), json!(time));
    }
    if let Some(expires) = expires_ms {
        args.insert("expires_ms".into(), json!(expires));
    }
    let result = call(core, "sessions.create", Value::Object(args)).await?;
    let id = result.get("session_id").and_then(Value::as_str).filter(|id| !id.is_empty()).ok_or_else(|| missing("session_id"))?;
    let max_age = result.get("max_age_seconds").and_then(Value::as_u64).filter(|age| *age > 0).ok_or_else(|| missing("max_age_seconds"))?;
    Ok((id.to_owned(), max_age))
}

/// `identity.public_keys`.
pub async fn public_keys(core: &CoreClient) -> Result<Vec<Value>, FaultError> {
    let v = call(core, "identity.public_keys", json!({})).await?;
    Ok(v.get("keys").and_then(Value::as_array).cloned().unwrap_or_default())
}

/// The JWT verification keys (Ed25519 public keys): the current key first,
/// then keys still published for verification (`verify_until` in the
/// future), in core order.
pub fn jwt_keys(keys: &[Value], now: f64) -> Vec<[u8; 32]> {
    let mut current = Vec::new();
    let mut older = Vec::new();
    for k in keys.iter().filter(|k| k.get("purpose").and_then(Value::as_str) == Some("jwt")) {
        let Some(pk) = k.get("public_key_b64").and_then(Value::as_str).and_then(|s| B64.decode(s).ok()).and_then(|b| <[u8; 32]>::try_from(b).ok()) else {
            continue;
        };
        if k.get("current").and_then(Value::as_bool).unwrap_or(true) {
            current.push(pk);
        } else if k.get("verify_until").and_then(Value::as_f64).is_some_and(|t| t > now) {
            older.push(pk);
        }
    }
    current.truncate(1);
    current.extend(older);
    current
}

/// A scoped handle (`secrets.open`), closed when dropped by [`close`].
async fn open(core: &CoreClient, args: Value) -> Result<String, FaultError> {
    let v = call(core, "secrets.open", args).await?;
    v.get("handle").and_then(Value::as_str).map(str::to_string).ok_or_else(|| missing("handle"))
}

/// `secrets.close` (best effort; handles also expire).
pub async fn close(core: &CoreClient, handle: &str) {
    if let Err(e) = call(core, "secrets.close", json!({"handle": handle})).await {
        tracing::debug!("secrets.close: {}", ozma_capability::fault::fault_name(e.fault));
    }
}

/// Seal `plaintext` under the secret lease `lease` with AAD `aad`.
pub async fn seal(core: &CoreClient, lease: &str, plaintext: &[u8], aad: &str) -> Result<String, FaultError> {
    let handle = open(core, json!({"lease": lease, "operations": ["seal"]})).await?;
    let r = call(core, "secrets.seal", json!({"handle": handle, "plaintext_b64": B64.encode(plaintext), "aad_b64": B64.encode(aad)})).await;
    close(core, &handle).await;
    let v = r?;
    v.get("sealed").and_then(Value::as_str).map(str::to_string).ok_or_else(|| missing("sealed"))
}

/// Open a value sealed by [`seal`].
pub async fn unseal(core: &CoreClient, lease: &str, sealed: &str, aad: &str) -> Result<zeroize::Zeroizing<Vec<u8>>, FaultError> {
    let handle = open(core, json!({"lease": lease, "operations": ["unseal"]})).await?;
    let r = call(core, "secrets.unseal", json!({"handle": handle, "sealed": sealed, "aad_b64": B64.encode(aad)})).await;
    close(core, &handle).await;
    let v = r?;
    v.get("plaintext_b64")
        .and_then(Value::as_str)
        .and_then(|s| B64.decode(s).ok())
        .map(zeroize::Zeroizing::new)
        .ok_or_else(|| missing("plaintext_b64"))
}

/// Sign ID-token claims through the core (proposed domain
/// `oidc-id-token-v1`); answers the compact JWS.
pub async fn sign_id_token(core: &CoreClient, claims_json: &str) -> Result<String, FaultError> {
    let handle = open(core, json!({"key": KEY_JWT, "operations": ["sign"]})).await?;
    let r = call(core, "identity.sign", json!({"handle": handle, "domain": DOMAIN_ID_TOKEN, "claims_b64": B64.encode(claims_json)})).await;
    close(core, &handle).await;
    let v = r?;
    v.get("token").and_then(Value::as_str).map(str::to_string).ok_or_else(|| missing("token"))
}

/// `extensions.register`.
pub async fn register_extension(core: &CoreClient, point: &str, method: &str) -> Result<String, FaultError> {
    let v = call(core, "extensions.register", json!({"point": point, "method": method})).await?;
    v.get("registration_id").and_then(Value::as_str).map(str::to_string).ok_or_else(|| missing("registration_id"))
}
