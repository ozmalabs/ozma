// SPDX-License-Identifier: AGPL-3.0-only
//! Replays `fixtures/http.json` (captured from the Python app by
//! `fixtures/capture.py`) through the host, the edge model and the mock
//! core, and compares every step after the documented normalisations
//! (README, *Fixtures*):
//!
//! * N1 random values (session IDs, OAuth states) are bound per side by the
//!   step that produced them and replaced by `{session:NAME}` /
//!   `{state:NAME}`;
//! * N2 the fake Vaultwarden port and data directory are masked;
//!   `last_healthy` (`time.monotonic()`) is compared by type;
//! * N3 the deletion cookie's `expires` (now) is masked;
//! * N4 a browser-session write carries `Origin: <issuer>` (a browser sends
//!   it; the edge's CSRF check needs it);
//! * N5 an answer the edge produced (401/403) is compared by status.
//!
//! Every other difference is classified in [`expected`] and checked as
//! classified, never skipped.

mod support;

use std::collections::HashMap;

use ozma_identity_services::cookies::SetCookie;
use serde_json::{json, Value};
use support::*;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Class {
    /// Equal after N1-N4.
    Exact,
    /// N5: the edge answers 401 before the capability (no credential: the
    /// cookie is missing, unknown, revoked or expired).
    EdgeUnauthenticated,
    /// N5: the edge enforces route scope (`denied-*`).
    EdgeStatus,
    /// A44-USERINFO-JWT: legacy ignored a controller JWT on `/auth/userinfo`
    /// (401); through the edge it is a credential and the user's claims come
    /// back (contract, IDS-COOKIE).
    UserinfoJwt,
    /// D-COOKIE-DEL: the deletion cookie adds `HttpOnly`, and `Secure` with
    /// an https issuer.
    CookieDeletion,
}

fn expected(id: &str) -> Class {
    match id {
        "userinfo-bogus-cookie" | "userinfo-none" | "userinfo-after-logout" | "userinfo-bob-expired" | "logout-anonymous" => Class::EdgeUnauthenticated,
        "userinfo-jwt" => Class::UserinfoJwt,
        "logout-alice" | "logout-jwt" | "https-logout" => Class::CookieDeletion,
        i if i.starts_with("denied-") => Class::EdgeStatus,
        _ => Class::Exact,
    }
}

#[derive(Default)]
struct Side {
    sessions: HashMap<String, String>,
    states: HashMap<String, String>,
}

impl Side {
    fn mask(&self, s: &str) -> String {
        let mut out = s.to_string();
        for (k, v) in &self.sessions {
            out = out.replace(v.as_str(), &format!("{{session:{k}}}"));
        }
        for (k, v) in &self.states {
            out = out.replace(v.as_str(), &format!("{{state:{k}}}"));
        }
        out
    }

    fn fill(&self, template: &str) -> String {
        let mut out = template.to_string();
        for (k, v) in &self.states {
            out = out.replace(&format!("{{{k}}}"), v);
        }
        out
    }
}

fn state_of(location: &str) -> String {
    let q = location.split_once('?').map(|x| x.1).unwrap_or("");
    ozma_identity_services::pyhttp::Query::parse(q).get("state").unwrap_or("").to_string()
}

/// A cookie as an attribute set with `expires` masked.
fn cookie_shape(v: &str, side: &Side) -> (String, String, Vec<(String, Option<String>)>) {
    let c = SetCookie::parse(v).unwrap();
    let mut attrs: Vec<(String, Option<String>)> = c.attributes.into_iter().map(|(k, v)| if k == "expires" { (k, Some("{now}".into())) } else { (k, v) }).collect();
    attrs.sort();
    (c.name, side.mask(&c.value), attrs)
}

