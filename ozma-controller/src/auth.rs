// SPDX-License-Identifier: AGPL-3.0-only
//! Core-local shim of the legacy controller's request authentication, for
//! routes served by a capability other than `legacy` (P1; replaced by core
//! authentication at C1).
//!
//! Until C1 the Python controller authenticates every request it serves.
//! When a capability split out of it serves routes, the edge must produce
//! the principal and scopes itself. This shim applies the legacy rules of
//! `controller/api.py` `auth_middleware` that can reach such a route:
//!
//! * auth disabled (`OZMA_AUTH` off): every request gets all scopes;
//! * a client address in the WireGuard bypass subnets (`10.200.0.0/16`
//!   plus the mesh ULA `/48`, configured here) gets all scopes;
//! * `Authorization: Bearer <JWT>`: `auth.verify_jwt`, Ed25519 (`EdDSA`)
//!   over `header.payload` with the controller's JWT key, `exp` not passed,
//!   `sub` and `scopes` present. Scopes other than `read`, `write`,
//!   `admin` are dropped (the A4 context has only these). Tokens designating
//!   the media content audience are refused: this is a generic bearer path,
//!   not the content verifier.
//!
//! Not reproduced, because no grid path reaches them: auth-exempt paths,
//! share grant tokens, node bearer tokens and the app-host credential.
//!
//! The shim verifies with the public half of the JWT key, configured
//! core-locally as the operator-provisioned seed file the legacy
//! controller reads (`OZMA_JWT_KEY_FILE`, raw 32-byte seed or 64-byte
//! secret key, mode 0600) or as the public key in hex. A key wrapped under
//! the controller master key (the legacy default) needs the hex form.

use std::net::IpAddr;
use std::path::Path;

use axum::extract::ConnectInfo;
use base64::Engine;
use ed25519_dalek::{Signature, Verifier, VerifyingKey};
use ozma_capability::context::{AuthMethod, Principal, PrincipalId, PrincipalKind};
use ozma_capability::edge::Authenticator;
use ozma_capability::host::Authenticated;
use ozma_capability::scopes::Scope;
use serde::Deserialize;
use serde_json::Value;

use crate::edge::ConnInfo;

/// Core-local configuration of the shim.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LegacyJwtConfig {
    /// Whether the legacy controller has auth enabled (`OZMA_AUTH`).
    pub enabled: bool,
    /// The JWT signing key file the legacy controller uses (raw seed).
    #[serde(default)]
    pub seed_file: Option<std::path::PathBuf>,
    /// Or the Ed25519 public key, 64 hex digits.
    #[serde(default)]
    pub public_key_hex: Option<String>,
    /// WireGuard bypass subnets (`AuthConfig.wireguard_bypass_subnets`).
    #[serde(default = "default_bypass")]
    pub bypass_subnets: Vec<String>,
}

fn default_bypass() -> Vec<String> {
    vec!["10.200.0.0/16".into()]
}

/// Scopes of the legacy controller, as the edge sees them.
pub const ALL_SCOPES: [Scope; 3] = [Scope::Read, Scope::Write, Scope::Admin];

#[derive(Debug, Clone)]
pub struct LegacyJwt {
    enabled: bool,
    key: Option<VerifyingKey>,
    bypass: Vec<(IpAddr, u8)>,
}

fn parse_net(s: &str) -> anyhow::Result<(IpAddr, u8)> {
    let (ip, prefix) = s.split_once('/').unwrap_or((s, ""));
    let ip: IpAddr = ip.parse()?;
    let max = if ip.is_ipv4() { 32 } else { 128 };
    let prefix = if prefix.is_empty() { max } else { prefix.parse()? };
    anyhow::ensure!(prefix <= max, "prefix /{prefix} too long for {ip}");
    Ok((ip, prefix))
}

fn in_net(ip: IpAddr, (net, prefix): (IpAddr, u8)) -> bool {
    match (ip, net) {
        (IpAddr::V4(a), IpAddr::V4(n)) => {
            let mask = if prefix == 0 { 0 } else { u32::MAX << (32 - prefix) };
            u32::from(a) & mask == u32::from(n) & mask
        }
        (IpAddr::V6(a), IpAddr::V6(n)) => {
            let mask = if prefix == 0 { 0 } else { u128::MAX << (128 - prefix) };
            u128::from(a) & mask == u128::from(n) & mask
        }
        _ => false,
    }
}

