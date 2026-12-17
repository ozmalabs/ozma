// SPDX-License-Identifier: AGPL-3.0-only
//! The core's JWT verifier, copied from `ozma-controller-auth/src/jwt.rs`
//! `verify` (branch controller-migration/c4-keystore, commit dcda0fe24,
//! C1/C4), with `IdentityKeyPair::verify` replaced by ed25519-dalek's strict
//! verification (the same check). It answers whether a token is a controller
//! API credential: `alg == "EdDSA"`, a valid signature, `exp` not in the
//! past, `sub` a string and `scopes` a list of strings.

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use serde_json::{Map, Value};

fn b64url_decode(s: &str) -> Option<Vec<u8>> {
    let trimmed = s.trim_end_matches('=');
    if s.len() - trimmed.len() > 2 {
        return None;
    }
    URL_SAFE_NO_PAD.decode(trimmed).ok()
}

#[derive(Debug, Clone, PartialEq)]
pub struct Claims {
    pub sub: String,
    pub scopes: Vec<String>,
    pub exp: f64,
    pub raw: Map<String, Value>,
}

pub fn verify(token: &str, public_key: &[u8; 32], now: f64) -> Option<Claims> {
    let mut parts = token.split('.');
    let (h, p, s) = (parts.next()?, parts.next()?, parts.next()?);
    if parts.next().is_some() {
        return None;
    }
    let header: Value = serde_json::from_slice(&b64url_decode(h)?).ok()?;
    if header.get("alg").and_then(Value::as_str) != Some("EdDSA") {
        return None;
    }
    let sig: [u8; 64] = b64url_decode(s)?.try_into().ok()?;
    let key = ed25519_dalek::VerifyingKey::from_bytes(public_key).ok()?;
    key.verify_strict(format!("{h}.{p}").as_bytes(), &ed25519_dalek::Signature::from_bytes(&sig)).ok()?;
    let payload: Value = serde_json::from_slice(&b64url_decode(p)?).ok()?;
    let raw = payload.as_object()?.clone();
    let exp = match raw.get("exp") {
        None => 0.0,
        Some(v) => v.as_f64()?,
    };
    if exp < now {
        return None;
    }
    let sub = raw.get("sub")?.as_str()?.to_string();
    let scopes = raw.get("scopes")?.as_array()?.iter().map(|v| v.as_str().map(str::to_string)).collect::<Option<Vec<_>>>()?;
    Some(Claims { sub, scopes, exp, raw })
}
