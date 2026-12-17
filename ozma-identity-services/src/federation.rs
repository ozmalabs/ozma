// SPDX-License-Identifier: AGPL-3.0-only
//! External federation (social login): `IdentityProvider.social_redirect`
//! and `social_callback`.
//!
//! Without `federation_exchange` (the default) the behaviour is legacy's:
//! the redirect carries `client_id`, `redirect_uri`, `response_type`,
//! `state` and `scope`, and a callback with a valid state renders the login
//! page with `<Provider> login not yet fully implemented`. No outbound call
//! is made.
//!
//! With `federation_exchange: true` (opt in; it needs an egress lease per
//! provider, README *Needs*), the redirect also carries a PKCE `S256`
//! challenge and a `nonce`, and the callback exchanges the code at the
//! provider's token endpoint (`client_secret_post` with the verifier),
//! verifies the ID token against the provider's JWKS (`RS256`, `ES256` or
//! `EdDSA`; `iss`, `aud`/`azp`, `exp`, `iat`, `nonce`), or for an OAuth 2
//! provider without ID tokens (GitHub) reads its user endpoint, then signs
//! in the local user that `federation_links` names for the external
//! subject, or for a verified e-mail address. No link, no sign-in: users
//! are never created (`allow_self_registration` stays unsupported; the core
//! offers no user creation to capabilities).
//!
//! OAuth states are single use, bound to the provider, live 600 s and are
//! capped at [`MAX_STATES`] (legacy pruned them only on a callback).

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::Duration;

use bytes::Bytes;
use ozma_capability::CoreClient;
use serde_json::Value;

use crate::config::{IdpConfig, SocialProvider};
use crate::core::{self, UserRef};
use crate::jose::{audience_ok, Jws};
use crate::page::safe_redirect;
use crate::pyhttp;
use crate::util::{now, pkce_s256, py_title, token_urlsafe};

pub const STATE_TTL: f64 = 600.0;
pub const MAX_STATES: usize = 1000;
pub const CLOCK_SKEW: f64 = 60.0;
const NET_TIMEOUT: Duration = Duration::from_secs(10);
const NET_MAX_BODY: usize = 1 << 20;

#[derive(Debug, Clone)]
struct StateData {
    provider: String,
    redirect_to: String,
    created_at: f64,
    nonce: Option<String>,
    verifier: Option<String>,
}

#[derive(Default)]
pub struct Federation {
    states: Mutex<HashMap<String, StateData>>,
}

/// What a callback answers.
#[derive(Debug, PartialEq)]
pub enum Callback {
    /// The login page with an error.
    Page { error: String, redirect_to: String },
    /// Sign the user in and go to `redirect_to`.
    SignIn { user: UserRef, redirect_to: String, authenticated_at_ms: Option<u64> },
}

fn prune(states: &mut HashMap<String, StateData>, t: f64) {
    states.retain(|_, v| t - v.created_at < STATE_TTL);
}

impl Federation {
    /// `social_redirect`: the `Location` of the 307.
    pub fn redirect(&self, cfg: &IdpConfig, provider_type: &str, redirect_to: &str) -> String {
        let redirect_to = safe_redirect(redirect_to);
        let Some(provider) = cfg.provider(provider_type) else {
            return "/auth/login?error=unknown_provider".into();
        };
        let state = token_urlsafe(32);
        let t = now();
        let (nonce, verifier) = if cfg.federation_exchange { (Some(token_urlsafe(16)), Some(token_urlsafe(32))) } else { (None, None) };
        {
            let mut s = crate::lock(&self.states);
            prune(&mut s, t);
            while s.len() >= MAX_STATES {
                let Some(k) = s.iter().min_by(|a, b| a.1.created_at.total_cmp(&b.1.created_at)).map(|(k, _)| k.clone()) else { break };
                s.remove(&k);
            }
            s.insert(state.clone(), StateData { provider: provider_type.into(), redirect_to, created_at: t, nonce: nonce.clone(), verifier: verifier.clone() });
        }
        let callback_url = format!("{}/auth/callback/{provider_type}", cfg.issuer_url);
        let challenge = verifier.as_deref().map(pkce_s256);
        let mut params: Vec<(&str, &str)> = vec![
            ("client_id", &provider.client_id),
            ("redirect_uri", &callback_url),
            ("response_type", "code"),
            ("state", &state),
            ("scope", "openid email profile"),
        ];
        if let (Some(c), Some(n)) = (challenge.as_deref(), nonce.as_deref()) {
            params.push(("code_challenge", c));
            params.push(("code_challenge_method", "S256"));
            params.push(("nonce", n));
        }
        format!("{}?{}", provider.authorize_url, pyhttp::urlencode(params))
    }

