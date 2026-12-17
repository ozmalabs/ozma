// SPDX-License-Identifier: AGPL-3.0-only
//! OIDC conformance-style tests of the authorization-code flow (opt in by
//! `oidc_clients`): code flow, PKCE, nonce, state, redirect URI validation,
//! token audience, code replay and expiry, client authentication, and the
//! ID token as the core signs it. `GET /auth/authorize` is dispatched
//! directly with a browser-session caller (the route is proposed,
//! IDS-AUTHORIZE); `/auth/token`, `/auth/jwks` and `/auth/userinfo` go
//! through the host.

mod support;

use base64::Engine;
use ozma_capability::manifest::Method;
use ozma_identity_services::handlers::{Who, AUTHORIZE, USERINFO};
use ozma_identity_services::jose::Jws;
use ozma_identity_services::pyhttp::{urlencode, Query};
use ozma_identity_services::util::{hex, pkce_s256, sha256, B64};
use serde_json::{json, Value};
use support::*;

const ISSUER: &str = "https://ctrl.example.test";
const SPA_CB: &str = "https://rp.example.test/cb";
const SVC_CB: &str = "https://svc.example.test/cb?tenant=1";
const VERIFIER: &str = "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk";

fn idp_file(code_ttl: i64) -> Value {
    json!({
        "issuer_url": ISSUER,
        "session_ttl_seconds": 3600,
        "code_ttl_seconds": code_ttl,
        "oidc_clients": [
            {"client_id": "spa", "redirect_uris": [SPA_CB]},
            {"client_id": "svc", "redirect_uris": [SVC_CB], "client_secret_sha256": hex(&sha256(b"svc-secret"))}
        ]
    })
}

async fn harness(code_ttl: i64) -> Harness {
    Harness::new(Setup { idp_setting: Some(json!({"enabled": true})), idp_file: Some(idp_file(code_ttl)), origin: ISSUER.into(), ..Setup::default() }).await
}

struct Signed {
    sid: String,
    who: Who,
    user_id: String,
}

async fn sign_in(h: &Harness, username: &str, password: &str) -> Signed {
    let sid = h.login(username, password).await;
    let user_id = h.core.user(username).id;
    Signed { who: who_session(&user_id, &sid), sid, user_id }
}

async fn authorize(h: &Harness, who: Who, pairs: &[(&str, &str)]) -> Answer {
    h.direct(AUTHORIZE, Method::Get, "/auth/authorize", &urlencode(pairs.iter().copied()), vec![], None, who).await
}

fn spa_request<'a>(state: &'a str, nonce: &'a str, challenge: &'a str) -> Vec<(&'a str, &'a str)> {
    vec![
        ("response_type", "code"),
        ("client_id", "spa"),
        ("redirect_uri", SPA_CB),
        ("scope", "openid profile email"),
        ("state", state),
        ("nonce", nonce),
        ("code_challenge", challenge),
        ("code_challenge_method", "S256"),
    ]
}

fn query_of(location: &str) -> Query {
    Query::parse(location.split_once('?').map(|x| x.1).unwrap_or(""))
}

async fn token(h: &Harness, pairs: &[(&str, &str)]) -> Answer {
    h.post_form("/auth/token", &urlencode(pairs.iter().copied())).await
}

async fn code_for(h: &Harness, s: &Signed, state: &str, nonce: &str) -> String {
    let ch = pkce_s256(VERIFIER);
    let a = authorize(h, s.who.clone(), &spa_request(state, nonce, &ch)).await;
    assert_eq!(a.status, 302, "{}", a.text());
    query_of(a.header("location").unwrap()).get("code").unwrap().to_string()
}

