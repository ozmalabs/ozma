// SPDX-License-Identifier: AGPL-3.0-only
//! Configuration: `idp.IdPConfig`/`SocialProvider` (legacy
//! `controller/idp_config.json`, now the `idp-config` storage lease) and
//! `vaultwarden.VaultwardenConfig` (legacy `Config.vaultwarden_*`), with
//! the settings of the `settings` lease on top.
//!
//! Settings (`identity-services` setting lease):
//!
//! * `identity-services.idp`: `{enabled, issuer_url, session_ttl_seconds,
//!   public_origin}`. `enabled` replaces `Config.idp_enabled and
//!   Config.auth_enabled` (the core decides whether auth is on); the other
//!   members override `idp_config.json`. `public_origin` is the scheme and
//!   host the minimal discovery document names when the IdP is off (legacy:
//!   `request.base_url`; the capability sees only the `Host` header).
//! * `identity-services.vaultwarden`: `{enabled, data_dir, port,
//!   admin_token_sealed, oidc_enabled, oidc_client_id,
//!   oidc_client_secret_sealed, oidc_issuer_url, signup_disabled,
//!   org_creation_disabled, runtime}`. `runtime` is `"docker"` to opt in to
//!   the Docker CLI (VAULT-DOCKER); anything else keeps Vaultwarden off.
//!
//! `idp_config.json` keeps the legacy members and adds, all optional:
//! `social_providers[].{issuer, authorize_url, token_url, jwks_uri,
//! userinfo_url, client_secret_sealed}`, `federation_exchange` (opt in to the
//! code exchange with social providers), `federation_links` (which local
//! user an external identity signs in as), `oidc_clients` (relying parties
//! of the authorization-code flow) and the token lifetimes.

use serde_json::Value;

/// The legacy default issuer of the discovery document.
pub const DEFAULT_ISSUER: &str = "http://localhost:7380";

#[derive(Debug, Clone, PartialEq)]
pub struct SocialProvider {
    pub kind: String,
    pub client_id: String,
    /// Plaintext from `idp_config.json` (legacy); see `client_secret_sealed`.
    pub client_secret: String,
    /// `{envelope_b64}` sealed under the proposed `social-client-secrets`
    /// lease (README, needs).
    pub client_secret_sealed: Option<String>,
    pub authorize_url: String,
    pub token_url: String,
    /// Expected `iss` of the provider's ID tokens; empty: no ID token
    /// (GitHub, OAuth 2 only).
    pub issuer: String,
    pub jwks_uri: String,
    /// OAuth 2 user endpoint for providers without ID tokens.
    pub userinfo_url: String,
}

impl SocialProvider {
    /// `SocialProvider.from_dict`; `None` without `type` (Python: KeyError).
    pub fn from_value(d: &Value) -> Option<SocialProvider> {
        let kind = d.get("type")?.as_str()?.to_string();
        let s = |k: &str| d.get(k).and_then(Value::as_str).unwrap_or("").to_string();
        let (authorize, token, issuer, jwks, userinfo) = match kind.as_str() {
            "google" => (
                "https://accounts.google.com/o/oauth2/v2/auth",
                "https://oauth2.googleapis.com/token",
                "https://accounts.google.com",
                "https://www.googleapis.com/oauth2/v3/certs",
                "",
            ),
            "github" => ("https://github.com/login/oauth/authorize", "https://github.com/login/oauth/access_token", "", "", "https://api.github.com/user"),
            "apple" => (
                "https://appleid.apple.com/auth/authorize",
                "https://appleid.apple.com/auth/token",
                "https://appleid.apple.com",
                "https://appleid.apple.com/auth/keys",
                "",
            ),
            _ => ("", "", "", "", ""),
        };
        let or = |k: &str, dflt: &str| {
            let v = s(k);
            if v.is_empty() { dflt.to_string() } else { v }
        };
        Some(SocialProvider {
            client_id: s("client_id"),
            client_secret: s("client_secret"),
            client_secret_sealed: d.get("client_secret_sealed").and_then(|v| v.get("envelope_b64")).and_then(Value::as_str).map(str::to_string),
            authorize_url: or("authorize_url", authorize),
            token_url: or("token_url", token),
            issuer: or("issuer", issuer),
            jwks_uri: or("jwks_uri", jwks),
            userinfo_url: or("userinfo_url", userinfo),
            kind,
        })
    }
}

/// A relying party of the authorization-code flow.
#[derive(Debug, Clone, PartialEq)]
pub struct OidcClient {
    pub client_id: String,
    /// Exact-match redirect URIs (no wildcards, no prefix match).
    pub redirect_uris: Vec<String>,
    /// Lowercase hex SHA-256 of the client secret; `None` for a public
    /// client, which must use PKCE.
    pub secret_sha256: Option<String>,
}

