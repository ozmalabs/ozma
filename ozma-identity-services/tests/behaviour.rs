// SPDX-License-Identifier: AGPL-3.0-only
//! Behaviour beyond the captured fixtures: `idp.validate_session` callers
//! and arguments, the extension registration, session TTL, login rate
//! limits, Vaultwarden without an admitted runtime, the sealed admin token
//! (and the legacy plaintext migration), persisted SSO settings, and the
//! capability as a process.

mod support;

use ozma_capability::fault::Fault;
use ozma_capability::manifest::Method;
use ozma_identity_services::cookies::SetCookie;
use ozma_identity_services::handlers::{Who, USERINFO};
use ozma_identity_services::pyhttp::urlencode;
use ozma_identity_services::vault::NOT_ADMITTED;
use serde_json::{json, Value};
use support::*;

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn validate_session_contract() {
    let h = Harness::scenario("http").await;
    // Registered at the core's extension point at serve.
    let regs = h.core.state.lock().unwrap().registrations.clone();
    assert_eq!(regs, vec![json!({"caller": CAP, "args": {"point": "auth.browser_session", "method": "idp.validate_session"}})]);
    let sid = h.login("bob", "bob-pw").await;
    let bob = h.core.user("bob").id;
    // network-services (host hand-off) may call it; another capability may not.
    let v = h.probe("network-services").validate(&sid).await.unwrap();
    assert_eq!(v, json!({"valid": true, "user_id": bob}));
    let e = h.probe("audio").validate(&sid).await.unwrap_err();
    assert_eq!(e.fault, Fault::Denied);
    // Schema: 1..256 characters, nothing else.
    let core = h.probe("network-services").core.lock().unwrap().clone().unwrap();
    for args in [json!({}), json!({"session_id": ""}), json!({"session_id": "x".repeat(257)}), json!({"session_id": 5}), json!({"session_id": "a", "x": 1})] {
        let e = core.call(CONTRACT, 1, "idp.validate_session", args.clone()).await.unwrap_err();
        assert_eq!(e.fault, Fault::InvalidRequest, "{args}");
    }
    assert_eq!(h.validate(&"x".repeat(256)).await, json!({"valid": false, "user_id": null}));
    // With the IdP turned off no session is valid.
    let mut cfg = h.svc().idp();
    cfg.enabled = false;
    h.svc().set_idp(cfg);
    assert_eq!(h.validate(&sid).await["valid"], false);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn session_ttl_and_settings_override() {
    let mut s = scenario_setup("http");
    // The setting overrides idp_config.json (issuer and TTL).
    s.idp_setting = Some(json!({"enabled": true, "issuer_url": "https://other.example.test", "session_ttl_seconds": 1}));
    s.vault_setting = None;
    let h = Harness::new(s).await;
    let a = h.post_form("/auth/login", &urlencode([("username", "alice"), ("password", "correct horse+1")])).await;
    let c = SetCookie::parse(&a.raw_set_cookies()[0]).unwrap();
    assert_eq!(c.get("max-age"), Some("1"));
    assert!(c.has("secure"), "https issuer from the setting");
    assert_eq!(h.get("/.well-known/openid-configuration", "", None, None).await.json()["issuer"], "https://other.example.test");
    assert_eq!(h.validate(&c.value).await["valid"], true);
    tokio::time::sleep(std::time::Duration::from_millis(1100)).await;
    assert_eq!(h.validate(&c.value).await["valid"], false);
    assert!(h.svc().shared.sessions.get(&c.value).is_none(), "an expired session is deleted");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn login_rate_limit_and_user_lookup() {
    let h = Harness::scenario("http").await;
    h.core.state.lock().unwrap().throttle_after = 2;
    for _ in 0..2 {
        let a = h.post_form("/auth/login", "username=alice&password=wrong").await;
        assert!(a.text().contains("Invalid username or password"));
    }
    let a = h.post_form("/auth/login", &urlencode([("username", "alice"), ("password", "correct horse+1")])).await;
    assert_eq!(a.status, 200);
    assert!(a.text().contains("Too many sign-in attempts. Try again later."));
    // Over-long credentials never reach the core.
    let before = h.core.calls("users.authenticate").len();
    let a = h.post_form("/auth/login", &urlencode([("username", "x".repeat(129).as_str()), ("password", "p")])).await;
    assert!(a.text().contains("Invalid username or password"));
    assert_eq!(h.core.calls("users.authenticate").len(), before);
    // A principal whose user is gone: 404 user_not_found, as legacy.
    let u = h.direct(USERINFO, Method::Get, "/auth/userinfo", "", vec![], None, Who { principal: Some("gone".into()), ..Who::default() }).await;
    assert_eq!((u.status, u.json()), (404, json!({"error": "user_not_found"})));
    // A body over the form limit.
    let big = "a=".to_string() + &"b".repeat(70 * 1024);
    assert_eq!(h.post_form("/auth/login", &big).await.status, 413);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn vault_needs_an_admitted_runtime() {
    let mut s = scenario_setup("http");
    s.vault_setting = Some(json!({"enabled": true, "port": "{port}"}));
    let h = Harness::new(s).await;
    let st = h.get("/api/v1/vault/status", "", fixture_principal("read"), None).await.json();
    assert_eq!(st["error"], NOT_ADMITTED);
    assert_eq!(st["status"], "stopped");
    assert!(h.runtime.commands.lock().unwrap().is_empty(), "no Docker command without the opt-in");
    assert!(h.health.take().is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn legacy_admin_token_is_sealed_and_removed() {
    let mut s = scenario_setup("http");
    s.prepare = Some(Box::new(|d| std::fs::write(d.join("vaultwarden_admin_token.txt"), "legacy-token\n").unwrap()));
    let h = Harness::new(s).await;
    assert!(!h.state_dir.join("vaultwarden_admin_token.txt").exists(), "plaintext removed");
    let sealed: Value = serde_json::from_slice(&std::fs::read(h.state_dir.join("vaultwarden_admin_token.sealed")).unwrap()).unwrap();
    let env = unseal_env(sealed["sealed"].as_str().unwrap()).unwrap();
    assert_eq!(base64_decode(env["plaintext_b64"].as_str().unwrap()), b"legacy-token");
    assert_eq!(std::fs::read_to_string(h.state_dir.join("vaultwarden-secrets/admin_token")).unwrap(), "legacy-token");
    // A second start reuses the sealed token.
    let st = h.state_dir.clone();
    let mut s = scenario_setup("http");
    s.prepare = Some(Box::new(move |d| {
        std::fs::copy(st.join("vaultwarden_admin_token.sealed"), d.join("vaultwarden_admin_token.sealed")).unwrap();
    }));
    let h2 = Harness::new(s).await;
    assert_eq!(std::fs::read_to_string(h2.state_dir.join("vaultwarden-secrets/admin_token")).unwrap(), "legacy-token");
    assert!(h2.core.calls("secrets.seal").is_empty(), "nothing new sealed");
}

fn base64_decode(s: &str) -> Vec<u8> {
    use base64::Engine;
    ozma_identity_services::util::B64.decode(s).unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn sso_settings_persist_sealed() {
    let h = Harness::scenario("http").await;
    let body = json!({"client_id": "vault", "client_secret": "s3cret-value", "issuer_url": "https://ctrl.example.test/auth"});
    let a = h.edge("POST", "/api/v1/vault/oidc", "", vec![("content-type".into(), "application/json".into())], Some(body.to_string().into_bytes()), fixture_principal("admin"), None).await;
    assert_eq!(a.json(), json!({"ok": true, "message": "OIDC config updated; restart container to apply"}));
    let file = std::fs::read_to_string(h.state_dir.join("vaultwarden_oidc.json")).unwrap();
    assert!(!file.contains("s3cret-value"), "sealed at rest");
    let st = h.state_dir.clone();
    let mut s = scenario_setup("http");
    s.prepare = Some(Box::new(move |d| {
        for f in ["vaultwarden_oidc.json", "vaultwarden_admin_token.sealed"] {
            std::fs::copy(st.join(f), d.join(f)).unwrap();
        }
    }));
    let h2 = Harness::new(s).await;
    let run = h2.runtime.commands.lock().unwrap().iter().find(|c| c[1] == "run").cloned().unwrap();
    let joined = run.join(" ");
    assert!(joined.contains("-e SSO_ENABLED=true") && joined.contains("-e SSO_CLIENT_ID=vault") && joined.contains("-e SSO_AUTHORITY=https://ctrl.example.test/auth"));
    assert!(joined.contains("-e SSO_CLIENT_SECRET_FILE=/run/ozma-secrets/sso_client_secret"));
    assert!(!joined.contains("s3cret-value"), "the secret is never an argument");
    assert_eq!(std::fs::read_to_string(h2.state_dir.join("vaultwarden-secrets/sso_client_secret")).unwrap(), "s3cret-value");
    let st = h2.get("/api/v1/vault/status", "", fixture_principal("read"), None).await.json();
    assert_eq!(st["oidc_enabled"], true);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn as_a_process() {
    let mut s = scenario_setup("https");
    s.mode = Mode::Process;
    s.vault_setting = Some(json!({"enabled": true, "port": "{port}", "runtime": "docker"}));
    let h = Harness::new(s).await;
    let mut sid = None;
    for _ in 0..100 {
        let a = h.post_form("/auth/login", &urlencode([("username", "alice"), ("password", "correct horse+1")])).await;
        if a.status == 303 {
            sid = a.set_cookies().first().and_then(|c| SetCookie::parse(c)).map(|c| c.value);
            break;
        }
        settle().await;
    }
    let sid = sid.expect("login through the process capability");
    let alice = h.core.user("alice");
    let u = h.get("/auth/userinfo", "", None, Some(&sid)).await;
    assert_eq!(u.json(), json!({"sub": alice.id, "preferred_username": "alice", "name": "Alice Example", "email": "alice@example.test"}));
    // No --docker: Vaultwarden stays off whatever the setting says.
    let st = h.get("/api/v1/vault/status", "", fixture_principal("read"), None).await.json();
    assert_eq!(st["error"], NOT_ADMITTED);
    let out = h.edge("POST", "/auth/logout", "", vec![("origin".into(), h.origin.clone())], None, None, Some(&sid)).await;
    assert_eq!(out.status, 303);
    assert_eq!(h.validate(&sid).await["valid"], false);
    h.stop().await;
}
