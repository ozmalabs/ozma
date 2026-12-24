// SPDX-License-Identifier: AGPL-3.0-only
//! Controller JWTs: Ed25519 (`EdDSA`), byte-compatible with `controller/auth.py`.
//!
//! Header `{"alg":"EdDSA","typ":"JWT"}`; claims `sub`, `scopes`, `iat`,
//! `exp` and optionally `aud`, `iss`, in that order, compact JSON,
//! unpadded base64url ([`create`], Python's layout). Tokens the core issues
//! ([`create_core`]) add `"kid"` to the header and a random `jti` claim
//! last, for key rotation and revocation (C4); `auth.verify_jwt` ignores
//! both. The JWKS `kid` is the first 16 hex digits of SHA-256 over the
//! public key (`idp.IdentityProvider.jwks`). Signing goes through the key
//! store's [`JwtKeyRing`]; this module never holds the private key.
//!
//! Verification follows `verify_jwt`: three segments, `alg == "EdDSA"`, a
//! valid signature, `exp` not in the past, `sub` and `scopes` present, and
//! `aud`/`iss` when expected. Tokens designating the media content audience
//! are accepted only by a verifier explicitly expecting that exact audience,
//! never by a generic bearer verifier. It is stricter in two places that only
//! affect malformed tokens: base64url must be clean (padding allowed), and
//! `sub` must be a string and `scopes` a list of strings. [`verify_ring`]
//! checks the key the header's `kid` names, or every published key for a
//! token without one.

use base64::engine::general_purpose::{STANDARD as B64, URL_SAFE_NO_PAD};
use base64::Engine;
use ozma_controller_keystore::JwtKeyRing;
use ozma_crypto::keys::IdentityKeyPair;
use serde_json::{json, Map, Value};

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

/// Audience of short-lived media content tickets. Only a verifier explicitly
/// expecting this exact audience (the content endpoint) may accept a token
/// that designates it; generic bearer authentication must refuse it.
pub const MEDIA_CONTENT_AUDIENCE: &str = "ozma-media-content";

fn has_audience(raw: &Map<String, Value>, want: &str) -> bool {
    match raw.get("aud") {
        Some(Value::Array(a)) => a.iter().any(|x| x.as_str() == Some(want)),
        Some(Value::String(a)) => a == want,
        _ => false,
    }
}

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

/// The base64url claims segment of `create_jwt`, with `jti` last when given.
pub fn payload(scopes: &[&str], expiry_seconds: i64, subject: &str, audience: Option<&str>, issuer: Option<&str>, now: i64, jti: Option<&str>) -> String {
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
    if let Some(j) = jti {
        claims.push(("jti".into(), J::str(j)));
    }
    b64url(compact(&J::Obj(claims)).expect("finite").as_bytes())
}

/// `create_jwt`: Python's header and claims.
pub fn create(
    ring: &JwtKeyRing,
    scopes: &[&str],
    expiry_seconds: i64,
    subject: &str,
    audience: Option<&str>,
    issuer: Option<&str>,
    now: i64,
) -> String {
    ring.sign_token(&payload(scopes, expiry_seconds, subject, audience, issuer, now, None), false)
        .expect("the payload is a JSON object")
}

/// A core-issued token: `kid` in the header and a random `jti`.
pub fn create_core(ring: &JwtKeyRing, scopes: &[&str], expiry_seconds: i64, subject: &str, now: i64) -> String {
    let mut raw = [0u8; 16];
    getrandom::getrandom(&mut raw).expect("OS randomness");
    let jti = b64url(&raw);
    ring.sign_token(&payload(scopes, expiry_seconds, subject, None, None, now, Some(&jti)), true)
        .expect("the payload is a JSON object")
}

/// The header's `kid`, if any (unverified; only selects the key).
pub fn header_kid(token: &str) -> Option<String> {
    let header: Value = serde_json::from_slice(&b64url_decode(token.split('.').next()?)?).ok()?;
    header.get("kid")?.as_str().map(str::to_string)
}

