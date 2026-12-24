// SPDX-License-Identifier: AGPL-3.0-only
//! Grid split out of the legacy capability (P1), through the controller
//! edge: the Rust grid in process and the Python grid worker
//! (`controller/grid.py` through the B2 SDK), core authentication of the
//! split-out routes (C1, the default since INT-1; the B6 legacy JWT shim
//! config is still accepted and ignored), legacy and A4 error bodies, and
//! switching between implementations while requests run.
//!
//! The core verifies the test's JWTs with its own key: `OZMA_JWT_KEY_FILE`
//! is the raw seed below, and the tokens name the legacy admin (`sub:
//! admin`, valid while `OZMA_AUTH_PASSWORD` is set) with the scopes under
//! test. The controller directory is a temporary copy of the fixture.
//!
//! The legacy capability is the FastAPI fixture (`tests/fixtures`), as in
//! `tests/edge.rs`. The Python grid worker needs an interpreter with
//! FastAPI, zeroconf and jsonschema: `$OZMA_GRID_PYTHON` or
//! `/usr/bin/python3`; the test skips the Python part when it has none.
//! No mDNS is announced (the `mdns` lease is withheld) and Desks are
//! loopback stubs, so nothing leaves the host.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Once, OnceLock};
use std::time::Duration;

use base64::Engine;
use clap::Parser;
use ed25519_dalek::Signer;
use ozma_controller::{Config, Controller};
use ozma_controller_keystore::{KeyPaths, KeyStore, KeyStoreOptions};
use serde_json::{json, Value};

const SEED: [u8; 32] = [42u8; 32];

/// The controller reads its auth configuration from the process environment,
/// so tests in this binary must not overlap while each owns a temporary key
/// path and state directory.
fn test_lock() -> &'static tokio::sync::Mutex<()> {
    static LOCK: OnceLock<tokio::sync::Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| tokio::sync::Mutex::new(()))
}

fn sdk() -> Option<(PathBuf, PathBuf)> {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../sdk-b2/python/ozma-capability");
    let py = std::env::var_os("OZMA_CAPABILITY_PYTHON")
        .map(PathBuf::from)
        .unwrap_or_else(|| root.join(".venv/bin/python"));
    let src = std::env::var_os("OZMA_CAPABILITY_PYTHON_SRC")
        .map(PathBuf::from)
        .unwrap_or_else(|| root.join("src"));
    (py.exists() && src.exists()).then_some((py, src))
}

/// An interpreter that can run controller/grid.py through the SDK.
fn grid_python(src: &Path) -> Option<PathBuf> {
    let py = std::env::var_os("OZMA_GRID_PYTHON")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/usr/bin/python3"));
    let ok = std::process::Command::new(&py)
        .args(["-c", "import ozma_capability, fastapi, zeroconf, jsonschema"])
        .env("PYTHONPATH", src)
        .status()
        .is_ok_and(|s| s.success());
    if !ok {
        eprintln!("SKIP python grid: {} lacks fastapi, zeroconf or jsonschema", py.display());
    }
    ok.then_some(py)
}