    /// `social_callback`.
    pub async fn callback(&self, cfg: &IdpConfig, core: &CoreClient, mesh: &str, provider_type: &str, query: &pyhttp::Query) -> Callback {
        let code = query.get("code").unwrap_or("");
        let state = query.get("state").unwrap_or("");
        let data = {
            let mut s = crate::lock(&self.states);
            let d = s.remove(state);
            prune(&mut s, now());
            d
        };
        let Some(data) = data.filter(|d| d.provider == provider_type) else {
            return Callback::Page { error: "Invalid OAuth state".into(), redirect_to: "/".into() };
        };
        let title = py_title(provider_type);
        let redirect_to = data.redirect_to.clone();
        let page = |error: String| Callback::Page { error, redirect_to: redirect_to.clone() };
        if !cfg.federation_exchange {
            tracing::info!("Social callback from {provider_type} with code (exchange not yet implemented)");
            return page(format!("{title} login not yet fully implemented"));
        }
        let Some(provider) = cfg.provider(provider_type) else { return page(format!("{title} login failed")) };
        if query.get("error").is_some() || code.is_empty() {
            return page(format!("{title} login failed"));
        }
        let identity = match exchange(core, cfg, provider, code, &data).await {
            Ok(i) => i,
            Err(why) => {
                tracing::warn!("{provider_type} sign-in refused: {why}");
                return page(format!("{title} login failed"));
            }
        };
        let linked = cfg.federation_links.iter().find(|l| {
            l.provider == provider_type
                && (l.subject.as_deref() == Some(identity.subject.as_str()) || (identity.verified_email.is_some() && l.email.is_some() && l.email == identity.verified_email))
        });
        let unlinked = || page(format!("No Ozma account is linked to this {title} account"));
        let Some(link) = linked else { return unlinked() };
        let user = UserRef { mesh: mesh.into(), id: link.user_id.clone() };
        match core::user_get(core, &user).await {
            Ok(Some(_)) => Callback::SignIn { user, redirect_to, authenticated_at_ms: identity.authenticated_at_ms },
            Ok(None) => unlinked(),
            Err(_) => page(format!("{title} login failed")),
        }
    }
}

/// The external identity a provider vouched for.
#[derive(Debug, Clone, PartialEq)]
pub struct ExternalIdentity {
    pub subject: String,
    pub verified_email: Option<String>,
    /// Provider-asserted end-user authentication time, after ID-token
    /// signature and claim validation; absent for OAuth-only providers.
    pub authenticated_at_ms: Option<u64>,
}

async fn client_secret(core: &CoreClient, p: &SocialProvider) -> Result<zeroize::Zeroizing<String>, String> {
    if let Some(sealed) = &p.client_secret_sealed {
        let pt = core::unseal(core, core::LEASE_SOCIAL_SECRETS, sealed, &core::aad(&format!("social/{}/client_secret", p.kind)))
            .await
            .map_err(|e| format!("client secret not opened: {}", ozma_capability::fault::fault_name(e.fault)))?;
        return Ok(zeroize::Zeroizing::new(String::from_utf8_lossy(&pt).into_owned()));
    }
    Ok(zeroize::Zeroizing::new(p.client_secret.clone()))
}

async fn get_json(url: &str, headers: &[(&str, &str)]) -> Result<Value, String> {
    let a = crate::net::request("GET", url, headers, Bytes::new(), NET_TIMEOUT, NET_MAX_BODY).await.map_err(|e| format!("GET failed: {}", e.httpx_name()))?;
    if a.status != 200 {
        return Err(format!("GET answered {}", a.status));
    }
    serde_json::from_slice(&a.body).map_err(|_| "GET answered no JSON".to_string())
}