impl LegacyJwt {
    pub fn from_config(c: &LegacyJwtConfig) -> anyhow::Result<Self> {
        let key = match (&c.seed_file, &c.public_key_hex) {
            (Some(path), None) => Some(key_from_seed_file(path)?),
            (None, Some(hex)) => {
                let bytes: Vec<u8> = (0..hex.len())
                    .step_by(2)
                    .map(|i| u8::from_str_radix(hex.get(i..i + 2).unwrap_or("zz"), 16))
                    .collect::<Result<_, _>>()?;
                let bytes: [u8; 32] = bytes.try_into().map_err(|_| anyhow::anyhow!("public_key_hex is not 32 bytes"))?;
                Some(VerifyingKey::from_bytes(&bytes)?)
            }
            (None, None) if !c.enabled => None,
            (None, None) => anyhow::bail!("auth.legacy_jwt needs seed_file or public_key_hex when enabled"),
            (Some(_), Some(_)) => anyhow::bail!("auth.legacy_jwt: give seed_file or public_key_hex, not both"),
        };
        Ok(Self {
            enabled: c.enabled,
            key,
            bypass: c.bypass_subnets.iter().map(|s| parse_net(s)).collect::<Result<_, _>>()?,
        })
    }

    pub fn enabled(&self) -> bool {
        self.enabled
    }

    /// `auth.verify_jwt`: the claims of a valid token.
    pub fn verify(&self, token: &str, now: f64) -> Option<Value> {
        let key = self.key.as_ref()?;
        let mut parts = token.split('.');
        let (h, p, s) = (parts.next()?, parts.next()?, parts.next()?);
        if parts.next().is_some() {
            return None;
        }
        let b64 = |x: &str| base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(x.trim_end_matches('=')).ok();
        let header: Value = serde_json::from_slice(&b64(h)?).ok()?;
        if header.get("alg")?.as_str()? != "EdDSA" {
            return None;
        }
        let sig = Signature::from_slice(&b64(s)?).ok()?;
        key.verify(format!("{h}.{p}").as_bytes(), &sig).ok()?;
        let claims: Value = serde_json::from_slice(&b64(p)?).ok()?;
        let exp = claims.get("exp").and_then(Value::as_f64).unwrap_or(0.0);
        if exp < now || claims.get("sub").is_none() || claims.get("scopes").is_none() {
            return None;
        }
        let media_audience = ozma_controller_auth::jwt::MEDIA_CONTENT_AUDIENCE;
        let media_designated = match claims.get("aud") {
            Some(Value::String(a)) => a == media_audience,
            Some(Value::Array(a)) => a.iter().any(|x| x.as_str() == Some(media_audience)),
            _ => false,
        };
        if media_designated {
            return None;
        }
        Some(claims)
    }

    fn all(id: &str, method: AuthMethod) -> Option<Authenticated> {
        Some(Authenticated {
            principal: Principal {
                kind: PrincipalKind::User,
                id: PrincipalId::new(id)?,
            },
            scopes: ALL_SCOPES.to_vec(),
            session: None,
            auth_method: Some(method),
        })
    }
}

fn key_from_seed_file(path: &Path) -> anyhow::Result<VerifyingKey> {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    let meta = std::fs::symlink_metadata(path)?;
    anyhow::ensure!(meta.file_type().is_file(), "{} is not a regular file", path.display());
    anyhow::ensure!(meta.permissions().mode() & 0o077 == 0, "{} must be mode 0600", path.display());
    anyhow::ensure!(meta.uid() == unsafe { libc::geteuid() }, "{} is not owned by this user", path.display());
    let raw = std::fs::read(path)?;
    let seed: [u8; 32] = match raw.len() {
        32 => raw[..].try_into()?,
        64 => raw[..32].try_into()?,
        n => anyhow::bail!("{}: {n} bytes, expected a 32-byte seed or 64-byte secret key", path.display()),
    };
    Ok(ed25519_dalek::SigningKey::from_bytes(&seed).verifying_key())
}

fn now() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

