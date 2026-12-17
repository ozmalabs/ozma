// SPDX-License-Identifier: AGPL-3.0-only
//! The OIDC provider: discovery, JWKS and the authorization-code flow that
//! legacy left as a TODO (`/auth/token` answers 501, `/auth/authorize` is
//! advertised but not served).
//!
//! The flow is **opt in**: it runs only when `idp_config.json` lists
//! `oidc_clients`. Without clients every answer is the legacy one, byte for
//! byte. With clients:
//!
//! * `GET /auth/authorize` (not a manifest route yet; README, IDS-AUTHORIZE):
//!   `response_type=code` only; the client and an exactly registered
//!   `redirect_uri` are checked before anything is redirected (errors about
//!   them are answered, never redirected); `scope` must contain `openid`;
//!   PKCE with `S256` is required for public clients and accepted from
//!   confidential ones (`plain` is refused); `state` is returned verbatim,
//!   `nonce` goes into the ID token; `iss` is added to the response (RFC
//!   9207). Without a browser session the user is sent to `/auth/login`
//!   with the request as `redirect_to`; `prompt=none` answers
//!   `login_required` instead. Repeated parameters are `invalid_request`.
//! * `POST /auth/token`: `grant_type=authorization_code`; client
//!   authentication by `client_secret_post`, or `client_secret_basic` when
//!   the `authorization` header reaches the capability (it does not through
//!   an A4.4 edge on an `auth: none` route); confidential clients are
//!   compared by SHA-256 in constant time; codes are single use (a replay
//!   is `invalid_grant` and revokes the access token the code produced),
//!   bound to client and `redirect_uri`, live `code_ttl_seconds` (60 s); the
//!   PKCE verifier is checked when a challenge was given and refused when
//!   none was (downgrade). The ID token (`aud` = client, `nonce`,
//!   `auth_time`) is signed by the core ([`crate::core::sign_id_token`]); it
//!   carries no `scopes` claim, so `auth.verify_jwt` and the core's verifier
//!   reject it as an API credential. The access token is opaque and only
//!   good for `/auth/userinfo`.

use std::collections::HashMap;
use std::sync::Mutex;

use ozma_capability::CoreClient;
use serde_json::{json, Map, Value};

use crate::config::IdpConfig;
use crate::core::{self, UserRef};
use crate::pyhttp;
use crate::util::{ct_eq, hex, now, pkce_s256, sha256, token_urlsafe};

pub const MAX_GRANTS: usize = 10_000;
pub const SUPPORTED_SCOPES: [&str; 3] = ["openid", "profile", "email"];

/// The discovery document (`IdentityProvider.oidc_discovery`), with the
/// code-flow members when clients are configured.
pub fn discovery(cfg: &IdpConfig) -> Value {
    let issuer = cfg.issuer();
    let mut d = json!({
        "issuer": issuer,
        "authorization_endpoint": format!("{issuer}/auth/authorize"),
        "token_endpoint": format!("{issuer}/auth/token"),
        "userinfo_endpoint": format!("{issuer}/auth/userinfo"),
        "jwks_uri": format!("{issuer}/auth/jwks"),
        "response_types_supported": ["code"],
        "subject_types_supported": ["public"],
        "id_token_signing_alg_values_supported": ["EdDSA"],
        "scopes_supported": ["openid", "profile", "email"],
        "grant_types_supported": ["authorization_code"],
    });
    if cfg.code_flow() {
        let m = d.as_object_mut().expect("object");
        m.insert("code_challenge_methods_supported".into(), json!(["S256"]));
        m.insert("token_endpoint_auth_methods_supported".into(), json!(["client_secret_post", "client_secret_basic", "none"]));
        m.insert("claims_supported".into(), json!(["sub", "iss", "aud", "exp", "iat", "auth_time", "nonce", "preferred_username", "name", "email"]));
        m.insert("authorization_response_iss_parameter_supported".into(), json!(true));
    }
    d
}

