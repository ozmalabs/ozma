// SPDX-License-Identifier: AGPL-3.0-only
//! The controller edge in front of a real Python worker: the launcher in
//! `legacy/` serving `tests/fixtures/edge_app.py` (FastAPI) through the
//! `ozma_capability` SDK, started by the core's process launcher.
//!
//! Python is `$OZMA_CAPABILITY_PYTHON` (needs FastAPI) or the sdk-b2 venv
//! next to this worktree; the SDK source is `$OZMA_CAPABILITY_PYTHON_SRC`
//! or `../../sdk-b2/python/ozma-capability/src`. The tests print SKIP and
//! pass when either is missing. They listen on an ephemeral loopback port.
//!
//! The core authenticates every request (C1, the default since INT-1); this
//! binary runs with `OZMA_AUTH` unset, so auth is disabled and every caller
//! is the `auth-disabled` user principal. The controller directory is a
//! temporary copy of `tests/fixtures`: the core keeps its key store and
//! node registry state there and under `--state-dir`.

use std::path::PathBuf;
use std::sync::Once;
use std::time::{Duration, Instant};

use clap::Parser;
use futures_util::{SinkExt, StreamExt};
use ozma_controller::{Config, Controller};
use ozma_controller_keystore::{KeyPaths, KeyStore, KeyStoreOptions};
use serde_json::Value;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::Message;

fn python() -> Option<(PathBuf, PathBuf)> {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../sdk-b2/python/ozma-capability");
    let py = std::env::var_os("OZMA_CAPABILITY_PYTHON")
        .map(PathBuf::from)
        .unwrap_or_else(|| root.join(".venv/bin/python"));
    let src = std::env::var_os("OZMA_CAPABILITY_PYTHON_SRC")
        .map(PathBuf::from)
        .unwrap_or_else(|| root.join("src"));
    if !py.exists() || !src.exists() {
        eprintln!("SKIP: Python SDK not found (python {}, src {})", py.display(), src.display());
        return None;
    }
    let ok = std::process::Command::new(&py)
        .args(["-c", "import ozma_capability, fastapi"])
        .env("PYTHONPATH", &src)
        .status()
        .is_ok_and(|s| s.success());
    if !ok {
        eprintln!("SKIP: {} cannot import ozma_capability and fastapi", py.display());
        return None;
    }
    Some((py, src))
}

async fn start(state: &std::path::Path) -> Option<Controller> {
    let (py, src) = python()?;
    let fixtures = state.join("controller");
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
    // Clear operator overrides once before any test reads the shared process
    // environment; this binary never sets them afterwards.
    static ENV_INIT: Once = Once::new();
    ENV_INIT.call_once(|| {
        for k in [
            "OZMA_AUTH",
            "OZMA_AUTH_PASSWORD",
            "OZMA_AUTH_PASSWORD_HASH",
            "OZMA_JWT_KEY_FILE",
            "OZMA_CONTROLLER_MASTER_KEY_FILE",
            "OZMA_CONTROLLER_KEY_PASSPHRASE_FILE",
            "OZMA_NODE_TOKEN_STORE",
            "OZMA_NODE_API_TOKEN",
            "OZMA_IDP",
        ] {
            std::env::remove_var(k);
        }
    });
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
        "--connect-timeout-secs".into(),
        "30".into(),
        "--stop-timeout-secs".into(),
        "5".into(),
    ])
    .unwrap();
    Some(ozma_controller::start(config).await.expect("controller starts"))
}

