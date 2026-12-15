// SPDX-License-Identifier: AGPL-3.0-only
//! JWS/JWK for the IdP: the JWKS document (`IdentityProvider.jwks`,
//! byte-compatible with Python and the core's `ozma-controller-auth::jwt`)
//! and verification of ID tokens from external providers (federation).
//!
//! Verification only; nothing here signs. Accepted algorithms: `RS256`
//! (RSA keys of 2048 to 8192 bits), `ES256` (P-256) and `EdDSA` (Ed25519),
//! each only with a key of the matching type. `none` and the `HS*` family
//! are refused, so a provider's public key can never be used as an HMAC
//! secret.

use serde_json::{json, Map, Value};

use crate::util::{b64url, b64url_decode, hex, sha256};

/// JWKS `kid`: the first 16 hex digits of SHA-256 over the public key.
pub fn kid(public_key: &[u8]) -> String {
    hex(&sha256(public_key))[..16].to_string()
}

/// `IdentityProvider.jwks()` for the controller's JWT keys (current first).
pub fn jwks(keys: &[[u8; 32]]) -> Value {
    Value::Array(keys.iter().map(|k| json!({"kty": "OKP", "crv": "Ed25519", "use": "sig", "kid": kid(k), "x": b64url(k)})).collect())
}

/// A parsed compact JWS.
#[derive(Debug, Clone)]
pub struct Jws {
    pub header: Map<String, Value>,
    pub claims: Map<String, Value>,
    pub signing_input: String,
    pub signature: Vec<u8>,
}

impl Jws {
    pub fn parse(token: &str) -> Option<Jws> {
        let mut parts = token.split('.');
        let (h, p, s) = (parts.next()?, parts.next()?, parts.next()?);
        if parts.next().is_some() {
            return None;
        }
        let header: Value = serde_json::from_slice(&b64url_decode(h)?).ok()?;
        let claims: Value = serde_json::from_slice(&b64url_decode(p)?).ok()?;
        Some(Jws {
            header: header.as_object()?.clone(),
            claims: claims.as_object()?.clone(),
            signing_input: format!("{h}.{p}"),
            signature: b64url_decode(s)?,
        })
    }

    pub fn alg(&self) -> &str {
        self.header.get("alg").and_then(Value::as_str).unwrap_or("")
    }

    pub fn kid(&self) -> Option<&str> {
        self.header.get("kid").and_then(Value::as_str)
    }

    /// Verify against one JWK.
    pub fn verify_with(&self, jwk: &Value) -> bool {
        let field = |k: &str| jwk.get(k).and_then(Value::as_str).and_then(b64url_decode);
        let kty = jwk.get("kty").and_then(Value::as_str).unwrap_or("");
        if let Some(a) = jwk.get("alg").and_then(Value::as_str) {
            if a != self.alg() {
                return false;
            }
        }
        if jwk.get("use").and_then(Value::as_str).is_some_and(|u| u != "sig") {
            return false;
        }
        let msg = self.signing_input.as_bytes();
        match (self.alg(), kty) {
            ("RS256", "RSA") => {
                let (Some(n), Some(e)) = (field("n"), field("e")) else { return false };
                let key = ring::signature::RsaPublicKeyComponents { n: &n, e: &e };
                key.verify(&ring::signature::RSA_PKCS1_2048_8192_SHA256, msg, &self.signature).is_ok()
            }
            ("ES256", "EC") => {
                if jwk.get("crv").and_then(Value::as_str) != Some("P-256") {
                    return false;
                }
                let (Some(x), Some(y)) = (field("x"), field("y")) else { return false };
                if x.len() != 32 || y.len() != 32 {
                    return false;
                }
                let mut point = vec![4u8];
                point.extend_from_slice(&x);
                point.extend_from_slice(&y);
                ring::signature::UnparsedPublicKey::new(&ring::signature::ECDSA_P256_SHA256_FIXED, point).verify(msg, &self.signature).is_ok()
            }
            ("EdDSA", "OKP") => {
                if jwk.get("crv").and_then(Value::as_str) != Some("Ed25519") {
                    return false;
                }
                let Some(x) = field("x").and_then(|x| <[u8; 32]>::try_from(x).ok()) else { return false };
                let Ok(sig) = <[u8; 64]>::try_from(self.signature.as_slice()) else { return false };
                ed25519_dalek::VerifyingKey::from_bytes(&x)
                    .map(|k| k.verify_strict(msg, &ed25519_dalek::Signature::from_bytes(&sig)).is_ok())
                    .unwrap_or(false)
            }
            _ => false,
        }
    }

    /// Verify against a JWKS: the key the header's `kid` names, or with no
    /// `kid` every key.
    pub fn verify(&self, jwks: &Value) -> bool {
        let keys = jwks.get("keys").and_then(Value::as_array).cloned().unwrap_or_default();
        let kid = self.kid();
        keys.iter().filter(|k| kid.is_none() || k.get("kid").and_then(Value::as_str) == kid).any(|k| self.verify_with(k))
    }
}

/// `aud` names `client_id` (a string or a list containing it).
pub fn audience_ok(claims: &Map<String, Value>, client_id: &str) -> bool {
    match claims.get("aud") {
        Some(Value::String(a)) => a == client_id,
        Some(Value::Array(a)) => {
            a.iter().any(|x| x.as_str() == Some(client_id))
                // OIDC Core 3.1.3.7: several audiences need azp = client.
                && (a.len() == 1 || claims.get("azp").and_then(Value::as_str) == Some(client_id))
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refuses_none_and_hmac() {
        let h = b64url(br#"{"alg":"HS256"}"#);
        let p = b64url(br#"{"sub":"x"}"#);
        let t = Jws::parse(&format!("{h}.{p}.{}", b64url(b"sig"))).unwrap();
        assert!(!t.verify(&json!({"keys": [{"kty": "oct", "k": b64url(b"secret")}]})));
        let h = b64url(br#"{"alg":"none"}"#);
        let t = Jws::parse(&format!("{h}.{p}.")).unwrap();
        assert!(!t.verify(&json!({"keys": [{"kty": "OKP", "crv": "Ed25519", "x": b64url(&[0u8; 32])}]})));
        assert!(Jws::parse("a.b").is_none());
    }

    #[test]
    fn audience() {
        let c = |v: Value| v.as_object().unwrap().clone();
        assert!(audience_ok(&c(json!({"aud": "a"})), "a"));
        assert!(audience_ok(&c(json!({"aud": ["a"]})), "a"));
        assert!(!audience_ok(&c(json!({"aud": ["a", "b"]})), "a"));
        assert!(audience_ok(&c(json!({"aud": ["a", "b"], "azp": "a"})), "a"));
        assert!(!audience_ok(&c(json!({"aud": "b"})), "a"));
        assert!(!audience_ok(&c(json!({})), "a"));
    }
}