async fn exchange(core: &CoreClient, cfg: &IdpConfig, p: &SocialProvider, code: &str, data: &StateData) -> Result<ExternalIdentity, String> {
    let secret = client_secret(core, p).await?;
    let callback_url = format!("{}/auth/callback/{}", cfg.issuer_url, p.kind);
    let mut pairs: Vec<(&str, &str)> = vec![("grant_type", "authorization_code"), ("code", code), ("redirect_uri", &callback_url), ("client_id", &p.client_id)];
    if !secret.is_empty() {
        pairs.push(("client_secret", secret.as_str()));
    }
    if let Some(v) = &data.verifier {
        pairs.push(("code_verifier", v));
    }
    let body = zeroize::Zeroizing::new(pyhttp::urlencode(pairs));
    let a = crate::net::request(
        "POST",
        &p.token_url,
        &[("content-type", "application/x-www-form-urlencoded"), ("accept", "application/json")],
        Bytes::from(body.as_bytes().to_vec()),
        NET_TIMEOUT,
        NET_MAX_BODY,
    )
    .await
    .map_err(|e| format!("token endpoint: {}", e.httpx_name()))?;
    if a.status != 200 {
        return Err(format!("token endpoint answered {}", a.status));
    }
    let tok: Value = serde_json::from_slice(&a.body).map_err(|_| "token endpoint answered no JSON".to_string())?;
    if p.issuer.is_empty() {
        // OAuth 2 only (GitHub): the user endpoint names the account.
        let at = tok.get("access_token").and_then(Value::as_str).ok_or("no access_token")?;
        let bearer = zeroize::Zeroizing::new(format!("Bearer {at}"));
        let u = get_json(&p.userinfo_url, &[("authorization", bearer.as_str()), ("accept", "application/json"), ("user-agent", "ozma-identity-services")]).await?;
        let subject = match u.get("id") {
            Some(Value::Number(n)) => n.to_string(),
            Some(Value::String(s)) if !s.is_empty() => s.clone(),
            _ => return Err("user endpoint without id".into()),
        };
        return Ok(ExternalIdentity { subject, verified_email: None, authenticated_at_ms: None });
    }
    let raw = tok.get("id_token").and_then(Value::as_str).ok_or("no id_token")?;
    let jws = Jws::parse(raw).ok_or("malformed id_token")?;
    let jwks = get_json(&p.jwks_uri, &[("accept", "application/json")]).await?;
    if !jws.verify(&jwks) {
        return Err("id_token signature does not verify".into());
    }
    verify_claims(&jws.claims, p, data.nonce.as_deref(), now())
}