impl Authenticator for LegacyJwt {
    fn authenticate(&self, parts: &axum::http::request::Parts) -> Option<Authenticated> {
        if !self.enabled {
            return Self::all("legacy:auth-disabled", AuthMethod::None);
        }
        if let Some(ConnectInfo(conn)) = parts.extensions.get::<ConnectInfo<ConnInfo>>() {
            if self.bypass.iter().any(|n| in_net(conn.peer.ip(), *n)) {
                return Self::all("legacy:wireguard", AuthMethod::Wireguard);
            }
        }
        let header = parts.headers.get(axum::http::header::AUTHORIZATION)?.to_str().ok()?;
        let token = header.strip_prefix("Bearer ")?;
        let claims = self.verify(token, now())?;
        let sub = match claims.get("sub")? {
            Value::String(s) => s.clone(),
            other => other.to_string(),
        };
        let mut scopes: Vec<Scope> = claims
            .get("scopes")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(|s| match s.as_str()? {
                        "read" => Some(Scope::Read),
                        "write" => Some(Scope::Write),
                        "admin" => Some(Scope::Admin),
                        _ => None,
                    })
                    .collect()
            })
            .unwrap_or_default();
        scopes.sort();
        scopes.dedup();
        Some(Authenticated {
            principal: Principal {
                kind: PrincipalKind::User,
                id: PrincipalId::new(format!("legacy:{sub}"))?,
            },
            scopes,
            session: None,
            auth_method: Some(AuthMethod::Jwt),
        })
    }
}

/// `has_scope` of the legacy controller: admin implies every scope;
/// otherwise the scope must be held literally (`write` does not imply
/// `read`, unlike the A4 hierarchy).
pub fn legacy_has_scope(held: &[Scope], required: Scope) -> bool {
    held.contains(&Scope::Admin) || held.contains(&required)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ed25519_dalek::Signer;

    fn token(key: &ed25519_dalek::SigningKey, claims: &Value) -> String {
        let e = |b: &[u8]| base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(b);
        let h = e(br#"{"alg":"EdDSA","typ":"JWT"}"#);
        let p = e(claims.to_string().as_bytes());
        let s = e(&key.sign(format!("{h}.{p}").as_bytes()).to_bytes());
        format!("{h}.{p}.{s}")
    }

    #[test]
    fn verifies_legacy_tokens() {
        let key = ed25519_dalek::SigningKey::from_bytes(&[7u8; 32]);
        let hex: String = key.verifying_key().to_bytes().iter().map(|b| format!("{b:02x}")).collect();
        let shim = LegacyJwt::from_config(&LegacyJwtConfig {
            enabled: true,
            seed_file: None,
            public_key_hex: Some(hex),
            bypass_subnets: default_bypass(),
        })
        .unwrap();
        let good = token(&key, &serde_json::json!({"sub": "u1", "scopes": ["read"], "iat": 1, "exp": 2_000_000_000}));
        assert_eq!(shim.verify(&good, 1_900_000_000.0).unwrap()["sub"], "u1");
        assert!(shim.verify(&good, 2_000_000_001.0).is_none(), "expired");
        let other = ed25519_dalek::SigningKey::from_bytes(&[8u8; 32]);
        assert!(shim.verify(&token(&other, &serde_json::json!({"sub": "u", "scopes": [], "exp": 2_000_000_000})), 0.0).is_none());
        assert!(shim.verify(&token(&key, &serde_json::json!({"sub": "u", "exp": 2_000_000_000})), 0.0).is_none(), "no scopes");
        let media = ozma_controller_auth::jwt::MEDIA_CONTENT_AUDIENCE;
        for aud in [serde_json::json!(media), serde_json::json!(["other", media])] {
            let media_token = token(&key, &serde_json::json!({"sub": "u1", "scopes": ["read"], "exp": 2_000_000_000, "aud": aud}));
            assert!(shim.verify(&media_token, 1_900_000_000.0).is_none(), "media audience {aud} accepted by generic bearer");
        }
        let non_media = token(&key, &serde_json::json!({"sub": "u1", "scopes": ["read"], "exp": 2_000_000_000, "aud": "other"}));
        assert_eq!(shim.verify(&non_media, 1_900_000_000.0).unwrap()["sub"], "u1");
        let mut tampered = good.clone();
        tampered.insert(good.find('.').unwrap() + 2, 'x');
        assert!(shim.verify(&tampered, 0.0).is_none());
        assert!(legacy_has_scope(&[Scope::Admin], Scope::Write));
        assert!(!legacy_has_scope(&[Scope::Write], Scope::Read));
        assert!(in_net("10.200.3.4".parse().unwrap(), parse_net("10.200.0.0/16").unwrap()));
        assert!(!in_net("10.201.3.4".parse().unwrap(), parse_net("10.200.0.0/16").unwrap()));
    }
}