/// An external identity linked to a local user.
#[derive(Debug, Clone, PartialEq)]
pub struct FederationLink {
    pub provider: String,
    /// The provider's `sub` (or GitHub's numeric `id` as text).
    pub subject: Option<String>,
    /// A verified e-mail address (`email_verified: true` required).
    pub email: Option<String>,
    pub user_id: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct IdpConfig {
    pub enabled: bool,
    pub issuer_url: String,
    pub social_providers: Vec<SocialProvider>,
    pub federation: Value,
    pub session_ttl_seconds: i64,
    pub refresh_ttl_seconds: i64,
    pub allow_self_registration: bool,
    pub public_origin: Option<String>,
    pub federation_exchange: bool,
    pub federation_links: Vec<FederationLink>,
    pub oidc_clients: Vec<OidcClient>,
    pub id_token_ttl_seconds: i64,
    pub access_token_ttl_seconds: i64,
    pub code_ttl_seconds: i64,
}

impl Default for IdpConfig {
    fn default() -> Self {
        IdpConfig {
            enabled: false,
            issuer_url: String::new(),
            social_providers: Vec::new(),
            federation: Value::Object(Default::default()),
            session_ttl_seconds: 86_400,
            refresh_ttl_seconds: 604_800,
            allow_self_registration: false,
            public_origin: None,
            federation_exchange: false,
            federation_links: Vec::new(),
            oidc_clients: Vec::new(),
            id_token_ttl_seconds: 300,
            access_token_ttl_seconds: 3600,
            code_ttl_seconds: 60,
        }
    }
}

fn int(d: &Value, k: &str, dflt: i64) -> i64 {
    match d.get(k) {
        Some(v) if v.is_i64() => v.as_i64().unwrap_or(dflt),
        _ => dflt,
    }
}

impl IdpConfig {
    /// `IdPConfig.from_dict`; `None` where Python raised (then `main.py`
    /// logs `Failed to load IdP config` and keeps the defaults).
    pub fn from_value(d: &Value) -> Option<IdpConfig> {
        let d = d.as_object().map(|_| d)?;
        let providers = match d.get("social_providers") {
            None => Vec::new(),
            Some(Value::Array(a)) => a.iter().map(SocialProvider::from_value).collect::<Option<Vec<_>>>()?,
            Some(_) => return None,
        };
        let clients = d
            .get("oidc_clients")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(|c| {
                        Some(OidcClient {
                            client_id: c.get("client_id")?.as_str()?.to_string(),
                            redirect_uris: c.get("redirect_uris")?.as_array()?.iter().filter_map(|u| u.as_str().map(str::to_string)).collect(),
                            secret_sha256: c.get("client_secret_sha256").and_then(Value::as_str).map(|s| s.to_ascii_lowercase()),
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();
        let links = d
            .get("federation_links")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(|l| {
                        Some(FederationLink {
                            provider: l.get("provider")?.as_str()?.to_string(),
                            subject: l.get("subject").and_then(Value::as_str).map(str::to_string),
                            email: l.get("email").and_then(Value::as_str).map(str::to_string),
                            user_id: l.get("user_id")?.as_str()?.to_string(),
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();
        let dflt = IdpConfig::default();
        Some(IdpConfig {
            enabled: d.get("enabled").and_then(Value::as_bool).unwrap_or(false),
            issuer_url: d.get("issuer_url").and_then(Value::as_str).unwrap_or("").to_string(),
            social_providers: providers,
            federation: d.get("federation").cloned().unwrap_or(dflt.federation),
            session_ttl_seconds: int(d, "session_ttl_seconds", dflt.session_ttl_seconds),
            refresh_ttl_seconds: int(d, "refresh_ttl_seconds", dflt.refresh_ttl_seconds),
            allow_self_registration: d.get("allow_self_registration").and_then(Value::as_bool).unwrap_or(false),
            public_origin: None,
            federation_exchange: d.get("federation_exchange").and_then(Value::as_bool).unwrap_or(false),
            federation_links: links,
            oidc_clients: clients,
            id_token_ttl_seconds: int(d, "id_token_ttl_seconds", dflt.id_token_ttl_seconds).clamp(1, 3600),
            access_token_ttl_seconds: int(d, "access_token_ttl_seconds", dflt.access_token_ttl_seconds).clamp(1, 86_400),
            code_ttl_seconds: int(d, "code_ttl_seconds", dflt.code_ttl_seconds).clamp(1, 600),
        })
    }

    /// `idp_config.json` (if any) with the `identity-services.idp` setting.
    pub fn load(file: Option<&Value>, setting: Option<&Value>) -> IdpConfig {
        let mut cfg = match file {
            Some(v) => IdpConfig::from_value(v).unwrap_or_else(|| {
                tracing::warn!("Failed to load IdP config");
                IdpConfig::default()
            }),
            None => IdpConfig::default(),
        };
        let s = setting.cloned().unwrap_or(Value::Null);
        cfg.enabled = s.get("enabled").and_then(Value::as_bool).unwrap_or(false);
        if let Some(i) = s.get("issuer_url").and_then(Value::as_str) {
            cfg.issuer_url = i.to_string();
        }
        if s.get("session_ttl_seconds").is_some() {
            cfg.session_ttl_seconds = int(&s, "session_ttl_seconds", cfg.session_ttl_seconds);
        }
        cfg.public_origin = s.get("public_origin").and_then(Value::as_str).map(|o| o.trim_end_matches('/').to_string());
        cfg
    }

    /// The issuer the discovery document and the ID tokens name.
    pub fn issuer(&self) -> &str {
        if self.issuer_url.is_empty() {
            DEFAULT_ISSUER
        } else {
            &self.issuer_url
        }
    }

    /// `Secure` on the session cookie (legacy: an https issuer URL).
    pub fn secure_cookie(&self) -> bool {
        self.issuer_url.starts_with("https")
    }

    pub fn provider(&self, kind: &str) -> Option<&SocialProvider> {
        self.social_providers.iter().find(|p| p.kind == kind)
    }

    pub fn client(&self, id: &str) -> Option<&OidcClient> {
        self.oidc_clients.iter().find(|c| c.client_id == id)
    }

    /// Whether the authorization-code flow is configured (otherwise
    /// `/auth/token` answers the legacy 501).
    pub fn code_flow(&self) -> bool {
        !self.oidc_clients.is_empty()
    }
}

/// `VaultwardenConfig`.
#[derive(Debug, Clone, PartialEq)]
pub struct VaultConfig {
    pub enabled: bool,
    pub data_dir: String,
    pub port: u16,
    pub admin_token_sealed: Option<String>,
    pub oidc_enabled: bool,
    pub oidc_client_id: String,
    pub oidc_client_secret_sealed: Option<String>,
    pub oidc_issuer_url: String,
    pub signup_disabled: bool,
    pub org_creation_disabled: bool,
    /// Opt-in to the Docker CLI (`runtime: "docker"`).
    pub docker: bool,
}

pub const VAULT_DEFAULT_PORT: u16 = 8222;

impl Default for VaultConfig {
    fn default() -> Self {
        VaultConfig {
            enabled: false,
            data_dir: String::new(),
            port: VAULT_DEFAULT_PORT,
            admin_token_sealed: None,
            oidc_enabled: false,
            oidc_client_id: String::new(),
            oidc_client_secret_sealed: None,
            oidc_issuer_url: String::new(),
            signup_disabled: true,
            org_creation_disabled: false,
            docker: false,
        }
    }
}

impl VaultConfig {
    pub fn from_setting(s: Option<&Value>) -> VaultConfig {
        let mut c = VaultConfig::default();
        let Some(s) = s else { return c };
        let b = |k: &str, d: bool| s.get(k).and_then(Value::as_bool).unwrap_or(d);
        let t = |k: &str| s.get(k).and_then(Value::as_str).unwrap_or("").to_string();
        let sealed = |k: &str| s.get(k).and_then(|v| v.get("envelope_b64")).and_then(Value::as_str).map(str::to_string);
        c.enabled = b("enabled", false);
        c.data_dir = t("data_dir");
        c.port = s.get("port").and_then(Value::as_u64).and_then(|p| u16::try_from(p).ok()).filter(|p| *p > 0).unwrap_or(VAULT_DEFAULT_PORT);
        c.admin_token_sealed = sealed("admin_token_sealed");
        c.oidc_enabled = b("oidc_enabled", false);
        c.oidc_client_id = t("oidc_client_id");
        c.oidc_client_secret_sealed = sealed("oidc_client_secret_sealed");
        c.oidc_issuer_url = t("oidc_issuer_url");
        c.signup_disabled = b("signup_disabled", true);
        c.org_creation_disabled = b("org_creation_disabled", false);
        c.docker = s.get("runtime").and_then(Value::as_str) == Some("docker");
        c
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn legacy_defaults_and_errors() {
        let c = IdpConfig::from_value(&json!({"issuer_url": "https://x", "social_providers": [{"type": "google", "client_id": "c"}]})).unwrap();
        assert_eq!(c.social_providers[0].authorize_url, "https://accounts.google.com/o/oauth2/v2/auth");
        assert_eq!(c.session_ttl_seconds, 86_400);
        assert!(IdpConfig::from_value(&json!({"social_providers": [{"client_id": "c"}]})).is_none(), "KeyError: type");
        let l = IdpConfig::load(Some(&json!({"social_providers": [{}], "issuer_url": "https://x"})), Some(&json!({"enabled": true})));
        assert_eq!(l.issuer_url, "", "a config that fails to load leaves the defaults");
        assert!(l.enabled);
        assert_eq!(l.issuer(), DEFAULT_ISSUER);
        let v = VaultConfig::from_setting(Some(&json!({"enabled": true, "port": 9000, "runtime": "docker"})));
        assert!(v.enabled && v.docker && v.port == 9000 && v.signup_disabled);
    }
}