fn client() -> reqwest::Client {
    reqwest::Client::builder().redirect(reqwest::redirect::Policy::none()).build().unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn http_through_the_edge() {
    let state = tempfile::tempdir().unwrap();
    let Some(controller) = start(state.path()).await else { return };
    let base = format!("http://{}", controller.local_addr);
    let c = client();

    // The client address reaches the app; credentials never do (the core
    // authenticates and the host strips them: no pass-through since INT-1),
    // and neither do forged carriers. The app's set-cookie still comes back.
    let r = c
        .get(format!("{base}/echo?a=1&b=%20"))
        .header("authorization", "Bearer tok")
        .header("cookie", "k=v")
        .header("x-ozma-legacy-client-host", "10.99.0.1")
        .header("x-ozma-legacy-credential-authorization", "Bearer forged")
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200);
    assert!(r.headers().get_all("set-cookie").iter().any(|v| v.to_str().unwrap().starts_with("session=abc")));
    let v: Value = r.json().await.unwrap();
    assert_eq!(v["authorization"], serde_json::json!([]));
    assert_eq!(v["cookie"], Value::Null);
    assert_eq!(v["client"][0], "127.0.0.1");
    assert!(v["client"][1].as_u64().unwrap() > 0);
    assert_eq!(v["server"][1].as_u64().unwrap(), u64::from(controller.local_addr.port()));
    assert_eq!(v["carriers"], serde_json::json!([]), "carriers removed before the app");
    assert_eq!(v["query"], "a=1&b=%20");
    assert_eq!(v["lifespan"], true, "startup handlers ran on register");

    // Paths no template matches go through the raw-path tunnel.
    let v: Value = c.get(format!("{base}/?q=1")).send().await.unwrap().json().await.unwrap();
    assert_eq!((v["path"].as_str(), v["raw_path"].as_str(), v["query"].as_str()), (Some("/"), Some("/"), Some("q=1")));
    let v: Value = c.get(format!("{base}/ui/")).send().await.unwrap().json().await.unwrap();
    assert_eq!(v["path"], "/ui/");
    let v: Value = c.get(format!("{base}/items/a%20b")).send().await.unwrap().json().await.unwrap();
    assert_eq!((v["item"].as_str(), v["raw_path"].as_str()), (Some("a b"), Some("/items/a%20b")));
    // FastAPI's own 404 and redirect come back unchanged.
    let r = c.get(format!("{base}/nope")).send().await.unwrap();
    assert_eq!(r.status(), 404);
    assert_eq!(r.json::<Value>().await.unwrap()["detail"], "Not Found");
    let r = c.get(format!("{base}/ui")).send().await.unwrap();
    assert_eq!(r.status(), 307);
    // HEAD on a legacy route: the app's answer without a body (the SDK's
    // A4.5 HEAD rule with the launcher dropping content-length for the A4.4
    // host), not a 502.
    // (FastAPI answers 405 for HEAD on a GET-only route, as uvicorn would.)
    let r = c.head(format!("{base}/echo")).send().await.unwrap();
    assert_eq!(r.status(), 405);
    assert!(r.bytes().await.unwrap().is_empty());
    assert_eq!(c.head(format!("{base}/nope")).send().await.unwrap().status(), 404);
    // The tunnel paths are the core's.
    assert_eq!(c.get(format!("{base}/_ozma/legacy/http")).send().await.unwrap().status(), 404);

    // Bodies: inline, streamed both ways.
    let small = c.post(format!("{base}/echo")).body("hello").send().await.unwrap();
    assert_eq!(small.status(), 201);
    assert_eq!(small.bytes().await.unwrap(), "hello");
    let large = vec![7u8; 200_000];
    let r = c.post(format!("{base}/echo")).body(large.clone()).send().await.unwrap();
    assert_eq!(r.bytes().await.unwrap().as_ref(), large.as_slice());
    assert_eq!(c.get(format!("{base}/big")).send().await.unwrap().bytes().await.unwrap().len(), 100_000);

    // A slow stream arrives as written, not held back until it ends.
    let started = Instant::now();
    let mut r = c.get(format!("{base}/stream")).send().await.unwrap();
    let first = r.chunk().await.unwrap().unwrap();
    assert_eq!(first.as_ref(), b"data: 0\n\n");
    assert!(started.elapsed() < Duration::from_millis(900), "first event after {:?}", started.elapsed());
    let mut rest = Vec::new();
    while let Some(chunk) = r.chunk().await.unwrap() {
        rest.extend_from_slice(&chunk);
    }
    assert_eq!(rest, b"data: 1\n\ndata: 2\n\n");

    controller.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn websocket_through_the_edge() {
    let state = tempfile::tempdir().unwrap();
    let Some(controller) = start(state.path()).await else { return };
    let url = format!("ws://{}/ws/alpha?x=1", controller.local_addr);
    let mut request = url.clone().into_client_request().unwrap();
    request.headers_mut().insert("sec-websocket-protocol", "echo.v1".parse().unwrap());
    request.headers_mut().insert("cookie", "k=v".parse().unwrap());
    let (mut ws, response) = tokio_tungstenite::connect_async(request).await.unwrap();
    assert_eq!(response.headers()["sec-websocket-protocol"], "echo.v1");
    let hello: Value = match ws.next().await.unwrap().unwrap() {
        Message::Text(t) => serde_json::from_str(&t).unwrap(),
        m => panic!("unexpected {m:?}"),
    };
    assert_eq!(hello["name"], "alpha");
    assert_eq!(hello["path"], "/ws/alpha");
    assert_eq!(hello["client"][0], "127.0.0.1");
    assert_eq!(hello["cookie"], Value::Null, "credentials never reach the capability");
    ws.send(Message::Text("ping".into())).await.unwrap();
    assert_eq!(ws.next().await.unwrap().unwrap(), Message::Text("echo:ping".into()));
    ws.send(Message::Text("bye".into())).await.unwrap();
    match ws.next().await.unwrap().unwrap() {
        Message::Close(Some(frame)) => assert_eq!(u16::from(frame.code), 1000),
        m => panic!("unexpected {m:?}"),
    }

    // Closed before accept: 403, as uvicorn answers.
    let denied = tokio_tungstenite::connect_async(format!("ws://{}/ws/beta?deny=1", controller.local_addr)).await;
    match denied {
        Err(tokio_tungstenite::tungstenite::Error::Http(r)) => assert_eq!(r.status(), 403),
        other => panic!("expected 403, got {other:?}"),
    }
    controller.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn signed_manifest_and_key_files_are_private() {
    use std::os::unix::fs::PermissionsExt;
    let state = tempfile::tempdir().unwrap();
    let Some(controller) = start(state.path()).await else { return };
    for f in ["keys/dev-manifest-signing.seed", "legacy/manifest.json", "legacy/ozma_legacy_capability.py"] {
        let mode = std::fs::metadata(state.path().join(f)).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "{f}");
    }
    let doc: Value = serde_json::from_slice(&std::fs::read(state.path().join("legacy/manifest.json")).unwrap()).unwrap();
    assert_eq!(doc["manifest"]["id"], "legacy");
    assert_eq!(doc["signatures"][0]["algorithm"], "ml-dsa-65");
    assert_eq!(doc["manifest"]["artifact_sha256"], ozma_controller::legacy::launcher_digest());
    let status = controller.supervisor.status("legacy").unwrap();
    assert_eq!(status.restarts, 0, "started without a restart (SDK hello race worked around)");
    controller.shutdown().await.unwrap();
    assert!(!state.path().join("run/capability.sock").exists(), "socket removed at shutdown");
}

#[tokio::test(flavor = "multi_thread")]
async fn crashed_worker_is_restarted_by_the_supervisor() {
    let state = tempfile::tempdir().unwrap();
    let Some(controller) = start(state.path()).await else { return };
    let base = format!("http://{}", controller.local_addr);
    let c = client();
    let first = controller.supervisor.status("legacy").unwrap();
    let _ = c.post(format!("{base}/crash")).send().await;
    let deadline = Instant::now() + Duration::from_secs(60);
    let mut saw_unavailable = false;
    loop {
        assert!(Instant::now() < deadline, "not served again within 60 s");
        let status = controller.supervisor.status("legacy").unwrap();
        match c.get(format!("{base}/echo")).send().await {
            Ok(r) if r.status() == 200 && status.generation != first.generation => break,
            Ok(r) if r.status() == 503 => saw_unavailable = true,
            _ => {}
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let status = controller.supervisor.status("legacy").unwrap();
    assert_eq!(status.restarts, 1);
    assert!(status.generation > first.generation);
    eprintln!("503 seen while restarting: {saw_unavailable}");
    controller.shutdown().await.unwrap();
}
