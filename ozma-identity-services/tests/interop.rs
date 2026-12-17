// SPDX-License-Identifier: AGPL-3.0-only
//! Interop where formats are shared between the Python IdP, the core's
//! auth (C1 `ozma-controller-auth`) and this crate:
//!
//! * JWKS: Rust's document for the capture's key is byte-identical to
//!   Python's `IdentityProvider.jwks()` and has the C1 `kid`.
//! * Controller JWTs (Python `create_jwt`) verify in the core's verifier
//!   (the C1 copy) and authenticate `/auth/userinfo` through the edge;
//!   ID tokens the Rust IdP issues verify with Python's `IdentityKeyPair`
//!   against the Rust JWKS, and both `auth.verify_jwt` and the core's
//!   verifier refuse them as API credentials (no `scopes`).
//! * Session cookies: Python's `Set-Cookie` parses here to the same
//!   attributes Rust writes; Rust's parse in Python's `SimpleCookie`; the
//!   session IDs have the same shape. Sessions themselves are in memory on
//!   both sides and never shared (a cut loses them, as a restart does).
//! * External ID tokens signed by Python `cryptography` (RS256, ES256)
//!   verify in the Rust JOSE code; tampered ones do not.

mod support;

use std::io::Write;
use std::process::{Command, Stdio};

use ozma_capability::manifest::Method;
use ozma_identity_services::cookies::SetCookie;
use ozma_identity_services::handlers::AUTHORIZE;
use ozma_identity_services::jose::Jws;
use ozma_identity_services::pyhttp::{urlencode, Query};
use ozma_identity_services::util::{b64url, hex, pkce_s256, sha256};
use serde_json::{json, Value};
use support::*;

