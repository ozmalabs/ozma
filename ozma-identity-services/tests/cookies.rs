// SPDX-License-Identifier: AGPL-3.0-only
//! The `ozma_session` cookie on plain http and https issuers, under the
//! A4.4 edge (the B1.1 host in this worktree: `Secure`, `HttpOnly`,
//! `SameSite` always required) and the A4.5 rule (`set_cookie_insecure`
//! on plain http, deletions forwarded whatever their flags), and the
//! edge's Origin check on the browser-session write route.

mod support;

use ozma_identity_services::cookies::SetCookie;
use ozma_identity_services::pyhttp::urlencode;
use support::*;

async fn login(h: &Harness) -> Answer {
    h.post_form("/auth/login", &urlencode([("username", "alice"), ("password", "correct horse+1")])).await
}

fn check_common(c: &SetCookie) {
    assert_eq!(c.name, "ozma_session");
    assert!(c.has("httponly"), "HttpOnly on both schemes");
    assert_eq!(c.get("samesite"), Some("lax"), "SameSite=Lax on both schemes");
    assert_eq!(c.get("path"), Some("/"));
    assert!(!c.has("domain"), "host-only");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn plain_http_issuer() {
    let h = Harness::scenario("http").await;
    let a = login(&h).await;
    assert_eq!(a.status, 303);
    let raw = a.raw_set_cookies();
    assert_eq!(raw.len(), 1);
    let c = SetCookie::parse(&raw[0]).unwrap();
    check_common(&c);
    assert!(!c.has("secure"), "legacy: Secure only for an https issuer");
    assert_eq!(c.get("max-age"), Some("3600"), "Max-Age is the session TTL");
    // A4.4 edge (B1.1 host): dropped. A4.5: forwarded over plain http
    // (set_cookie_insecure lists auth.login.public), refused over TLS.
    assert!(a.set_cookies().is_empty());
    assert!(a45_forwards(&raw[0], false, true));
    assert!(!a45_forwards(&raw[0], true, true));
    assert!(!a45_forwards(&raw[0], false, false), "not without the set_cookie_insecure listing");
    // Logout: the deletion is HttpOnly without Secure; A4.5 forwards it.
    let sid = c.value.clone();
    let out = h.edge("POST", "/auth/logout", "", vec![("origin".into(), h.origin.clone())], None, None, Some(&sid)).await;
    assert_eq!(out.status, 303);
    let d = SetCookie::parse(&out.raw_set_cookies()[0]).unwrap();
    check_common(&d);
    assert!(d.is_deletion() && !d.has("secure") && d.value == "\"\"");
    assert!(out.set_cookies().is_empty(), "the B1.1 host has no deletion rule");
    assert!(a45_forwards(&out.raw_set_cookies()[0], false, false));
    assert!(a45_forwards(&out.raw_set_cookies()[0], true, false));
    assert_eq!(h.validate(&sid).await["valid"], false, "revoked");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn https_issuer() {
    let h = Harness::scenario("https").await;
    let a = login(&h).await;
    let raw = a.raw_set_cookies();
    let c = SetCookie::parse(&raw[0]).unwrap();
    check_common(&c);
    assert!(c.has("secure"));
    // Forwarded by both edges, on both schemes.
    assert_eq!(a.set_cookies(), raw);
    assert!(a45_forwards(&raw[0], true, false) && a45_forwards(&raw[0], false, false));
    let out = h.edge("POST", "/auth/logout", "", vec![("origin".into(), h.origin.clone())], None, None, Some(&c.value)).await;
    let d = SetCookie::parse(&out.raw_set_cookies()[0]).unwrap();
    assert!(d.is_deletion() && d.has("secure") && d.has("httponly"));
    assert_eq!(out.set_cookies(), out.raw_set_cookies(), "the deletion reaches the browser through an A4.4 edge");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn origin_check_on_logout() {
    let h = Harness::scenario("https").await;
    let sid = SetCookie::parse(&login(&h).await.raw_set_cookies()[0]).unwrap().value;
    for headers in [vec![], vec![("origin".to_string(), "https://evil.example.test".to_string())], vec![("referer".to_string(), "https://ctrl.example.test.evil/".to_string())]] {
        let a = h.edge("POST", "/auth/logout", "", headers.clone(), None, None, Some(&sid)).await;
        assert_eq!(a.status, 403, "{headers:?}");
        assert_eq!(h.validate(&sid).await["valid"], true, "a refused cross-site logout revokes nothing");
    }
    let a = h.edge("POST", "/auth/logout", "", vec![("referer".into(), "https://ctrl.example.test/settings".into())], None, None, Some(&sid)).await;
    assert_eq!(a.status, 303);
    assert_eq!(h.validate(&sid).await["valid"], false);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn other_routes_set_no_cookie() {
    let h = Harness::scenario("http").await;
    for (m, p, q) in [("GET", "/auth/login", ""), ("GET", "/auth/jwks", ""), ("GET", "/.well-known/openid-configuration", ""), ("GET", "/auth/login/google", "")] {
        let a = h.edge(m, p, q, vec![], None, None, None).await;
        assert!(a.raw_set_cookies().is_empty(), "{p}");
    }
    // A failed login sets nothing.
    let a = h.post_form("/auth/login", "username=alice&password=wrong").await;
    assert_eq!(a.status, 200);
    assert!(a.raw_set_cookies().is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn redirect_targets_stay_relative() {
    let h = Harness::scenario("https").await;
    for (target, location) in [("/\\evil.example", "/%5Cevil.example"), ("//evil.example", "/"), ("/ok?a=1&b=\"2\"", "/ok?a=1&b=%222%22"), ("/\r\nSet-Cookie: x=1", "/%0D%0ASet-Cookie:%20x=1")] {
        let a = h.post_form("/auth/login", &urlencode([("username", "alice"), ("password", "correct horse+1"), ("redirect_to", target)])).await;
        assert_eq!(a.status, 303);
        assert_eq!(a.raw_header("location"), Some(location), "{target:?}");
    }
}
