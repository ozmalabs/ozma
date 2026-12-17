// SPDX-License-Identifier: AGPL-3.0-only
//! External federation against a fake OIDC provider on 127.0.0.1: the
//! opt-in code exchange (PKCE S256, `client_secret_post`), ID-token
//! verification (`EdDSA` and `ES256` keys; `iss`, `aud`, `exp`, `nonce`,
//! signature), the OAuth 2 user endpoint (GitHub style), account links by
//! subject and by verified e-mail, state handling, and the legacy
//! behaviour with the exchange off.

mod support;

use std::sync::{Arc, Mutex};

use ed25519_dalek::Signer as _;
use ozma_identity_services::cookies::SetCookie;
use ozma_identity_services::pyhttp::Query;
use ozma_identity_services::util::{b64url, pkce_s256};
use serde_json::{json, Value};
use support::*;

const ISSUER: &str = "https://ctrl.example.test";

#[derive(Clone, Copy, PartialEq)]
enum Alg {
    EdDsa,
    Es256,
}

struct FakeIdp {
    alg: Alg,
    challenge: String,
    claims: Value,
    /// Sign with a key the JWKS does not list.
    foreign_key: bool,
    /// Header algorithm override (e.g. `none`).
    header_alg: Option<String>,
}

fn ed_key(seed: u8) -> ed25519_dalek::SigningKey {
    ed25519_dalek::SigningKey::from_bytes(&[seed; 32])
}

fn ec_key(seed: u8) -> p256::ecdsa::SigningKey {
    p256::ecdsa::SigningKey::from_slice(&[seed; 32]).unwrap()
}

fn jwks(alg: Alg) -> Value {
    match alg {
        Alg::EdDsa => json!({"keys": [{"kty": "OKP", "crv": "Ed25519", "kid": "ed-1", "use": "sig", "x": b64url(&ed_key(3).verifying_key().to_bytes())}]}),
        Alg::Es256 => {
            let p = ec_key(4).verifying_key().to_encoded_point(false);
            json!({"keys": [{"kty": "EC", "crv": "P-256", "kid": "ec-1", "use": "sig", "x": b64url(p.x().unwrap()), "y": b64url(p.y().unwrap())}]})
        }
    }
}

fn id_token(f: &FakeIdp) -> String {
    let (alg, kid) = match f.alg {
        Alg::EdDsa => ("EdDSA", "ed-1"),
        Alg::Es256 => ("ES256", "ec-1"),
    };
    let header = json!({"alg": f.header_alg.clone().unwrap_or(alg.into()), "kid": kid, "typ": "JWT"});
    let input = format!("{}.{}", b64url(header.to_string().as_bytes()), b64url(f.claims.to_string().as_bytes()));
    let seed = if f.foreign_key { 99 } else { 0 };
    let sig = match f.alg {
        Alg::EdDsa => ed_key(if seed == 0 { 3 } else { seed }).sign(input.as_bytes()).to_bytes().to_vec(),
        Alg::Es256 => {
            let s: p256::ecdsa::Signature = ec_key(if seed == 0 { 4 } else { seed }).sign(input.as_bytes());
            s.to_bytes().to_vec()
        }
    };
    format!("{input}.{}", b64url(&sig))
}

struct Fixture {
    h: Harness,
    idp: FakeServer,
    fake: Arc<Mutex<FakeIdp>>,
}

fn form(body: &str) -> Query {
    Query::parse(body)
}