fn python(req: &Value) -> Value {
    let script = crate_dir().join("fixtures/verify_rust.py");
    let mut child = Command::new("python3")
        .arg(script)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .env("PYTHONDONTWRITEBYTECODE", "1")
        .spawn()
        .expect("python3");
    child.stdin.take().unwrap().write_all(req.to_string().as_bytes()).unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success(), "verify_rust.py: {}", String::from_utf8_lossy(&out.stderr));
    serde_json::from_slice(&out.stdout).unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn jwks_matches_python_and_core() {
    let h = Harness::scenario("http").await;
    let a = h.get("/auth/jwks", "", None, None).await;
    let io = interop();
    assert_eq!(a.text(), io["jwks_text"].as_str().unwrap());
    let pk = h.core.jwt_public();
    assert_eq!(a.json()["keys"][0]["kid"], hex(&sha256(&pk))[..16]);
    // A rotated key stays published after the current one.
    h.core.state.lock().unwrap().previous_jwt = Some(ed25519_dalek::SigningKey::from_bytes(&[5; 32]));
    let keys = h.get("/auth/jwks", "", None, None).await.json()["keys"].clone();
    assert_eq!(keys.as_array().unwrap().len(), 2);
    assert_eq!(keys[0], a.json()["keys"][0], "current key first");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn python_controller_jwt_in_core_verifier() {
    let io = interop();
    let pk: [u8; 32] = jwt_seed_public();
    // At the capture's time (the token lives 24 h).
    let at = io["controller_jwt_claims"]["iat"].as_f64().unwrap() + 1.0;
    let c = support::c1_jwt::verify(io["controller_jwt"].as_str().unwrap(), &pk, at).expect("the core accepts Python's JWT");
    assert_eq!(Value::Object(c.raw), io["controller_jwt_claims"]);
}

fn jwt_seed_public() -> [u8; 32] {
    ed25519_dalek::SigningKey::from_bytes(&jwt_seed()).verifying_key().to_bytes()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn rust_tokens_and_cookies_in_python() {
    let verifier = "v".repeat(43);
    let file = json!({
        "issuer_url": "https://ctrl.example.test", "session_ttl_seconds": 3600,
        "oidc_clients": [{"client_id": "rp", "redirect_uris": ["https://rp.example.test/cb"]}]
    });
    let h = Harness::new(Setup { idp_setting: Some(json!({"enabled": true})), idp_file: Some(file), origin: "https://ctrl.example.test".into(), ..Setup::default() }).await;
    let login = h.post_form("/auth/login", &urlencode([("username", "alice"), ("password", "correct horse+1")])).await;
    let cookie = login.raw_set_cookies()[0].clone();
    let sid = SetCookie::parse(&cookie).unwrap().value;
    let alice = h.core.user("alice");
    let ch = pkce_s256(&verifier);
    let q = urlencode([
        ("response_type", "code"), ("client_id", "rp"), ("redirect_uri", "https://rp.example.test/cb"), ("scope", "openid profile"),
        ("nonce", "abc"), ("code_challenge", ch.as_str()), ("code_challenge_method", "S256"),
    ]);
    let a = h.direct(AUTHORIZE, Method::Get, "/auth/authorize", &q, vec![], None, who_session(&alice.id, &sid)).await;
    let loc = a.header("location").unwrap().to_string();
    let code = Query::parse(loc.split_once('?').unwrap().1).get("code").unwrap().to_string();
    let t = h.post_form("/auth/token", &urlencode([("grant_type", "authorization_code"), ("code", code.as_str()), ("redirect_uri", "https://rp.example.test/cb"), ("client_id", "rp"), ("code_verifier", verifier.as_str())])).await;
    let id_token = t.json()["id_token"].as_str().unwrap().to_string();
    let logout = h.edge("POST", "/auth/logout", "", vec![("origin".into(), h.origin.clone())], None, None, Some(&sid)).await;
    let deletion = logout.raw_set_cookies()[0].clone();
    let jwks = h.get("/auth/jwks", "", None, None).await.json();
    let out = python(&json!({
        "controller_dir": crate_dir().join("../controller"),
        "jwks": jwks, "id_token": id_token, "set_cookies": [cookie, deletion], "session_ids": [sid],
    }));
    assert_eq!(out["signature_valid"], true, "Python verifies the core-signed ID token against the Rust JWKS");
    assert_eq!(out["header"]["alg"], "EdDSA");
    assert_eq!(out["claims"]["aud"], "rp");
    assert_eq!(out["claims"]["nonce"], "abc");
    assert_eq!(out["verify_jwt"], Value::Null, "auth.verify_jwt refuses an ID token as an API credential");
    assert_eq!(out["cookies"][0], json!({"name": "ozma_session", "value": SetCookie::parse(&login.raw_set_cookies()[0]).unwrap().value, "httponly": true, "secure": true, "samesite": "lax", "path": "/", "max-age": "3600", "domain": ""}));
    assert_eq!(out["cookies"][1]["max-age"], "0");
    assert_eq!(out["cookies"][1]["value"], "");
    assert_eq!(out["session_ids_like_token_urlsafe_32"], true);
}

#[test]
fn python_cookies_parse_like_rust_ones() {
    let io = interop();
    for (name, v) in io["set_cookies"].as_object().unwrap() {
        let py = SetCookie::parse(v.as_str().unwrap()).unwrap();
        let sid = io["sessions"][name].as_str().unwrap();
        assert_eq!(py.value, sid);
        assert_eq!(sid.len(), 43);
        let secure = py.has("secure");
        let rust = SetCookie::parse(&ozma_identity_services::cookies::session_cookie(sid, 3600, secure)).unwrap();
        assert_eq!(py, rust, "{name}: identical cookie");
        assert_eq!(ozma_identity_services::cookies::cookie_value(&format!("a=b; ozma_session={sid}"), "ozma_session"), Some(sid));
    }
}

#[test]
fn external_tokens_signed_by_python_cryptography() {
    let io = interop();
    let ext = &io["external"];
    for alg in ["RS256", "ES256"] {
        let tok = ext["tokens"][alg].as_str().unwrap();
        let j = Jws::parse(tok).unwrap();
        assert!(j.verify(&ext["jwks"]), "{alg} verifies");
        assert_eq!(Value::Object(j.claims.clone()), ext["claims"]);
        // Tampered claims or a key of the other type do not.
        let mut parts: Vec<String> = tok.split('.').map(str::to_string).collect();
        let mut c = ext["claims"].clone();
        c["sub"] = json!("other");
        parts[1] = b64url(c.to_string().as_bytes());
        assert!(!Jws::parse(&parts.join(".")).unwrap().verify(&ext["jwks"]), "{alg} tampered");
        let other = if alg == "RS256" { "ec-1" } else { "rsa-1" };
        let k = ext["jwks"]["keys"].as_array().unwrap().iter().find(|k| k["kid"] == other).unwrap();
        assert!(!j.verify_with(k), "{alg} with a {other} key");
    }
    // The federation claim checks on the Python-signed claims.
    let p = ozma_identity_services::config::SocialProvider::from_value(&json!({"type": "oidc", "client_id": "cid", "issuer": "https://idp.example.test"})).unwrap();
    let j = Jws::parse(ext["tokens"]["RS256"].as_str().unwrap()).unwrap();
    let id = ozma_identity_services::federation::verify_claims(&j.claims, &p, Some("n-1"), now()).unwrap();
    assert_eq!(id.subject, "ext-1");
    assert_eq!(id.verified_email.as_deref(), Some("a@example.test"));
}