fn token(scopes: &[&str], _sub: &str) -> String {
    // D3: the core checks the subject against the user store; the legacy
    // admin is the one subject that needs no user record.
    let sub = "admin";
    let key = ed25519_dalek::SigningKey::from_bytes(&SEED);
    let e = |b: &[u8]| base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(b);
    let h = e(br#"{"alg":"EdDSA","typ":"JWT"}"#);
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs();
    let p = e(json!({"sub": sub, "scopes": scopes, "iat": now, "exp": now + 3600}).to_string().as_bytes());
    let s = e(&key.sign(format!("{h}.{p}").as_bytes()).to_bytes());
    format!("{h}.{p}.{s}")
}

fn write_config(path: &Path, implementation: &str, storage: &Path, python: Option<&Path>, compat: bool) {
    let public: String = ed25519_dalek::SigningKey::from_bytes(&SEED)
        .verifying_key()
        .to_bytes()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    let controller_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../controller");
    // `rust` and `compat` in P1's form (the `grid` section and
    // `legacy_error_bodies`); every other implementation in B6's.
    let cfg = if implementation == "rust" {
        json!({
            "grid": {
                "implementation": implementation,
                "rust_mode": "in-process",
                "python": python,
                "controller_dir": controller_dir,
                "storage": storage,
                "settings": {"grid.name": "Test Grid"},
                "egress": {"grid-desks": ["127.0.0.1/32:*"]},
                "mdns": false,
                "drain_timeout_ms": 5000
            },
            "auth": {"legacy_jwt": {"enabled": true, "public_key_hex": public}},
            "legacy_error_bodies": compat
        })
    } else {
        json!({
            "capabilities": {"grid": {
                "implementation": implementation,
                "python": python,
                "controller_dir": controller_dir,
                "storage": {"state": storage},
                "settings": {"grid.name": "Test Grid"},
                "egress": {"grid-desks": ["127.0.0.1/32:*"]},
                "ports": {"mdns": false},
                "drain_timeout_ms": 5000
            }},
            "auth": {"legacy_jwt": {"enabled": true, "public_key_hex": public}},
            "error_profile": if compat { "legacy" } else { "a4" }
        })
    };
    std::fs::write(path, serde_json::to_vec_pretty(&cfg).unwrap()).unwrap();
}

async fn start(state: &Path, core_config: &Path, py: &Path, src: &Path) -> Controller {
    use std::os::unix::fs::PermissionsExt;
    let fixtures = state.with_extension("controller");
    std::fs::create_dir_all(&fixtures).unwrap();
    std::fs::copy(
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/edge_app.py"),
        fixtures.join("edge_app.py"),
    )
    .unwrap();
    // Ephemeral state for this test only, as in `tests/core_auth.rs`: the
    // controller directory owns its generated master key and JWT signing key.
    KeyStore::open(KeyPaths::for_controller(&fixtures), KeyStoreOptions::default())
        .expect("fixture key store");
    let seed = fixtures.join("jwt.seed");
    std::fs::write(&seed, SEED).unwrap();
    std::fs::set_permissions(&seed, std::fs::Permissions::from_mode(0o600)).unwrap();
    // The same values in every test of this binary (they share the process
    // environment). Clear operator overrides once before any test reads them.
    static ENV_INIT: Once = Once::new();
    ENV_INIT.call_once(|| {
        for k in [
            "OZMA_AUTH_PASSWORD_HASH",
            "OZMA_CONTROLLER_MASTER_KEY_FILE",
            "OZMA_CONTROLLER_KEY_PASSPHRASE_FILE",
            "OZMA_NODE_TOKEN_STORE",
            "OZMA_NODE_API_TOKEN",
            "OZMA_IDP",
        ] {
            std::env::remove_var(k);
        }
        std::env::set_var("OZMA_AUTH", "1");
        std::env::set_var("OZMA_AUTH_PASSWORD", "grid-test-password");
    });
    std::env::set_var("OZMA_JWT_KEY_FILE", &seed);
    let config = Config::try_parse_from([
        "ozma-controller".into(),
        "--listen".into(),
        "127.0.0.1:0".into(),
        "--state-dir".into(),
        state.display().to_string(),
        "--python".into(),
        py.display().to_string(),
        "--controller-dir".into(),
        fixtures.display().to_string(),
        "--capability-sdk".into(),
        src.display().to_string(),
        "--legacy-asgi-app".into(),
        "edge_app:app".into(),
        "--core-config".into(),
        core_config.display().to_string(),
        "--connect-timeout-secs".into(),
        "30".into(),
        "--stop-timeout-secs".into(),
        "5".into(),
    ])
    .unwrap();
    ozma_controller::start(config).await.expect("controller starts")
}

/// A Desk that answers its health check (`GET /api/v1/status`) with 200.
async fn stub_desk() -> u16 {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = l.local_addr().unwrap().port();
    tokio::spawn(async move {
        while let Ok((mut s, _)) = l.accept().await {
            tokio::spawn(async move {
                let mut buf = [0u8; 1024];
                let _ = s.read(&mut buf).await;
                let _ = s.write_all(b"HTTP/1.1 200 OK\r\ncontent-length: 2\r\nconnection: close\r\n\r\n{}").await;
            });
        }
    });
    port
}

fn client() -> reqwest::Client {
    reqwest::Client::builder().redirect(reqwest::redirect::Policy::none()).build().unwrap()
}

async fn send(c: &reqwest::Client, method: &str, url: &str, tok: Option<&str>, body: Option<Value>) -> (u16, Value) {
    let mut r = c.request(method.parse().unwrap(), url);
    if let Some(t) = tok {
        r = r.bearer_auth(t);
    }
    if let Some(b) = body {
        r = r.json(&b);
    }
    let resp = r.send().await.unwrap();
    let status = resp.status().as_u16();
    let text = resp.text().await.unwrap();
    (status, serde_json::from_str(&text).unwrap_or(Value::String(text)))
}

fn journal(state: &Path) -> Vec<Value> {
    std::fs::read_to_string(state.join("grid/owners.jsonl"))
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn grid_split_auth_and_switching() {
    let _serial = test_lock().lock().await;
    let Some((py, src)) = sdk() else {
        eprintln!("SKIP: Python SDK not found");
        return;
    };
    let grid_py = grid_python(&src);
    let dir = tempfile::tempdir().unwrap();
    let state = dir.path().join("state");
    let storage = dir.path().join("grid-storage");
    let cfg = dir.path().join("core.json");
    write_config(&cfg, "rust-inproc", &storage, grid_py.as_deref(), true);
    let controller = start(&state, &cfg, &py, &src).await;
    let base = format!("http://{}", controller.local_addr);
    let c = client();
    let (read, write) = (token(&["read"], "reader"), token(&["read", "write"], "writer"));

    // Served by the Rust grid in process; the settings lease gives the name.
    let (s, v) = send(&c, "GET", &format!("{base}/api/v1/grid/state"), Some(&read), None).await;
    assert_eq!((s, v["grid_name"].as_str()), (200, Some("Test Grid")), "{v}");
    // Legacy-compatible denial and missing credentials, answered at the edge.
    let desk = json!({"id": "d1", "host": "127.0.0.1", "port": stub_desk().await});
    let (s, v) = send(&c, "POST", &format!("{base}/api/v1/grid/desks"), Some(&read), Some(desk.clone())).await;
    assert_eq!((s, v.clone()), (403, json!({"detail": {"code": "insufficient_scope", "message": "Scope 'write' required"}})));
    let (s, v) = send(&c, "POST", &format!("{base}/api/v1/grid/desks"), None, Some(desk.clone())).await;
    assert_eq!((s, v), (401, json!({"error": "Authentication required", "auth_enabled": true})));
    let (s, _) = send(&c, "GET", &format!("{base}/api/v1/grid/state"), Some("not-a-jwt"), None).await;
    assert_eq!(s, 401);
    // Legacy rule: write alone does not grant read.
    let (s, _) = send(&c, "GET", &format!("{base}/api/v1/grid/state"), Some(&token(&["write"], "w")), None).await;
    assert_eq!(s, 403);
    let (s, v) = send(&c, "POST", &format!("{base}/api/v1/grid/desks"), Some(&write), Some(desk)).await;
    assert_eq!((s, v), (200, json!({"ok": true, "desk_id": "d1"})));
    // Other paths still reach the legacy capability: the core authenticated
    // the JWT, which never reaches it (the launcher puts a per-request
    // marker for the forwarded principal in its place, C1).
    let (s, v) = send(&c, "GET", &format!("{base}/echo"), Some(&read), None).await;
    assert_eq!(s, 200);
    let seen = v["authorization"][0].as_str().unwrap();
    assert!(seen.starts_with("Bearer ") && !seen.contains(&read), "{seen}");
    // Spoofed carrier headers never reach the grid.
    let r = c
        .get(format!("{base}/api/v1/grid/desks/d1"))
        .bearer_auth(&read)
        .header("x-ozma-legacy-client-host", "10.200.0.1")
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200);

    // Switch while a writer runs: every answer is committed or 503 at the
    // gate, and every committed write is in the state afterwards.
    let stop = Arc::new(AtomicBool::new(false));
    let writer = {
        let (c, base, write, stop) = (c.clone(), base.clone(), write.clone(), stop.clone());
        tokio::spawn(async move {
            let mut committed = Vec::new();
            let mut unavailable = 0;
            let mut i = 0;
            while !stop.load(Ordering::SeqCst) {
                i += 1;
                let body = json!({"mark_id": format!("m{i}"), "desk_id": "d1"});
                let (s, v) = send(&c, "POST", &format!("{base}/api/v1/grid/claims"), Some(&write), Some(body)).await;
                match s {
                    200 => committed.push(format!("m{i}")),
                    503 => {
                        assert_eq!(v, json!({"detail": "unavailable"}));
                        unavailable += 1;
                    }
                    other => panic!("claim m{i}: {other} {v}"),
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            (committed, unavailable)
        })
    };
    tokio::time::sleep(Duration::from_millis(200)).await;
    let reload = controller.reload_handle();
    let order: Vec<&str> = if grid_py.is_some() { vec!["python", "rust"] } else { vec![] };
    for imp in &order {
        write_config(&cfg, imp, &storage, grid_py.as_deref(), true);
        let report = reload.reload().await.unwrap();
        assert_eq!(report.switches["grid"].in_flight_left_after_drain, 0, "{report:?}");
        tokio::time::sleep(Duration::from_millis(300)).await;
        let (s, v) = send(&c, "GET", &format!("{base}/api/v1/grid/desks/d1"), Some(&read), None).await;
        assert_eq!((s, v["id"].as_str()), (200, Some("d1")), "after switching to {imp}: {v}");
    }
    stop.store(true, Ordering::SeqCst);
    let (committed, unavailable) = writer.await.unwrap();
    assert!(!committed.is_empty());
    let (_, claims) = send(&c, "GET", &format!("{base}/api/v1/grid/claims"), Some(&read), None).await;
    let held: Vec<&str> = claims["claims"].as_array().unwrap().iter().map(|c| c["mark_id"].as_str().unwrap()).collect();
    for m in &committed {
        assert!(held.contains(&m.as_str()), "committed claim {m} lost after the switches");
    }
    eprintln!("{} claims committed, {unavailable} answered 503 during switches", committed.len());

    // One live owner at every journalled step, none while switching.
    let entries = journal(&state);
    for e in &entries {
        let live = e["owners"]["live"].as_array().unwrap();
        assert!(live.len() <= 1, "two owners at {e}");
        if e["step"] == "drained" || e["step"] == "released" {
            assert!(e["owners"]["gate"].is_null(), "gate open at {e}");
        }
        if e["step"] == "released" {
            assert!(live.is_empty(), "owner left after release: {e}");
        }
    }
    assert!(entries.iter().filter(|e| e["step"] == "serving").count() > order.len());
    // The lease marker names the last owner.
    let marker: Value = serde_json::from_slice(&std::fs::read(storage.join(".ozma-lease.json")).unwrap()).unwrap();
    assert_eq!(marker["holder"], "rust");
    let epoch: u64 = std::fs::read_to_string(storage.join(".ozma-lease-epoch")).unwrap().trim().parse().unwrap();
    assert_eq!(epoch, marker["epoch"].as_u64().unwrap(), "A4.4 epoch record follows the marker");
    controller.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a4_error_bodies_without_legacy_compatibility() {
    let _serial = test_lock().lock().await;
    let Some((py, src)) = sdk() else {
        eprintln!("SKIP: Python SDK not found");
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let state = dir.path().join("state");
    let storage = dir.path().join("grid-storage");
    let cfg = dir.path().join("core.json");
    write_config(&cfg, "rust", &storage, None, false);
    let controller = start(&state, &cfg, &py, &src).await;
    let base = format!("http://{}", controller.local_addr);
    let c = client();
    let body = json!({"id": "d", "host": "h"});
    let (s, v) = send(&c, "POST", &format!("{base}/api/v1/grid/desks"), Some(&token(&["read"], "r")), Some(body.clone())).await;
    assert_eq!((s, v), (403, json!({"detail": "denied"})));
    let (s, v) = send(&c, "POST", &format!("{base}/api/v1/grid/desks"), None, Some(body)).await;
    assert_eq!((s, v), (401, json!({"detail": "unauthenticated"})));
    // The A4 scope hierarchy: write implies read.
    let (s, _) = send(&c, "GET", &format!("{base}/api/v1/grid/state"), Some(&token(&["write"], "w")), None).await;
    assert_eq!(s, 200);
    // A4.4 implicit HEAD: the GET route's status and headers, no body.
    let get = c.get(format!("{base}/api/v1/grid/state")).bearer_auth(token(&["read"], "r")).send().await.unwrap();
    let get_len = get.headers()["content-length"].clone();
    let r = c.head(format!("{base}/api/v1/grid/state")).bearer_auth(token(&["read"], "r")).send().await.unwrap();
    assert_eq!((r.status().as_u16(), r.headers()["content-length"].clone()), (200, get_len));
    assert!(r.bytes().await.unwrap().is_empty());
    // CORS at the edge: preflights answered there, simple responses get the policy's headers.
    let r = c
        .request(reqwest::Method::OPTIONS, format!("{base}/api/v1/grid/desks/d"))
        .header("origin", "http://example.test")
        .header("access-control-request-method", "PUT")
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 204);
    assert_eq!(r.headers()["access-control-allow-methods"], "GET, HEAD, PUT, DELETE");
    let r = c
        .request(reqwest::Method::OPTIONS, format!("{base}/api/v1/grid/desks/d"))
        .header("origin", "http://example.test")
        .header("access-control-request-method", "PATCH")
        .send()
        .await
        .unwrap();
    assert_eq!((r.status().as_u16(), r.headers().get("access-control-allow-origin")), (403, None));
    let r = c
        .get(format!("{base}/api/v1/grid/state"))
        .bearer_auth(token(&["read"], "r"))
        .header("origin", "http://example.test")
        .send()
        .await
        .unwrap();
    assert_eq!(r.headers()["access-control-allow-origin"], "*");
    controller.shutdown().await.unwrap();
}