/// The ID-token claim checks (OIDC Core 3.1.3.7).
pub fn verify_claims(c: &serde_json::Map<String, Value>, p: &SocialProvider, nonce: Option<&str>, t: f64) -> Result<ExternalIdentity, String> {
    let iss = c.get("iss").and_then(Value::as_str).unwrap_or("");
    let iss_ok = iss == p.issuer || (p.kind == "google" && iss == "accounts.google.com");
    if !iss_ok {
        return Err("wrong iss".into());
    }
    if !audience_ok(c, &p.client_id) {
        return Err("wrong aud".into());
    }
    let exp = c.get("exp").and_then(Value::as_f64).ok_or("no exp")?;
    if exp + CLOCK_SKEW < t {
        return Err("expired".into());
    }
    if c.get("iat").and_then(Value::as_f64).is_some_and(|i| i > t + CLOCK_SKEW) {
        return Err("iat in the future".into());
    }
    if c.get("nonce").and_then(Value::as_str) != nonce {
        return Err("nonce mismatch".into());
    }
    let subject = c.get("sub").and_then(Value::as_str).filter(|s| !s.is_empty()).ok_or("no sub")?.to_string();
    let verified = matches!(c.get("email_verified"), Some(Value::Bool(true))) || c.get("email_verified").and_then(Value::as_str) == Some("true");
    let verified_email = c.get("email").and_then(Value::as_str).filter(|_| verified).map(str::to_string);
    let authenticated_at_ms = match c.get("auth_time") {
        None => None,
        Some(value) => {
            let seconds = value.as_f64().filter(|seconds| seconds.is_finite() && *seconds >= 0.0).ok_or("invalid auth_time")?;
            let milliseconds = seconds * 1000.0;
            if seconds > t + CLOCK_SKEW || !milliseconds.is_finite() || milliseconds >= u64::MAX as f64 {
                return Err("auth_time in the future or out of range".into());
            }
            Some(milliseconds.floor() as u64)
        }
    };
    Ok(ExternalIdentity { subject, verified_email, authenticated_at_ms })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn google() -> SocialProvider {
        SocialProvider::from_value(&json!({"type": "google", "client_id": "cid"})).unwrap()
    }

    #[test]
    fn claims() {
        let p = google();
        let c = |v: Value| v.as_object().unwrap().clone();
        let good = json!({"iss": "https://accounts.google.com", "aud": "cid", "exp": 200.0, "iat": 100, "nonce": "n", "sub": "s", "email": "a@x", "email_verified": true});
        assert_eq!(verify_claims(&c(good.clone()), &p, Some("n"), 150.0).unwrap(), ExternalIdentity { subject: "s".into(), verified_email: Some("a@x".into()), authenticated_at_ms: None });
        for (k, v) in [("iss", json!("https://evil")), ("aud", json!("other")), ("exp", json!(10)), ("iat", json!(1000)), ("nonce", json!("m")), ("sub", json!(""))] {
            let mut b = good.clone();
            b[k] = v;
            assert!(verify_claims(&c(b), &p, Some("n"), 150.0).is_err(), "{k}");
        }
        let mut unverified = good.clone();
        unverified["email_verified"] = json!(false);
        assert_eq!(verify_claims(&c(unverified), &p, Some("n"), 150.0).unwrap().verified_email, None);
        let mut authenticated = good.clone();
        authenticated["auth_time"] = json!(123);
        assert_eq!(verify_claims(&c(authenticated.clone()), &p, Some("n"), 150.0).unwrap().authenticated_at_ms, Some(123_000));
        authenticated["auth_time"] = json!(123.4567);
        assert_eq!(verify_claims(&c(authenticated.clone()), &p, Some("n"), 150.0).unwrap().authenticated_at_ms, Some(123_456));
        authenticated["auth_time"] = json!(-0.001);
        assert!(verify_claims(&c(authenticated.clone()), &p, Some("n"), 150.0).is_err(), "negative auth_time is refused");
        authenticated["auth_time"] = json!(1.0e20);
        assert!(verify_claims(&c(authenticated.clone()), &p, Some("n"), 150.0).is_err(), "out-of-range auth_time is refused");
        authenticated["auth_time"] = json!(u64::MAX as f64 / 1000.0);
        assert!(verify_claims(&c(authenticated.clone()), &p, Some("n"), 150.0).is_err(), "rounded u64 boundary is refused before saturating conversion");
        authenticated["auth_time"] = json!(211);
        assert!(verify_claims(&c(authenticated.clone()), &p, Some("n"), 150.0).is_err(), "future auth_time is refused");
        authenticated["auth_time"] = json!("123");
        assert!(verify_claims(&c(authenticated), &p, Some("n"), 150.0).is_err(), "string auth_time is refused");
        let mut nononce = good;
        nononce.as_object_mut().unwrap().remove("nonce");
        assert!(verify_claims(&c(nononce), &p, Some("n"), 150.0).is_err(), "a missing nonce is a mismatch");
    }

    #[test]
    fn redirect_like_legacy() {
        let f = Federation::default();
        let cfg = IdpConfig { issuer_url: "http://c.test".into(), social_providers: vec![google()], ..IdpConfig::default() };
        let r = f.redirect(&cfg, "google", "//evil");
        assert!(r.starts_with("https://accounts.google.com/o/oauth2/v2/auth?client_id=cid&redirect_uri=http%3A%2F%2Fc.test%2Fauth%2Fcallback%2Fgoogle&response_type=code&state="));
        assert!(r.ends_with("&scope=openid+email+profile"));
        assert_eq!(f.redirect(&cfg, "x", "/"), "/auth/login?error=unknown_provider");
        let cfg = IdpConfig { federation_exchange: true, ..cfg };
        let r = f.redirect(&cfg, "google", "/");
        assert!(r.contains("&code_challenge_method=S256&nonce="));
    }
}