/// The minimal document of the core's built-in JWT issuer (IdP off).
pub fn minimal_discovery(base: &str) -> Value {
    json!({
        "issuer": base,
        "authorization_endpoint": format!("{base}/auth/login"),
        "token_endpoint": format!("{base}/api/v1/auth/token"),
        "jwks_uri": format!("{base}/auth/jwks"),
        "response_types_supported": ["code"],
        "subject_types_supported": ["public"],
        "id_token_signing_alg_values_supported": ["EdDSA"],
    })
}

#[derive(Debug, Clone)]
struct CodeGrant {
    client_id: String,
    redirect_uri: String,
    user: UserRef,
    scope: Vec<String>,
    nonce: Option<String>,
    challenge: Option<String>,
    auth_time: Option<f64>,
    expires_at: f64,
}

#[derive(Debug, Clone)]
enum Code {
    Live(CodeGrant),
    /// Redeemed; a replay revokes `access_token`.
    Used { access_token: Option<String>, expires_at: f64 },
}

#[derive(Debug, Clone)]
pub struct AccessGrant {
    pub user: UserRef,
    pub client_id: String,
    pub scope: Vec<String>,
    pub expires_at: f64,
}

#[derive(Default)]
pub struct Provider {
    codes: Mutex<HashMap<String, Code>>,
    tokens: Mutex<HashMap<String, AccessGrant>>,
}

/// What `/auth/authorize` answers.
#[derive(Debug, PartialEq)]
pub enum Authorize {
    /// An error about the client or `redirect_uri`: shown, not redirected.
    Error { status: u16, error: String, description: String },
    /// 302 to the client (code or error).
    Redirect(String),
    /// 303 to the login page, back here afterwards.
    Login(String),
}

/// What `/auth/token` answers.
#[derive(Debug, PartialEq)]
pub struct TokenAnswer {
    pub status: u16,
    pub body: Value,
    pub basic_challenge: bool,
}

fn token_error(status: u16, error: &str, description: &str) -> TokenAnswer {
    TokenAnswer { status, body: json!({"error": error, "error_description": description}), basic_challenge: false }
}

/// RFC 7636 4.1: 43 to 128 unreserved characters.
fn pkce_value_ok(v: &str) -> bool {
    (43..=128).contains(&v.len()) && v.bytes().all(|b| b.is_ascii_alphanumeric() || b"-._~".contains(&b))
}

fn append_query(uri: &str, pairs: &[(&str, &str)]) -> String {
    let q = pyhttp::urlencode(pairs.iter().copied());
    let sep = if uri.contains('?') { '&' } else { '?' };
    format!("{uri}{sep}{q}")
}

fn prune<V>(m: &mut HashMap<String, V>, expires: impl Fn(&V) -> f64, now: f64) {
    m.retain(|_, v| expires(v) >= now);
    while m.len() >= MAX_GRANTS {
        let Some(k) = m.iter().min_by(|a, b| expires(a.1).total_cmp(&expires(b.1))).map(|(k, _)| k.clone()) else { break };
        m.remove(&k);
    }
}