async fn redeem_spa(h: &Harness, code: &str) -> Answer {
    token(h, &[("grant_type", "authorization_code"), ("code", code), ("redirect_uri", SPA_CB), ("client_id", "spa"), ("code_verifier", VERIFIER)]).await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn code_flow_with_pkce_nonce_and_state() {
    let h = harness(60).await;
    let s = sign_in(&h, "alice", "correct horse+1").await;
    // Discovery advertises the flow it implements.
    let d = h.get("/.well-known/openid-configuration", "", None, None).await.json();
    assert_eq!(d["authorization_endpoint"], format!("{ISSUER}/auth/authorize"));
    assert_eq!(d["code_challenge_methods_supported"], json!(["S256"]));
    // A state with reserved characters comes back verbatim.
    let state = "s t&a=1/é";
    let ch = pkce_s256(VERIFIER);
    let a = authorize(&h, s.who.clone(), &spa_request(state, "n-0S6_WzA2Mj", &ch)).await;
    assert_eq!(a.status, 302);
    let loc = a.header("location").unwrap();
    assert!(loc.starts_with(&format!("{SPA_CB}?code=")), "{loc}");
    let q = query_of(loc);
    assert_eq!(q.get("state"), Some(state));
    assert_eq!(q.get("iss"), Some(ISSUER));
    let code = q.get("code").unwrap().to_string();
    let t = redeem_spa(&h, &code).await;
    assert_eq!(t.status, 200, "{}", t.text());
    assert_eq!(t.header("cache-control"), Some("no-store"));
    assert_eq!(t.header("pragma"), Some("no-cache"));
    let body = t.json();
    assert_eq!(body["token_type"], "Bearer");
    assert_eq!(body["scope"], "openid profile email");
    // The ID token: signed by the core's current JWT key, as JWKS lists it.
    let jwks = h.get("/auth/jwks", "", None, None).await.json();
    let idt = Jws::parse(body["id_token"].as_str().unwrap()).unwrap();
    assert!(idt.verify(&jwks), "ID token verifies against /auth/jwks");
    assert_eq!(idt.header.get("alg"), Some(&json!("EdDSA")));
    assert_eq!(idt.kid(), jwks["keys"][0]["kid"].as_str());
    let c = &idt.claims;
    assert_eq!(c["iss"], ISSUER);
    assert_eq!(c["aud"], "spa", "audience is the client");
    assert_eq!(c["sub"], s.user_id.as_str());
    assert_eq!(c["nonce"], "n-0S6_WzA2Mj");
    assert_eq!(c["preferred_username"], "alice");
    assert_eq!(c["email"], "alice@example.test");
    assert!(c["exp"].as_i64().unwrap() - c["iat"].as_i64().unwrap() <= 300);
    assert!(!c.contains_key("scopes"), "an ID token is never a controller API credential");
    assert!(!c.contains_key("auth_time"), "session creation time is not authenticated-at evidence");
    // The core's own verifier refuses it as an API credential.
    assert!(support::c1_jwt::verify(body["id_token"].as_str().unwrap(), &h.core.jwt_public(), now()).is_none());
    // With a browser-session principal forwarded by the edge, the capability
    // resolves the profile through core `users.get`. Session validation itself
    // belongs to the edge and is covered by the edge's session-store tests.
    let browser = h.direct(
        USERINFO,
        Method::Get,
        "/auth/userinfo",
        "",
        vec![],
        None,
        who_session(&s.user_id, &s.sid),
    ).await;
    assert_eq!(browser.status, 200, "{}", browser.text());
    assert_eq!(browser.json(), json!({"sub": s.user_id, "preferred_username": "alice", "name": "Alice Example", "email": "alice@example.test"}));
    assert_eq!(h.core.calls("users.get").last().unwrap()["user"], json!({"mesh": MESH, "id": s.user_id}));
    // The access token reads userinfo (when the header reaches the capability).
    let at = body["access_token"].as_str().unwrap();
    let u = h.direct(USERINFO, Method::Get, "/auth/userinfo", "", vec![("authorization".into(), format!("Bearer {at}"))], None, Who::default()).await;
    assert_eq!(u.status, 200);
    assert_eq!(u.json(), json!({"sub": s.user_id, "preferred_username": "alice", "name": "Alice Example", "email": "alice@example.test"}));
    // Without either credential the edge refuses the request.
    let e = h.get("/auth/userinfo", "", None, None).await;
    assert_eq!(e.status, 401);
    // The core signed through the proposed domain, with a handle it closed.
    let signs = h.core.calls("identity.sign");
    assert_eq!(signs.len(), 1);
    assert_eq!(signs[0]["domain"], "oidc-id-token-v1");
    assert!(h.core.state.lock().unwrap().handles.is_empty(), "every handle closed");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn nonce_is_optional_and_scopes_limit_claims() {
    let h = harness(60).await;
    let s = sign_in(&h, "bob", "bob-pw").await;
    let ch = pkce_s256(VERIFIER);
    let mut req = spa_request("x", "", &ch);
    req.retain(|(k, _)| *k != "nonce");
    req[3].1 = "openid offline_access";
    let a = authorize(&h, s.who.clone(), &req).await;
    let code = query_of(a.header("location").unwrap()).get("code").unwrap().to_string();
    let t = redeem_spa(&h, &code).await.json();
    assert_eq!(t["scope"], "openid", "unsupported scopes are dropped");
    let c = Jws::parse(t["id_token"].as_str().unwrap()).unwrap().claims;
    assert!(!c.contains_key("nonce") && !c.contains_key("preferred_username") && !c.contains_key("email"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn pkce_is_enforced() {
    let h = harness(60).await;
    let s = sign_in(&h, "alice", "correct horse+1").await;
    // Wrong verifier, missing verifier.
    for verifier in [Some("x".repeat(43)), None] {
        let code = code_for(&h, &s, "st", "n").await;
        let mut f = vec![("grant_type", "authorization_code"), ("code", code.as_str()), ("redirect_uri", SPA_CB), ("client_id", "spa")];
        if let Some(v) = &verifier {
            f.push(("code_verifier", v));
        }
        let t = token(&h, &f).await;
        assert_eq!((t.status, t.json()["error"].clone()), (400, json!("invalid_grant")), "{verifier:?}");
    }
    // A public client must send a challenge, S256 only.
    let mut req = spa_request("st", "n", "");
    req.retain(|(k, _)| !k.starts_with("code_challenge"));
    let a = authorize(&h, s.who.clone(), &req).await;
    assert_eq!(query_of(a.header("location").unwrap()).get("error"), Some("invalid_request"));
    let ch = pkce_s256(VERIFIER);
    let mut plain = spa_request("st", "n", &ch);
    plain[7].1 = "plain";
    let a = authorize(&h, s.who.clone(), &plain).await;
    assert_eq!(query_of(a.header("location").unwrap()).get("error"), Some("invalid_request"));
    // A verifier without a challenge (downgrade) is refused for a confidential client.
    let a = authorize(&h, s.who.clone(), &[("response_type", "code"), ("client_id", "svc"), ("redirect_uri", SVC_CB), ("scope", "openid")]).await;
    let loc = a.header("location").unwrap().to_string();
    assert!(loc.starts_with(&format!("{SVC_CB}&code=")), "registered query kept: {loc}");
    let code = query_of(&loc).get("code").unwrap().to_string();
    let t = token(&h, &[("grant_type", "authorization_code"), ("code", &code), ("redirect_uri", SVC_CB), ("client_id", "svc"), ("client_secret", "svc-secret"), ("code_verifier", VERIFIER)]).await;
    assert_eq!(t.json()["error"], "invalid_grant");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn redirect_uri_validation() {
    let h = harness(60).await;
    let s = sign_in(&h, "alice", "correct horse+1").await;
    let ch = pkce_s256(VERIFIER);
    // Unregistered, prefix, trailing slash, other scheme, case: never redirected.
    for bad in ["https://evil.example.test/cb", "https://rp.example.test/cb/x", "https://rp.example.test/cb/", "http://rp.example.test/cb", "https://RP.example.test/cb", ""] {
        let mut req = spa_request("st", "n", &ch);
        req[2].1 = bad;
        let a = authorize(&h, s.who.clone(), &req).await;
        assert_eq!(a.status, 400, "{bad}");
        assert!(a.header("location").is_none(), "{bad}: an error about the redirect URI is not redirected");
        assert_eq!(a.json()["error"], "invalid_request");
    }
    let mut req = spa_request("st", "n", &ch);
    req[1].1 = "nobody";
    let a = authorize(&h, s.who.clone(), &req).await;
    assert_eq!((a.status, a.json()["error"].clone()), (400, json!("invalid_client")));
    // The token request must repeat the exact redirect URI.
    let code = code_for(&h, &s, "st", "n").await;
    let t = token(&h, &[("grant_type", "authorization_code"), ("code", &code), ("redirect_uri", "https://rp.example.test/other"), ("client_id", "spa"), ("code_verifier", VERIFIER)]).await;
    assert_eq!(t.json()["error"], "invalid_grant");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn audience_and_client_binding() {
    let h = harness(60).await;
    let s = sign_in(&h, "alice", "correct horse+1").await;
    // A code issued to spa cannot be redeemed by svc, even authenticated.
    let code = code_for(&h, &s, "st", "n").await;
    let t = token(&h, &[("grant_type", "authorization_code"), ("code", &code), ("redirect_uri", SPA_CB), ("client_id", "svc"), ("client_secret", "svc-secret"), ("code_verifier", VERIFIER)]).await;
    assert_eq!(t.json()["error"], "invalid_grant");
    // svc's own token names svc only.
    let a = authorize(&h, s.who.clone(), &[("response_type", "code"), ("client_id", "svc"), ("redirect_uri", SVC_CB), ("scope", "openid"), ("nonce", "nn")]).await;
    let code = query_of(a.header("location").unwrap()).get("code").unwrap().to_string();
    let t = token(&h, &[("grant_type", "authorization_code"), ("code", &code), ("redirect_uri", SVC_CB), ("client_id", "svc"), ("client_secret", "svc-secret")]).await;
    assert_eq!(t.status, 200, "{}", t.text());
    let c = Jws::parse(t.json()["id_token"].as_str().unwrap()).unwrap().claims;
    assert_eq!(c["aud"], "svc");
    assert!(ozma_identity_services::jose::audience_ok(&c, "svc") && !ozma_identity_services::jose::audience_ok(&c, "spa"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn client_authentication() {
    let h = harness(60).await;
    let s = sign_in(&h, "alice", "correct horse+1").await;
    let issue = || async {
        let a = authorize(&h, s.who.clone(), &[("response_type", "code"), ("client_id", "svc"), ("redirect_uri", SVC_CB), ("scope", "openid")]).await;
        query_of(a.header("location").unwrap()).get("code").unwrap().to_string()
    };
    let code = issue().await;
    for secret in [Some("wrong"), None] {
        let mut f = vec![("grant_type", "authorization_code"), ("code", code.as_str()), ("redirect_uri", SVC_CB), ("client_id", "svc")];
        if let Some(x) = secret {
            f.push(("client_secret", x));
        }
        let t = token(&h, &f).await;
        assert_eq!((t.status, t.json()["error"].clone()), (401, json!("invalid_client")));
    }
    // client_secret_basic works where the header reaches the capability...
    let code = issue().await;
    let basic = format!("Basic {}", B64.encode("svc:svc-secret"));
    let form = urlencode([("grant_type", "authorization_code"), ("code", code.as_str()), ("redirect_uri", SVC_CB)]);
    let t = h
        .direct(
            ozma_identity_services::handlers::TOKEN,
            Method::Post,
            "/auth/token",
            "",
            vec![("content-type".into(), "application/x-www-form-urlencoded".into()), ("authorization".into(), basic.clone())],
            Some(form.clone().into_bytes()),
            Who::default(),
        )
        .await;
    assert_eq!(t.status, 200, "{}", t.text());
    // ...and not through an A4.4 edge, which strips it on an auth: none route.
    let code = issue().await;
    let form = urlencode([("grant_type", "authorization_code"), ("code", code.as_str()), ("redirect_uri", SVC_CB)]);
    let t = h.edge("POST", "/auth/token", "", vec![("content-type".into(), "application/x-www-form-urlencoded".into()), ("authorization".into(), basic)], Some(form.into_bytes()), None, None).await;
    assert_eq!(t.status, 401);
    // A public client may not present a secret; unknown grant types.
    let code = code_for(&h, &s, "st", "n").await;
    let t = token(&h, &[("grant_type", "authorization_code"), ("code", &code), ("redirect_uri", SPA_CB), ("client_id", "spa"), ("client_secret", "x"), ("code_verifier", VERIFIER)]).await;
    assert_eq!(t.json()["error"], "invalid_client");
    let t = token(&h, &[("grant_type", "password"), ("username", "alice"), ("password", "correct horse+1")]).await;
    assert_eq!(t.json()["error"], "unsupported_grant_type");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn codes_are_single_use_and_expire() {
    let h = harness(1).await;
    let s = sign_in(&h, "alice", "correct horse+1").await;
    let code = code_for(&h, &s, "st", "n").await;
    let t = redeem_spa(&h, &code).await;
    assert_eq!(t.status, 200);
    let at = t.json()["access_token"].as_str().unwrap().to_string();
    let replay = redeem_spa(&h, &code).await;
    assert_eq!(replay.json()["error"], "invalid_grant");
    // The replay revoked the access token the code produced.
    let u = h.direct(USERINFO, Method::Get, "/auth/userinfo", "", vec![("authorization".into(), format!("Bearer {at}"))], None, Who::default()).await;
    assert_eq!((u.status, u.json()["error"].clone()), (401, json!("invalid_token")));
    let code = code_for(&h, &s, "st", "n").await;
    tokio::time::sleep(std::time::Duration::from_millis(1100)).await;
    assert_eq!(redeem_spa(&h, &code).await.json()["error"], "invalid_grant", "expired code");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn login_redirect_and_prompt_none() {
    let h = harness(60).await;
    let ch = pkce_s256(VERIFIER);
    let req = spa_request("st", "n", &ch);
    let a = authorize(&h, Who::default(), &req).await;
    assert_eq!(a.status, 303);
    let loc = a.header("location").unwrap();
    let back = Query::parse(loc.split_once('?').unwrap().1).get("redirect_to").unwrap().to_string();
    assert!(back.starts_with("/auth/authorize?response_type=code&client_id=spa"), "{back}");
    assert_eq!(ozma_identity_services::page::safe_redirect(&back), back, "the login page keeps it");
    // A revoked session is not signed in; prompt=none answers at the client.
    let s = sign_in(&h, "alice", "correct horse+1").await;
    h.svc().shared.sessions.revoke(&s.sid);
    let mut none = req.clone();
    none.push(("prompt", "none"));
    let a = authorize(&h, s.who.clone(), &none).await;
    let q = query_of(a.header("location").unwrap());
    assert_eq!((q.get("error"), q.get("state")), (Some("login_required"), Some("st")));
    // A JWT caller is not a browser login.
    let jwt = Who { principal: Some(s.user_id.clone()), session: None, auth_method: Some(ozma_capability::context::AuthMethod::Jwt) };
    assert_eq!(authorize(&h, jwt, &req).await.status, 303);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn signing_failure_and_legacy_501() {
    let h = harness(60).await;
    let s = sign_in(&h, "alice", "correct horse+1").await;
    let code = code_for(&h, &s, "st", "n").await;
    h.core.state.lock().unwrap().sign_down = true;
    let t = redeem_spa(&h, &code).await;
    assert_eq!((t.status, t.json()["error"].clone()), (503, json!("temporarily_unavailable")));
    // Without clients the endpoint is legacy's 501 and discovery is legacy's.
    let l = Harness::scenario("http").await;
    let t = l.post_form("/auth/token", "grant_type=authorization_code").await;
    assert_eq!(t.status, 501);
    assert!(l.get("/.well-known/openid-configuration", "", None, None).await.json().get("code_challenge_methods_supported").is_none());
}
