// SPDX-License-Identifier: AGPL-3.0-only
//! Controller JWTs: Ed25519 (`EdDSA`), byte-compatible with `controller/auth.py`.
//!
//! Header `{"alg":"EdDSA","typ":"JWT"}`; claims `sub`, `scopes`, `iat`,
//! `exp` and optionally `aud`, `iss`, in that order, compact JSON,
//! unpadded base64url. The header carries no `kid` (Python never wrote one);
//! the JWKS `kid` is the first 16 hex digits of SHA-256 over the public key
//! (`idp.IdentityProvider.jwks`).
//!
//! Verification follows `verify_jwt`: three segments, `alg == "EdDSA"`, a
//! valid signature, `exp` not in the past, `sub` and `scopes` present, and
//! `aud`/`iss` when expected. It is stricter in two places that only affect
//! malformed tokens: base64url must be clean (padding allowed), and `sub`
//! must be a string and `scopes` a list of strings.

use base64::engine::general_purpose::{STANDARD as B64, URL_SAFE_NO_PAD};
use base64::Engine;
use ozma_crypto::keys::IdentityKeyPair;
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};

use crate::pyjson::{compact, J};

/// Verified claims.
#[derive(Debug, Clone, PartialEq)]
pub struct Claims {
    pub sub: String,
    pub scopes: Vec<String>,
    pub iat: Option<f64>,
    pub exp: f64,
    /// The whole payload as decoded.
    pub raw: Map<String, Value>,
}

/// Subject of the legacy password-only admin token.
pub const LEGACY_ADMIN_SUBJECT: &str = "admin";

pub fn b64url(data: &[u8]) -> String {
    URL_SAFE_NO_PAD.encode(data)
}

fn b64url_decode(s: &str) -> Option<Vec<u8>> {
    let trimmed = s.trim_end_matches('=');
    if s.len() - trimmed.len() > 2 {
        return None;
    }
    URL_SAFE_NO_PAD.decode(trimmed).ok()
}

/// `create_jwt`.
pub fn create(
    key: &IdentityKeyPair,
    scopes: &[&str],
    expiry_seconds: i64,
    subject: &str,
    audience: Option<&str>,
    issuer: Option<&str>,
    now: i64,
) -> String {
    let header = J::obj([("alg", J::str("EdDSA")), ("typ", J::str("JWT"))]);
    let mut claims = vec![
        ("sub".to_string(), J::str(subject)),
        ("scopes".to_string(), J::Arr(scopes.iter().map(|s| J::str(*s)).collect())),
        ("iat".to_string(), J::Int(now as i128)),
        ("exp".to_string(), J::Int((now + expiry_seconds) as i128)),
    ];
    if let Some(a) = audience {
        claims.push(("aud".into(), J::str(a)));
    }
    if let Some(i) = issuer {
        claims.push(("iss".into(), J::str(i)));
    }
    let h = b64url(compact(&header).expect("finite").as_bytes());
    let p = b64url(compact(&J::Obj(claims)).expect("finite").as_bytes());
    let signing_input = format!("{h}.{p}");
    let sig = key.sign(signing_input.as_bytes());
    format!("{signing_input}.{}", b64url(&sig))
}

/// `verify_jwt` at time `now` (seconds since the epoch).
pub fn verify(
    token: &str,
    public_key: &[u8; 32],
    expected_audience: Option<&str>,
    expected_issuer: Option<&str>,
    now: f64,
) -> Option<Claims> {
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
    if !IdentityKeyPair::verify(format!("{h}.{p}").as_bytes(), &sig, public_key) {
        return None;
    }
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
    let scopes = raw
        .get("scopes")?
        .as_array()?
        .iter()
        .map(|v| v.as_str().map(str::to_string))
        .collect::<Option<Vec<_>>>()?;
    if let Some(want) = expected_audience {
        let ok = match raw.get("aud") {
            Some(Value::Array(a)) => a.iter().any(|x| x.as_str() == Some(want)),
            Some(Value::String(a)) => a == want,
            _ => false,
        };
        if !ok {
            return None;
        }
    }
    if let Some(want) = expected_issuer {
        if raw.get("iss").and_then(Value::as_str) != Some(want) {
            return None;
        }
    }
    Some(Claims {
        sub,
        scopes,
        iat: raw.get("iat").and_then(Value::as_f64),
        exp,
        raw,
    })
}