async fn setup(exchange: bool, alg: Alg) -> Fixture {
    let fake = Arc::new(Mutex::new(FakeIdp { alg, challenge: String::new(), claims: json!({}), foreign_key: false, header_alg: None }));
    let f2 = fake.clone();
    let idp = FakeServer::start(Arc::new(move |r: &Received| {
        let f = f2.lock().unwrap();
        let ok = |v: Value| (200u16, vec![("content-type".to_string(), "application/json".to_string())], v.to_string().into_bytes());
        let path = r.target.split('?').next().unwrap_or("");
        match (r.method.as_str(), path) {
            ("POST", "/token") => {
                let q = form(&r.body);
                let kind = if q.get("redirect_uri").is_some_and(|u| u.ends_with("/github")) { "github" } else { "google" };
                let good = q.get("grant_type") == Some("authorization_code")
                    && q.get("code") == Some("good-code")
                    && q.get("client_id") == Some(&format!("{kind}-client"))
                    && q.get("client_secret") == Some(&format!("{kind}-secret"))
                    && q.get("redirect_uri") == Some(&format!("{ISSUER}/auth/callback/{kind}"))
                    && q.get("code_verifier").map(pkce_s256).as_deref() == Some(f.challenge.as_str());
                if !good {
                    return (400, vec![("content-type".into(), "application/json".into())], br#"{"error":"invalid_grant"}"#.to_vec());
                }
                ok(json!({"access_token": "ext-at", "token_type": "Bearer", "id_token": id_token(&f)}))
            }
            ("GET", "/jwks") => ok(jwks(f.alg)),
            ("GET", "/user") if r.authorization.as_deref() == Some("Bearer ext-at") => ok(json!({"id": 4242, "login": "octo"})),
            _ => (404, vec![], Vec::new()),
        }
    }))
    .await;
    let o = idp.origin();
    let users = fixture_users();
    let id = |n: &str| users.iter().find(|u| u.username == n).unwrap().id.clone();
    let file = json!({
        "issuer_url": ISSUER,
        "federation_exchange": exchange,
        "social_providers": [
            {"type": "google", "client_id": "google-client", "client_secret": "google-secret", "authorize_url": format!("{o}/authorize"),
             "token_url": format!("{o}/token"), "issuer": o, "jwks_uri": format!("{o}/jwks")},
            {"type": "github", "client_id": "github-client", "client_secret": "github-secret", "authorize_url": format!("{o}/authorize"),
             "token_url": format!("{o}/token"), "userinfo_url": format!("{o}/user")}
        ],
        "federation_links": [
            {"provider": "google", "subject": "ext-sub-1", "user_id": id("alice")},
            {"provider": "google", "email": "gus@example.test", "user_id": id("gus")},
            {"provider": "github", "subject": "4242", "user_id": id("bob")},
            {"provider": "google", "subject": "ghost", "user_id": "no-such-user"}
        ]
    });
    let h = Harness::new(Setup { idp_setting: Some(json!({"enabled": true})), idp_file: Some(file), origin: ISSUER.into(), ..Setup::default() }).await;
    Fixture { h, idp, fake }
}

fn claims(o: &str, sub: &str, nonce: &str) -> Value {
    let t = now() as i64;
    json!({"iss": o, "aud": "google-client", "sub": sub, "iat": t, "exp": t + 300, "nonce": nonce})
}

impl Fixture {
    /// Start a social login; answers the redirect's query.
    async fn start(&self, provider: &str) -> Query {
        let a = self.h.get(&format!("/auth/login/{provider}"), "redirect_to=/after", None, None).await;
        assert_eq!(a.status, 307);
        let loc = a.header("location").unwrap().to_string();
        assert!(loc.starts_with(&format!("{}/authorize?client_id={provider}-client&redirect_uri=", self.idp.origin())), "{loc}");
        let q = Query::parse(loc.split_once('?').unwrap().1);
        self.fake.lock().unwrap().challenge = q.get("code_challenge").unwrap_or("").to_string();
        q
    }

    async fn callback(&self, provider: &str, query: &str) -> Answer {
        self.h.get(&format!("/auth/callback/{provider}"), query, None, None).await
    }

    fn set_claims(&self, c: Value) {
        self.fake.lock().unwrap().claims = c;
    }
}

fn error_of(page: &Answer) -> String {
    let t = page.text();
    t.split("<div class=\"error\">").nth(1).and_then(|r| r.split("</div>").next()).unwrap_or("").to_string()
}

async fn signed_in_as(f: &Fixture, a: &Answer) -> String {
    assert_eq!(a.status, 303, "{}", a.text());
    assert_eq!(a.header("location"), Some("/after"));
    let raw = a.raw_set_cookies();
    assert_eq!(raw.len(), 1);
    // auth.callback.provider.public is not a set_cookie route in local
    // policy: an A4.4 edge drops the cookie (README, needs).
    assert!(a.set_cookies().is_empty());
    let c = SetCookie::parse(&raw[0]).unwrap();
    assert!(c.has("secure") && c.has("httponly"));
    f.h.validate(&c.value).await["user_id"].as_str().unwrap().to_string()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn oidc_provider_subject_link_eddsa() {
    let f = setup(true, Alg::EdDsa).await;
    let q = f.start("google").await;
    assert_eq!(q.get("code_challenge_method"), Some("S256"));
    let nonce = q.get("nonce").unwrap().to_string();
    let authenticated_at = (now() - 120.0).floor() as u64;
    let mut provider_claims = claims(&f.idp.origin(), "ext-sub-1", &nonce);
    provider_claims["auth_time"] = json!(authenticated_at);
    f.set_claims(provider_claims);
    let a = f.callback("google", &format!("code=good-code&state={}", q.get("state").unwrap())).await;
    assert_eq!(signed_in_as(&f, &a).await, f.h.core.user("alice").id);
    let create = f.h.core.calls("sessions.create").pop().unwrap();
    assert_eq!(create["authenticated_at_ms"], json!(authenticated_at * 1000));
    let got = f.idp.take();
    let tok = got.iter().find(|r| r.target == "/token").unwrap();
    assert_eq!(tok.content_type.as_deref(), Some("application/x-www-form-urlencoded"));
    assert!(tok.authorization.is_none(), "client_secret_post");
    assert!(got.iter().any(|r| r.target == "/jwks"));
    // The state is single use.
    let again = f.callback("google", &format!("code=good-code&state={}", q.get("state").unwrap())).await;
    assert_eq!(error_of(&again), "Invalid OAuth state");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn verified_email_link_es256() {
    let f = setup(true, Alg::Es256).await;
    let q = f.start("google").await;
    let mut c = claims(&f.idp.origin(), "someone-else", q.get("nonce").unwrap());
    c["email"] = json!("gus@example.test");
    c["email_verified"] = json!(true);
    f.set_claims(c.clone());
    let a = f.callback("google", &format!("code=good-code&state={}", q.get("state").unwrap())).await;
    assert_eq!(signed_in_as(&f, &a).await, f.h.core.user("gus").id);
    let create = f.h.core.calls("sessions.create").pop().unwrap();
    assert!(create.get("authenticated_at_ms").is_none(), "no provider auth_time means no session auth-time evidence");
    // Unverified e-mail: no link.
    let q = f.start("google").await;
    c["nonce"] = json!(q.get("nonce").unwrap());
    c["email_verified"] = json!(false);
    f.set_claims(c);
    let a = f.callback("google", &format!("code=good-code&state={}", q.get("state").unwrap())).await;
    assert_eq!(error_of(&a), "No Ozma account is linked to this Google account");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn id_token_checks() {
    let f = setup(true, Alg::EdDsa).await;
    let o = f.idp.origin();
    type Mutate = Box<dyn Fn(&mut Value, &mut FakeIdp)>;
    let cases: Vec<(&str, Mutate)> = vec![
        ("nonce", Box::new(|c, _| c["nonce"] = json!("other"))),
        ("aud", Box::new(|c, _| c["aud"] = json!("someone-else"))),
        ("iss", Box::new(|c, _| c["iss"] = json!("https://evil.example.test"))),
        ("exp", Box::new(|c, _| c["exp"] = json!(1000))),
        ("signature", Box::new(|_, f| f.foreign_key = true)),
        ("alg none", Box::new(|_, f| f.header_alg = Some("none".into()))),
        ("alg HS256", Box::new(|_, f| f.header_alg = Some("HS256".into()))),
        ("unlinked", Box::new(|c, _| c["sub"] = json!("stranger"))),
        ("deleted user", Box::new(|c, _| c["sub"] = json!("ghost"))),
    ];
    for (name, mutate) in cases {
        let q = f.start("google").await;
        let mut c = claims(&o, "ext-sub-1", q.get("nonce").unwrap());
        {
            let mut fk = f.fake.lock().unwrap();
            fk.foreign_key = false;
            fk.header_alg = None;
            mutate(&mut c, &mut fk);
            fk.claims = c;
        }
        let a = f.callback("google", &format!("code=good-code&state={}", q.get("state").unwrap())).await;
        assert_eq!(a.status, 200, "{name}: refused with the login page");
        assert!(a.raw_set_cookies().is_empty(), "{name}: no session");
        let want = if name == "unlinked" || name == "deleted user" { "No Ozma account is linked to this Google account" } else { "Google login failed" };
        assert_eq!(error_of(&a), want, "{name}");
    }
    // A wrong code or verifier fails at the provider.
    let q = f.start("google").await;
    f.set_claims(claims(&o, "ext-sub-1", q.get("nonce").unwrap()));
    f.fake.lock().unwrap().challenge = "not-the-challenge".into();
    let a = f.callback("google", &format!("code=good-code&state={}", q.get("state").unwrap())).await;
    assert_eq!(error_of(&a), "Google login failed");
    let q = f.start("google").await;
    let a = f.callback("google", &format!("code=bad-code&state={}", q.get("state").unwrap())).await;
    assert_eq!(error_of(&a), "Google login failed");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn oauth2_user_endpoint_and_errors() {
    let f = setup(true, Alg::EdDsa).await;
    let q = f.start("github").await;
    let a = f.callback("github", &format!("code=good-code&state={}", q.get("state").unwrap())).await;
    assert_eq!(signed_in_as(&f, &a).await, f.h.core.user("bob").id);
    let user = f.idp.take().into_iter().find(|r| r.target == "/user").unwrap();
    assert_eq!(user.authorization.as_deref(), Some("Bearer ext-at"));
    // A provider error (the user declined) makes no token request.
    let q = f.start("github").await;
    let a = f.callback("github", &format!("error=access_denied&state={}", q.get("state").unwrap())).await;
    assert_eq!(error_of(&a), "Github login failed");
    assert!(f.idp.take().is_empty());
    // A state is bound to its provider.
    let q = f.start("github").await;
    let a = f.callback("google", &format!("code=good-code&state={}", q.get("state").unwrap())).await;
    assert_eq!(error_of(&a), "Invalid OAuth state");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn exchange_off_is_legacy() {
    let f = setup(false, Alg::EdDsa).await;
    let a = f.h.get("/auth/login/google", "redirect_to=/after", None, None).await;
    let loc = a.header("location").unwrap();
    assert!(!loc.contains("code_challenge") && !loc.contains("nonce"), "{loc}");
    let q = Query::parse(loc.split_once('?').unwrap().1);
    let a = f.callback("google", &format!("code=good-code&state={}", q.get("state").unwrap())).await;
    assert_eq!(error_of(&a), "Google login not yet fully implemented");
    assert!(f.idp.take().is_empty(), "no outbound call");
}