impl Provider {
    /// `GET /auth/authorize`. `params` are the decoded query pairs;
    /// `request_target` is the path and query to come back to after login;
    /// `session` is the signed-in user and verified authentication time, if known.
    pub fn authorize(&self, cfg: &IdpConfig, params: &[(String, String)], request_target: &str, session: Option<(UserRef, Option<f64>)>) -> Authorize {
        let mut seen: HashMap<&str, &str> = HashMap::new();
        let mut repeated = false;
        for (k, v) in params {
            if seen.insert(k.as_str(), v.as_str()).is_some() {
                repeated = true;
            }
        }
        let get = |k: &str| seen.get(k).copied().filter(|v| !v.is_empty());
        let Some(client) = get("client_id").and_then(|c| cfg.client(c)) else {
            return Authorize::Error { status: 400, error: "invalid_client".into(), description: "unknown client_id".into() };
        };
        let Some(redirect_uri) = get("redirect_uri").filter(|r| client.redirect_uris.iter().any(|u| u == r)) else {
            return Authorize::Error { status: 400, error: "invalid_request".into(), description: "redirect_uri is not registered for this client".into() };
        };
        let state = get("state");
        let issuer = cfg.issuer().to_string();
        let fail = |error: &str, description: &str| {
            let mut pairs = vec![("error", error), ("error_description", description)];
            if let Some(s) = state {
                pairs.push(("state", s));
            }
            pairs.push(("iss", issuer.as_str()));
            Authorize::Redirect(append_query(redirect_uri, &pairs))
        };
        if repeated {
            return fail("invalid_request", "repeated parameter");
        }
        if get("response_type") != Some("code") {
            return fail("unsupported_response_type", "only response_type=code is supported");
        }
        let scope: Vec<String> = get("scope").unwrap_or("").split(' ').filter(|s| !s.is_empty()).map(str::to_string).collect();
        if !scope.iter().any(|s| s == "openid") {
            return fail("invalid_scope", "scope must include openid");
        }
        let scope: Vec<String> = scope.into_iter().filter(|s| SUPPORTED_SCOPES.contains(&s.as_str())).collect();
        let challenge = get("code_challenge");
        match (challenge, get("code_challenge_method")) {
            (None, Some(_)) => return fail("invalid_request", "code_challenge_method without code_challenge"),
            (None, None) if client.secret_sha256.is_none() => return fail("invalid_request", "PKCE (S256) is required for public clients"),
            (Some(_), m) if m != Some("S256") => return fail("invalid_request", "code_challenge_method must be S256"),
            (Some(c), _) if c.len() != 43 || !pkce_value_ok(c) => return fail("invalid_request", "malformed code_challenge"),
            _ => {}
        }
        let nonce = get("nonce");
        let max_age = match get("max_age") {
            Some(value) => match value.parse::<u64>() {
                Ok(age) => Some(age),
                Err(_) => return fail("invalid_request", "max_age must be a non-negative integer"),
            },
            None => None,
        };
        if nonce.is_some_and(|n| n.len() > 256) || state.is_some_and(|s| s.len() > 1024) {
            return fail("invalid_request", "state or nonce too long");
        }
        let Some((user, auth_time)) = session else {
            if get("prompt").is_some_and(|p| p.split(' ').any(|x| x == "none")) {
                return fail("login_required", "no browser session");
            }
            let q = pyhttp::urlencode([("redirect_to", request_target)]);
            return Authorize::Login(format!("/auth/login?{q}"));
        };
        if let Some(max_age) = max_age {
            let Some(auth_time) = auth_time else {
                return fail("login_required", "the session has no verified authentication time");
            };
            let current_time = now();
            if auth_time > current_time || current_time - auth_time > max_age as f64 {
                return fail("login_required", "the session authentication time is invalid or too old");
            }
        }
        let code = token_urlsafe(32);
        let t = now();
        let grant = CodeGrant {
            client_id: client.client_id.clone(),
            redirect_uri: redirect_uri.to_string(),
            user,
            scope,
            nonce: nonce.map(str::to_string),
            challenge: challenge.map(str::to_string),
            auth_time,
            expires_at: t + cfg.code_ttl_seconds as f64,
        };
        {
            let mut codes = crate::lock(&self.codes);
            prune(
                &mut codes,
                |c| match c {
                    Code::Live(g) => g.expires_at,
                    Code::Used { expires_at, .. } => *expires_at,
                },
                t,
            );
            codes.insert(code.clone(), Code::Live(grant));
        }
        let mut pairs = vec![("code", code.as_str())];
        if let Some(s) = state {
            pairs.push(("state", s));
        }
        pairs.push(("iss", issuer.as_str()));
        Authorize::Redirect(append_query(redirect_uri, &pairs))
    }