/// `verify_jwt` against the ring's published keys.
pub fn verify_ring(token: &str, ring: &JwtKeyRing, expected_audience: Option<&str>, expected_issuer: Option<&str>, now: f64) -> Option<Claims> {
    let kid = header_kid(token);
    ring.verification_keys(kid.as_deref(), now as i64)
        .iter()
        .find_map(|k| verify(token, k, expected_audience, expected_issuer, now))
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
    // A media-content ticket is scoped to its content verifier even when its
    // `aud` is a list: a generic bearer verifier (no expected audience) or one
    // expecting a different audience must never accept it.
    if has_audience(&raw, MEDIA_CONTENT_AUDIENCE) && expected_audience != Some(MEDIA_CONTENT_AUDIENCE) {
        return None;
    }
    if let Some(want) = expected_audience {
        if !has_audience(&raw, want) {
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
pub use ozma_controller_keystore::jwt_ring::kid;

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

    fn fixture() -> (Value, JwtKeyRing, tempfile::TempDir) {
        let base = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/python");
        let dir = tempfile::tempdir().unwrap();
        for f in ["controller-jwt.key", "controller-master.key"] {
            let dst = dir.path().join(f);
            std::fs::copy(base.join("state").join(f), &dst).unwrap();
            std::fs::set_permissions(&dst, std::fs::Permissions::from_mode(0o600)).unwrap();
        }
        let ring = JwtKeyRing::open(&ozma_controller_keystore::KeyPaths::in_dir(dir.path())).unwrap();
        let v: Value = serde_json::from_str(&std::fs::read_to_string(base.join("jwt.json")).unwrap()).unwrap();
        (v, ring, dir)
    }

    #[test]
    fn python_issued_tokens_verify() {
        let (fx, key, _d) = fixture();
        let pk = key.current_public_key();
        let now = now_secs();
        let t = |n: &str| fx["tokens"][n].as_str().unwrap().to_string();
        let admin = verify(&t("legacy_admin"), &pk, None, None, now).unwrap();
        assert_eq!(admin.sub, "admin");
        assert_eq!(admin.scopes, ["read", "write", "admin"]);
        let owner = verify(&t("owner_user"), &pk, None, None, now).unwrap();
        assert_eq!(owner.sub, fx["subject_user"].as_str().unwrap());
        assert!(verify(&t("expired"), &pk, None, None, now).is_none());
        assert!(verify(&t("with_aud_iss"), &pk, None, None, now).is_some(), "non-media audience stays bearer-compatible");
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
        let (fx, key, _d) = fixture();
        let pk = key.current_public_key();
        let tok = create(&key, &["read", "write"], 86400, "u-1", None, None, 1_700_000_000);
        let payload = String::from_utf8(b64url_decode(tok.split('.').nth(1).unwrap()).unwrap()).unwrap();
        assert_eq!(payload, r#"{"sub":"u-1","scopes":["read","write"],"iat":1700000000,"exp":1700086400}"#);
        assert_eq!(tok.split('.').next().unwrap(), b64url(br#"{"alg":"EdDSA","typ":"JWT"}"#));
        assert!(verify(&tok, &pk, None, None, 1_700_000_001.0).is_some());
        assert!(verify(&tok, &pk, None, None, 1_700_086_401.0).is_none());
        assert_eq!(jwks(&pk), fx["jwks"]);
        assert_eq!(key.jwks(0), fx["jwks"], "the ring publishes the same JWKS before any rotation");
        assert_eq!(kid(&pk), fx["kid"].as_str().unwrap());
    }

    #[test]
    fn core_tokens_carry_kid_and_jti_and_survive_rotation() {
        let (fx, ring, _d) = fixture();
        let now = now_secs() as i64;
        let tok = create_core(&ring, &["read"], 600, "u-1", now);
        assert_eq!(header_kid(&tok).as_deref(), Some(fx["kid"].as_str().unwrap()));
        let c = verify_ring(&tok, &ring, None, None, now as f64).unwrap();
        assert!(c.raw.contains_key("jti"));
        let payload = String::from_utf8(b64url_decode(tok.split('.').nth(1).unwrap()).unwrap()).unwrap();
        assert!(payload.starts_with(r#"{"sub":"u-1","scopes":["read"],"iat":"#) && payload.contains(r#","jti":""#), "{payload}");
        let python = fx["tokens"]["owner_user"].as_str().unwrap();
        ring.rotate(now).unwrap();
        assert!(verify_ring(&tok, &ring, None, None, now as f64).is_some(), "old kid still published");
        assert!(verify_ring(python, &ring, None, None, now as f64).is_some(), "kid-less tokens try every key");
        let new = create_core(&ring, &["read"], 600, "u-1", now);
        assert_ne!(header_kid(&new), header_kid(&tok));
        assert!(verify_ring(&new, &ring, None, None, now as f64).is_some());
        // A token naming an unknown kid is not tried against other keys.
        let mut parts: Vec<String> = new.split('.').map(str::to_string).collect();
        parts[0] = b64url(br#"{"alg":"EdDSA","typ":"JWT","kid":"0000000000000000"}"#);
        assert!(verify_ring(&parts.join("."), &ring, None, None, now as f64).is_none());
    }

    #[test]
    fn media_content_audience_requires_explicit_exact_verifier() {
        let (_, ring, _d) = fixture();
        let pk = ring.current_public_key();
        let now = now_secs();
        let now_i = now as i64;
        let sign_aud = |aud: Value| {
            let payload = json!({
                "sub": "viewer",
                "scopes": ["read"],
                "iat": now_i,
                "exp": now_i + 600,
                "aud": aud,
            });
            ring.sign_token(&b64url(payload.to_string().as_bytes()), false).unwrap()
        };
        let media = MEDIA_CONTENT_AUDIENCE;
        for aud in [
            json!(media),
            json!([media]),
            json!(["other", media]),
        ] {
            let tok = sign_aud(aud.clone());
            assert!(verify(&tok, &pk, None, None, now).is_none(), "generic verify accepted aud {aud}");
            assert!(verify(&tok, &pk, Some("other"), None, now).is_none(), "other verifier accepted aud {aud}");
            assert!(verify_ring(&tok, &ring, None, None, now).is_none(), "generic ring accepted aud {aud}");
            assert!(verify_ring(&tok, &ring, Some("other"), None, now).is_none(), "other ring accepted aud {aud}");
            assert!(verify_ring(&tok, &ring, Some(media), None, now).is_some(), "content verifier refused aud {aud}");
        }
        for aud in [json!("ozma-test"), json!(["other", "ozma-test"])] {
            let tok = sign_aud(aud.clone());
            assert!(verify_ring(&tok, &ring, None, None, now).is_some(), "non-media aud {aud} was refused");
            assert!(verify_ring(&tok, &ring, Some("ozma-test"), None, now).is_some(), "non-media exact aud {aud} was refused");
            assert!(verify_ring(&tok, &ring, Some("unrelated"), None, now).is_none(), "wrong aud {aud} was accepted");
        }
    }

    #[test]
    fn malformed_tokens() {
        let (_, key, _d) = fixture();
        let pk = key.current_public_key();
        for t in ["", "a.b", "a.b.c.d", "not-a-jwt", "e30.e30.e30"] {
            assert!(verify(t, &pk, None, None, 0.0).is_none(), "{t}");
        }
    }
}