/// JWKS `kid`: the first 16 hex digits of SHA-256(public key).
pub fn kid(public_key: &[u8; 32]) -> String {
    crate::keyfile::hex(&Sha256::digest(public_key))[..16].to_string()
}

/// `IdentityProvider.jwks()`. Python pads `x` with `rstrip("=")`, i.e. none.
pub fn jwks(public_key: &[u8; 32]) -> Value {
    json!({"keys": [{"kty": "OKP", "crv": "Ed25519", "use": "sig", "kid": kid(public_key), "x": b64url(public_key)}]})
}

/// Standard base64 of a public key (for `identity.public_keys`).
pub fn public_key_b64(public_key: &[u8; 32]) -> String {
    B64.encode(public_key)
}

pub fn now_secs() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;
    use std::path::PathBuf;

    fn fixture() -> (Value, IdentityKeyPair) {
        let base = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/python");
        let dir = tempfile::tempdir().unwrap();
        for f in ["controller-jwt.key", "controller-master.key"] {
            let dst = dir.path().join(f);
            std::fs::copy(base.join("state").join(f), &dst).unwrap();
            std::fs::set_permissions(&dst, std::fs::Permissions::from_mode(0o600)).unwrap();
        }
        let (key, _) = crate::keyfile::load_jwt_keypair(&crate::keyfile::KeyPaths::in_dir(dir.path())).unwrap();
        let v: Value = serde_json::from_str(&std::fs::read_to_string(base.join("jwt.json")).unwrap()).unwrap();
        (v, key)
    }

    #[test]
    fn python_issued_tokens_verify() {
        let (fx, key) = fixture();
        let pk = key.public_key();
        let now = now_secs();
        let t = |n: &str| fx["tokens"][n].as_str().unwrap().to_string();
        let admin = verify(&t("legacy_admin"), &pk, None, None, now).unwrap();
        assert_eq!(admin.sub, "admin");
        assert_eq!(admin.scopes, ["read", "write", "admin"]);
        let owner = verify(&t("owner_user"), &pk, None, None, now).unwrap();
        assert_eq!(owner.sub, fx["subject_user"].as_str().unwrap());
        assert!(verify(&t("expired"), &pk, None, None, now).is_none());
        assert!(verify(&t("with_aud_iss"), &pk, Some("ozma-test"), Some("https://ctrl.example"), now).is_some());
        assert!(verify(&t("with_aud_iss"), &pk, Some("other"), None, now).is_none());
        // Tampered payload and wrong key.
        let tok = t("guest_user");
        let mut parts: Vec<&str> = tok.split('.').collect();
        let forged = b64url(br#"{"sub":"x","scopes":["admin"],"iat":0,"exp":99999999999}"#);
        parts[1] = &forged;
        assert!(verify(&parts.join("."), &pk, None, None, now).is_none());
        assert!(verify(&tok, &[7u8; 32], None, None, now).is_none());
    }

    #[test]
    fn rust_tokens_have_python_layout_and_jwks_matches() {
        let (fx, key) = fixture();
        let pk = key.public_key();
        let tok = create(&key, &["read", "write"], 86400, "u-1", None, None, 1_700_000_000);
        let payload = String::from_utf8(b64url_decode(tok.split('.').nth(1).unwrap()).unwrap()).unwrap();
        assert_eq!(payload, r#"{"sub":"u-1","scopes":["read","write"],"iat":1700000000,"exp":1700086400}"#);
        assert_eq!(tok.split('.').next().unwrap(), b64url(br#"{"alg":"EdDSA","typ":"JWT"}"#));
        assert!(verify(&tok, &pk, None, None, 1_700_000_001.0).is_some());
        assert!(verify(&tok, &pk, None, None, 1_700_086_401.0).is_none());
        assert_eq!(jwks(&pk), fx["jwks"]);
        assert_eq!(kid(&pk), fx["kid"].as_str().unwrap());
    }

    #[test]
    fn malformed_tokens() {
        let (_, key) = fixture();
        let pk = key.public_key();
        for t in ["", "a.b", "a.b.c.d", "not-a-jwt", "e30.e30.e30"] {
            assert!(verify(t, &pk, None, None, 0.0).is_none(), "{t}");
        }
    }
}