    /// `POST /auth/token`. `form` is the decoded body; `basic` the
    /// `client_secret_basic` credentials when the header reached us.
    pub async fn token(&self, cfg: &IdpConfig, core: &CoreClient, form: &crate::form::Form, basic: Option<(String, String)>) -> TokenAnswer {
        if form.get("grant_type") != Some("authorization_code") {
            return token_error(400, "unsupported_grant_type", "only authorization_code is supported");
        }
        let used_basic = basic.is_some();
        let (client_id, secret) = match basic {
            Some((id, s)) => {
                if form.get("client_secret").is_some() {
                    return token_error(400, "invalid_request", "more than one client authentication method");
                }
                if form.get("client_id").is_some_and(|c| c != id) {
                    return token_error(400, "invalid_request", "client_id does not match the authorization header");
                }
                (id, Some(s))
            }
            None => (form.get("client_id").unwrap_or("").to_string(), form.get("client_secret").map(str::to_string)),
        };
        let invalid_client = || TokenAnswer { basic_challenge: used_basic, ..token_error(401, "invalid_client", "client authentication failed") };
        let Some(client) = cfg.client(&client_id) else { return invalid_client() };
        match (&client.secret_sha256, &secret) {
            (Some(want), Some(got)) if ct_eq(hex(&sha256(got.as_bytes())).as_bytes(), want.as_bytes()) => {}
            (None, None) => {}
            _ => return invalid_client(),
        }
        let Some(code) = form.get("code") else { return token_error(400, "invalid_request", "code is required") };
        let t = now();
        let grant = {
            let mut codes = crate::lock(&self.codes);
            match codes.get(code).cloned() {
                Some(Code::Live(g)) if g.expires_at >= t => {
                    codes.insert(code.to_string(), Code::Used { access_token: None, expires_at: g.expires_at + 600.0 });
                    g
                }
                Some(Code::Used { access_token, .. }) => {
                    if let Some(a) = access_token {
                        crate::lock(&self.tokens).remove(&a);
                    }
                    return token_error(400, "invalid_grant", "authorization code already used");
                }
                _ => return token_error(400, "invalid_grant", "unknown or expired authorization code"),
            }
        };
        if grant.client_id != client.client_id {
            return token_error(400, "invalid_grant", "authorization code was issued to another client");
        }
        if form.get("redirect_uri") != Some(grant.redirect_uri.as_str()) {
            return token_error(400, "invalid_grant", "redirect_uri does not match the authorization request");
        }
        match (&grant.challenge, form.get("code_verifier")) {
            (Some(c), Some(v)) if pkce_value_ok(v) && ct_eq(pkce_s256(v).as_bytes(), c.as_bytes()) => {}
            (None, None) => {}
            _ => return token_error(400, "invalid_grant", "PKCE verification failed"),
        }
        let view = match core::user_get(core, &grant.user).await {
            Ok(Some(v)) => v,
            Ok(None) => return token_error(400, "invalid_grant", "the user no longer exists"),
            Err(_) => return token_error(503, "temporarily_unavailable", "user lookup failed"),
        };
        let iat = t.floor() as i64;
        let mut claims = Map::new();
        claims.insert("iss".into(), json!(cfg.issuer()));
        claims.insert("sub".into(), json!(grant.user.id));
        claims.insert("aud".into(), json!(client.client_id));
        claims.insert("iat".into(), json!(iat));
        claims.insert("exp".into(), json!(iat + cfg.id_token_ttl_seconds));
        if let Some(auth_time) = grant.auth_time {
            claims.insert("auth_time".into(), json!(auth_time.floor() as i64));
        }
        if let Some(n) = &grant.nonce {
            claims.insert("nonce".into(), json!(n));
        }
        profile_claims(&mut claims, &view, &grant.scope);
        let claims_json = Value::Object(claims).to_string();
        let id_token = match core::sign_id_token(core, &claims_json).await {
            Ok(t) => t,
            Err(e) => {
                tracing::warn!("ID token not signed: {}", ozma_capability::fault::fault_name(e.fault));
                return token_error(503, "temporarily_unavailable", "the core did not sign the ID token");
            }
        };
        let access = token_urlsafe(32);
        {
            let mut tokens = crate::lock(&self.tokens);
            prune(&mut tokens, |g| g.expires_at, t);
            tokens.insert(
                access.clone(),
                AccessGrant { user: grant.user.clone(), client_id: client.client_id.clone(), scope: grant.scope.clone(), expires_at: t + cfg.access_token_ttl_seconds as f64 },
            );
        }
        if let Some(Code::Used { access_token, .. }) = crate::lock(&self.codes).get_mut(code) {
            *access_token = Some(access.clone());
        }
        TokenAnswer {
            status: 200,
            body: json!({
                "access_token": access,
                "token_type": "Bearer",
                "expires_in": cfg.access_token_ttl_seconds,
                "scope": grant.scope.join(" "),
                "id_token": id_token,
            }),
            basic_challenge: false,
        }
    }