/// Mask the vault's ports and directories; `last_healthy` by type.
fn vault_body(text: &str, port: u16, data_dir: &str) -> String {
    let t = match serde_json::from_str::<Value>(text) {
        Ok(Value::Object(mut m)) => {
            if let Some(v) = m.get_mut("last_healthy") {
                assert!(v.is_number(), "last_healthy is a number");
                *v = json!("{volatile}");
            }
            Value::Object(m).to_string()
        }
        _ => text.to_string(),
    };
    t.replace(data_dir, "{data_dir}").replace(&port.to_string(), "{port}")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn python_fixtures_match() {
    let doc = fixture("http.json");
    let vault = &doc["vault"];
    let py_port = vault["health_port"].as_u64().unwrap() as u16;
    let py_root = std::path::Path::new(vault["controller_dir"].as_str().unwrap()).parent().unwrap().to_path_buf();
    let mut harness: HashMap<String, Harness> = HashMap::new();
    for s in ["off", "http", "https"] {
        harness.insert(s.into(), Harness::scenario(s).await);
    }
    let (mut py, mut rs) = (Side::default(), Side::default());
    for side in [&mut py, &mut rs] {
        side.sessions.insert("bogus".into(), "bogus-session-id".into());
    }
    let mut counts: HashMap<&'static str, usize> = HashMap::new();
    let mut failures = Vec::new();
    for step in doc["steps"].as_array().unwrap() {
        let id = step["id"].as_str().unwrap();
        let scenario = step["scenario"].as_str().unwrap();
        let h = &harness[scenario];
        match step["kind"].as_str().unwrap() {
            "rpc" => {
                let name = step["session"].as_str().unwrap();
                let got = h.validate(&rs.sessions[name]).await;
                if got != step["result"] {
                    failures.push(format!("{id}: rpc {got} != {}", step["result"]));
                }
                *counts.entry("exact").or_default() += 1;
                continue;
            }
            "expire" => {
                let name = step["session"].as_str().unwrap();
                assert!(h.svc().shared.sessions.set_expiry(&rs.sessions[name], 0.0));
                *counts.entry("exact").or_default() += 1;
                continue;
            }
            _ => {}
        }
        let method = step["method"].as_str().unwrap();
        let path = step["path"].as_str().unwrap();
        let query = step["query_template"].as_str().map(|q| rs.fill(q)).unwrap_or_default();
        let mut headers = Vec::new();
        if let Some(ct) = step["content_type"].as_str() {
            headers.push(("content-type".to_string(), ct.to_string()));
        }
        let cookie = step["cookie"].as_str().map(|c| rs.sessions.get(c).cloned().unwrap_or_else(|| "unknown".into()));
        if cookie.is_some() && method == "POST" {
            headers.push(("origin".to_string(), h.origin.clone()));
        }
        let auth = step["principal"].as_str().and_then(fixture_principal);
        let body = step["body"].as_str().map(|b| b.as_bytes().to_vec());
        let a = h.edge(method, path, &query, headers, body, auth, cookie.as_deref()).await;
        let want = &step["response"];
        // Bind N1 values on both sides.
        let auto = format!("step:{id}");
        if let Some(name) = step["save_cookie"].as_str().or(Some(auto.as_str())) {
            let live = |c: &str| SetCookie::parse(c).filter(|c| !c.is_deletion()).map(|c| c.value);
            if let Some(v) = want["set_cookie"].as_array().and_then(|c| c.first()).and_then(Value::as_str).and_then(live) {
                py.sessions.insert(name.into(), v);
            }
            if let Some(v) = a.raw_set_cookies().first().and_then(|c| live(c)) {
                rs.sessions.insert(name.into(), v);
            }
        }
        if let Some(name) = step["bind_state"].as_str() {
            py.states.insert(name.into(), state_of(want["location"].as_str().unwrap_or("")));
            rs.states.insert(name.into(), state_of(a.raw_header("location").unwrap_or("")));
        }
        let class = expected(id);
        let wstatus = want["status"].as_u64().unwrap() as u16;
        match class {
            Class::EdgeUnauthenticated => {
                if a.status != 401 || a.raw_headers.is_some() {
                    failures.push(format!("{id}: expected an edge 401, got {} (python {wstatus})", a.status));
                }
                *counts.entry("classified").or_default() += 1;
                continue;
            }
            Class::EdgeStatus => {
                if a.status != wstatus {
                    failures.push(format!("{id}: status {} != {wstatus}", a.status));
                }
                *counts.entry("edge-status").or_default() += 1;
                continue;
            }
            Class::UserinfoJwt => {
                let alice = doc["steps"].as_array().unwrap().iter().find(|s| s["id"] == "userinfo-alice").unwrap();
                if wstatus != 401 || a.status != 200 || a.text() != alice["response"]["body"].as_str().unwrap() {
                    failures.push(format!("{id}: {} {}", a.status, a.text()));
                }
                *counts.entry("classified").or_default() += 1;
                continue;
            }
            _ => {}
        }
        let mut diffs = Vec::new();
        if a.status != wstatus {
            diffs.push(format!("status {} != {wstatus}", a.status));
        }
        if a.raw_header("content-type") != want["content_type"].as_str() {
            diffs.push(format!("content-type {:?} != {:?}", a.raw_header("content-type"), want["content_type"]));
        }
        let loc = a.raw_header("location").map(|l| rs.mask(l));
        let wloc = want["location"].as_str().map(|l| py.mask(l));
        if loc != wloc {
            diffs.push(format!("location {loc:?} != {wloc:?}"));
        }
        let got_cookies: Vec<_> = a.raw_set_cookies().iter().map(|c| cookie_shape(c, &rs)).collect();
        let mut want_cookies: Vec<_> = want["set_cookie"].as_array().map(|v| v.iter().map(|c| cookie_shape(c.as_str().unwrap(), &py)).collect()).unwrap_or_default();
        if class == Class::CookieDeletion {
            for c in &mut want_cookies {
                c.2.push(("httponly".into(), None));
                if scenario == "https" {
                    c.2.push(("secure".into(), None));
                }
                c.2.sort();
            }
        }
        if got_cookies != want_cookies {
            diffs.push(format!("set-cookie {got_cookies:?} != {want_cookies:?}"));
        }
        let mut body = rs.mask(&a.text());
        let mut wbody = py.mask(want["body"].as_str().unwrap_or(""));
        if path.starts_with("/api/v1/vault") {
            let py_data = py_root.join(scenario).join("vw-data");
            body = vault_body(&body, h.health.port, h.vault_dir.to_str().unwrap());
            wbody = vault_body(&wbody, py_port, py_data.to_str().unwrap());
        }
        if body != wbody {
            diffs.push(format!("body\n  rust:   {body}\n  python: {wbody}"));
        }
        if diffs.is_empty() {
            *counts.entry(if class == Class::Exact { "exact" } else { "classified" }).or_default() += 1;
        } else {
            failures.push(format!("{id}: {}", diffs.join("; ")));
        }
    }
    eprintln!("fixture steps: {counts:?}");
    assert!(failures.is_empty(), "{} steps differ:\n{}", failures.len(), failures.join("\n"));
    let total: usize = counts.values().sum();
    assert_eq!(total, doc["steps"].as_array().unwrap().len());
}

/// The Docker commands of a Vaultwarden start, against the legacy ones
/// (D-VAULT-SECRETS: the admin token travels as a file, not `-e`).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn vault_docker_commands() {
    let doc = fixture("http.json");
    let v = &doc["vault"];
    let h = Harness::scenario("http").await;
    let got = h.runtime.commands.lock().unwrap().clone();
    let py_port = v["health_port"].as_u64().unwrap().to_string();
    let py_data = v["data_dir"].as_str().unwrap();
    let token = v["admin_token"].as_str().unwrap();
    let secrets = h.state_dir.join("vaultwarden-secrets");
    let mut want: Vec<Vec<String>> = Vec::new();
    for cmd in v["docker"].as_array().unwrap() {
        let mut out = Vec::new();
        for a in cmd.as_array().unwrap() {
            let a = a.as_str().unwrap().replace(py_data, h.vault_dir.to_str().unwrap()).replace(&py_port, &h.health.port.to_string());
            if a == format!("ADMIN_TOKEN={token}") {
                out.push("ADMIN_TOKEN_FILE=/run/ozma-secrets/admin_token".to_string());
            } else {
                let is_data = a.ends_with(":/data");
                out.push(a);
                if is_data {
                    out.push("-v".into());
                    out.push(format!("{}:/run/ozma-secrets:ro", secrets.display()));
                }
            }
        }
        want.push(out);
    }
    assert_eq!(got, want);
    // The token is never an argument, and it is sealed at rest.
    let joined = got.concat().join(" ");
    let file = std::fs::read_to_string(secrets.join("admin_token")).unwrap();
    assert!(!joined.contains(&file), "admin token on the command line");
    let sealed: Value = serde_json::from_slice(&std::fs::read(h.state_dir.join("vaultwarden_admin_token.sealed")).unwrap()).unwrap();
    let env = unseal_env(sealed["sealed"].as_str().unwrap()).unwrap();
    assert_eq!(env["lease"], "vault-admin-token");
    assert_eq!(env["aad"], "org.ozma.controller.identity-services/vaultwarden/admin_token");
    use std::os::unix::fs::PermissionsExt;
    assert_eq!(std::fs::metadata(secrets.join("admin_token")).unwrap().permissions().mode() & 0o777, 0o600);
    assert_eq!(std::fs::metadata(&secrets).unwrap().permissions().mode() & 0o777, 0o700);
    assert_eq!(h.health.take().iter().filter(|r| r.target == "/alive").count(), 1);
}