    /// The grant of an access token, if live.
    pub fn access(&self, token: &str) -> Option<AccessGrant> {
        let t = now();
        let mut tokens = crate::lock(&self.tokens);
        match tokens.get(token) {
            Some(g) if g.expires_at >= t => Some(g.clone()),
            Some(_) => {
                tokens.remove(token);
                None
            }
            None => None,
        }
    }
}

/// Profile claims from a `userView` for the granted scopes.
pub fn profile_claims(claims: &mut Map<String, Value>, view: &Value, scope: &[String]) {
    let s = |k: &str| view.get(k).and_then(Value::as_str).unwrap_or("").to_string();
    if scope.iter().any(|x| x == "profile") {
        claims.insert("preferred_username".into(), json!(s("username")));
        claims.insert("name".into(), json!(s("display_name")));
    }
    if scope.iter().any(|x| x == "email") {
        let e = s("email");
        if !e.is_empty() {
            claims.insert("email".into(), json!(e));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::OidcClient;

    fn cfg() -> IdpConfig {
        IdpConfig {
            enabled: true,
            issuer_url: "https://idp.test".into(),
            oidc_clients: vec![
                OidcClient { client_id: "pub".into(), redirect_uris: vec!["https://rp.test/cb".into()], secret_sha256: None },
                OidcClient { client_id: "conf".into(), redirect_uris: vec!["https://rp.test/cb?x=1".into()], secret_sha256: Some(hex(&sha256(b"s"))) },
            ],
            ..IdpConfig::default()
        }
    }

    fn p(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
        pairs.iter().map(|(a, b)| (a.to_string(), b.to_string())).collect()
    }

    fn user() -> Option<(UserRef, Option<f64>)> {
        Some((UserRef { mesh: "local".into(), id: "u1".into() }, Some(1.0)))
    }

    #[test]
    fn max_age_requires_fresh_forwarded_authentication_time() {
        let provider = Provider::default();
        let config = cfg();
        let challenge = pkce_s256(&"v".repeat(43));
        let request = [
            ("response_type", "code"),
            ("client_id", "pub"),
            ("redirect_uri", "https://rp.test/cb"),
            ("scope", "openid"),
            ("state", "st"),
            ("code_challenge", challenge.as_str()),
            ("code_challenge_method", "S256"),
            ("max_age", "60"),
        ];
        let session = |auth_time| {
            Some((
                UserRef {
                    mesh: "local".into(),
                    id: "u1".into(),
                },
                auth_time,
            ))
        };

        assert!(
            matches!(provider.authorize(&config, &p(&request), "/", session(None)), Authorize::Redirect(url) if url.contains("error=login_required"))
        );
        assert!(
            matches!(provider.authorize(&config, &p(&request), "/", session(Some(f64::MAX))), Authorize::Redirect(url) if url.contains("error=login_required"))
        );

        let auth_time = now().floor() - 10.0;
        let Authorize::Redirect(url) =
            provider.authorize(&config, &p(&request), "/", session(Some(auth_time)))
        else {
            panic!("fresh provider/core authentication time should authorize max_age")
        };
        let params = pyhttp::Query::parse(url.split_once('?').unwrap().1);
        let code = params.get("code").unwrap();
        let Code::Live(grant) = crate::lock(&provider.codes).get(code).unwrap().clone() else {
            panic!("authorization must create a one-use code")
        };
        assert_eq!(grant.auth_time, Some(auth_time));
    }

    #[test]
    fn authorize_validation() {
        let pr = Provider::default();
        let c = cfg();
        let ch = pkce_s256(&"v".repeat(43));
        let base = [("response_type", "code"), ("client_id", "pub"), ("redirect_uri", "https://rp.test/cb"), ("scope", "openid profile"), ("state", "st"), ("code_challenge", ch.as_str()), ("code_challenge_method", "S256")];
        // Unknown client and unregistered redirect URIs are never redirected.
        assert!(matches!(pr.authorize(&c, &p(&[("client_id", "x"), ("redirect_uri", "https://rp.test/cb")]), "/", user()), Authorize::Error { .. }));
        for bad in ["https://rp.test/cb/", "https://rp.test/cb?a=1", "https://evil.test/cb", "HTTPS://rp.test/cb"] {
            let mut q = p(&base);
            q[2].1 = bad.into();
            assert!(matches!(pr.authorize(&c, &q, "/", user()), Authorize::Error { .. }), "{bad}");
        }
        let Authorize::Redirect(r) = pr.authorize(&c, &p(&base), "/", user()) else { panic!() };
        assert!(r.starts_with("https://rp.test/cb?code=") && r.contains("&state=st&iss=https%3A%2F%2Fidp.test"));
        // Public client without PKCE, plain PKCE, no openid, wrong type, repeats.
        let without: Vec<_> = p(&base).into_iter().filter(|(k, _)| !k.starts_with("code_challenge")).collect();
        assert!(matches!(pr.authorize(&c, &without, "/", user()), Authorize::Redirect(r) if r.contains("error=invalid_request")));
        let mut plain = p(&base);
        plain[6].1 = "plain".into();
        assert!(matches!(pr.authorize(&c, &plain, "/", user()), Authorize::Redirect(r) if r.contains("error=invalid_request")));
        let mut noid = p(&base);
        noid[3].1 = "profile".into();
        assert!(matches!(pr.authorize(&c, &noid, "/", user()), Authorize::Redirect(r) if r.contains("error=invalid_scope")));
        let mut tok = p(&base);
        tok[0].1 = "token".into();
        assert!(matches!(pr.authorize(&c, &tok, "/", user()), Authorize::Redirect(r) if r.contains("error=unsupported_response_type")));
        let mut rep = p(&base);
        rep.push(("state".into(), "other".into()));
        assert!(matches!(pr.authorize(&c, &rep, "/", user()), Authorize::Redirect(r) if r.contains("error=invalid_request")));
        // Not signed in: login, or login_required with prompt=none.
        let mut missing_time = p(&base);
        missing_time.push(("max_age".into(), "0".into()));
        assert!(matches!(pr.authorize(&c, &missing_time, "/", Some((UserRef { mesh: "local".into(), id: "u1".into() }, None))), Authorize::Redirect(r) if r.contains("error=login_required") && r.contains("verified+authentication+time")));
        let mut bad_max_age = p(&base);
        bad_max_age.push(("max_age".into(), "not-an-integer".into()));
        assert!(matches!(pr.authorize(&c, &bad_max_age, "/", user()), Authorize::Redirect(r) if r.contains("error=invalid_request")));
        let mut stale_time = p(&base);
        stale_time.push(("max_age".into(), "0".into()));
        assert!(matches!(pr.authorize(&c, &stale_time, "/", user()), Authorize::Redirect(r) if r.contains("error=login_required") && r.contains("too+old")));
        assert!(matches!(pr.authorize(&c, &missing_time, "/", Some((UserRef { mesh: "local".into(), id: "u1".into() }, Some(f64::MAX)))), Authorize::Redirect(r) if r.contains("error=login_required") && r.contains("invalid+or+too+old")));
        assert_eq!(pr.authorize(&c, &p(&base), "/auth/authorize?a=b", None), Authorize::Login("/auth/login?redirect_to=%2Fauth%2Fauthorize%3Fa%3Db".into()));
        let mut none = p(&base);
        none.push(("prompt".into(), "none".into()));
        assert!(matches!(pr.authorize(&c, &none, "/", None), Authorize::Redirect(r) if r.contains("error=login_required") && r.contains("state=st")));
        // A registered URI with a query keeps it.
        let conf = [("response_type", "code"), ("client_id", "conf"), ("redirect_uri", "https://rp.test/cb?x=1"), ("scope", "openid")];
        assert!(matches!(pr.authorize(&c, &p(&conf), "/", user()), Authorize::Redirect(r) if r.starts_with("https://rp.test/cb?x=1&code=")));
    }
}
