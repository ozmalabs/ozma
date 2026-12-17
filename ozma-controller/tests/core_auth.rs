// SPDX-License-Identifier: AGPL-3.0-only
//! `--core-auth` through the edge with a real Python worker serving
//! `tests/fixtures/core_auth_app.py`: the core authenticates, serves the
//! token and user routes, strips credentials and forwards principal and
//! scopes. Same Python requirements and SKIP rule as `tests/edge.rs`.
//!
//! One test per binary: the core reads its auth configuration from the
//! process environment (`OZMA_AUTH`, `OZMA_AUTH_PASSWORD`, `OZMA_NODE_API_TOKEN`),
//! as main.py does.

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use clap::Parser;
use futures_util::StreamExt;
use ozma_controller::{Config, Controller};
use ozma_controller_keystore::{KeyPaths, KeyStore, KeyStoreOptions};
use serde_json::{json, Value};

fn python() -> Option<(PathBuf, PathBuf)> {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../sdk-b2/python/ozma-capability");
    let py = std::env::var_os("OZMA_CAPABILITY_PYTHON")
        .map(PathBuf::from)
        .unwrap_or_else(|| root.join(".venv/bin/python"));
    let src = std::env::var_os("OZMA_CAPABILITY_PYTHON_SRC")
        .map(PathBuf::from)
        .unwrap_or_else(|| root.join("src"));
    let ok = py.exists()
        && src.exists()
        && std::process::Command::new(&py)
            .args(["-c", "import ozma_capability, fastapi"])
            .env("PYTHONPATH", &src)
            .status()
            .is_ok_and(|s| s.success());
    if !ok {
        eprintln!("SKIP: Python SDK with FastAPI not found ({})", py.display());
        return None;
    }
    Some((py, src))
}

async fn start(state: &Path, controller_dir: &Path) -> Option<Controller> {
    let (py, src) = python()?;
    std::fs::copy(
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/core_auth_app.py"),
        controller_dir.join("core_auth_app.py"),
    )
    .unwrap();
    let config = Config::try_parse_from([
        "ozma-controller".into(),
        "--listen".into(),
        "127.0.0.1:0".into(),
        "--state-dir".into(),
        state.display().to_string(),
        "--python".into(),
        py.display().to_string(),
        "--controller-dir".into(),
        controller_dir.display().to_string(),
        "--capability-sdk".into(),
        src.display().to_string(),
        "--legacy-asgi-app".into(),
        "core_auth_app:app".into(),
        "--core-auth".into(),
        "--connect-timeout-secs".into(),
        "30".into(),
        "--stop-timeout-secs".into(),
        "5".into(),
    ])
    .unwrap();
    Some(ozma_controller::start(config).await.expect("controller starts"))
}

async fn send(req: reqwest::RequestBuilder) -> (u16, Value) {
    let r = req.send().await.unwrap();
    let status = r.status().as_u16();
    (status, r.json().await.unwrap_or(Value::Null))
}

#[tokio::test(flavor = "multi_thread")]
async fn core_authenticates_and_forwards_identity() {
    std::env::set_var("OZMA_AUTH", "1");
    std::env::set_var("OZMA_AUTH_PASSWORD", "core-auth-test-pw");
    std::env::set_var("OZMA_NODE_API_TOKEN", "global-node-token");
    for k in ["OZMA_AUTH_PASSWORD_HASH", "OZMA_JWT_KEY_FILE", "OZMA_CONTROLLER_MASTER_KEY_FILE", "OZMA_CONTROLLER_KEY_PASSPHRASE_FILE", "OZMA_NODE_TOKEN_STORE", "OZMA_IDP"] {
        std::env::remove_var(k);
    }
    let state = tempfile::tempdir().unwrap();
    let ctl = tempfile::tempdir().unwrap();
    let legacy_keys = KeyStore::open(KeyPaths::for_controller(ctl.path()), KeyStoreOptions::default()).unwrap();
    let legacy_jwt_kid = legacy_keys.jwt().current_kid();
    drop(legacy_keys);
    let legacy_jwt_bytes = std::fs::read(ctl.path().join("state/controller-jwt.key")).unwrap();
    let legacy_users_path = ctl.path().join("users.json");
    let legacy_users = ozma_controller_auth::users::UserStore::open(&legacy_users_path);
    legacy_users.create_user("admin", "Admin", "core-auth-test-pw", "", "owner").unwrap();
    drop(legacy_users);
    let legacy_users_bytes = std::fs::read(&legacy_users_path).unwrap();
    let token_store = r#"{"nodes": {"n1": {"token": "node-tok-1"}}}"#;
    std::fs::write(ctl.path().join("node_tokens.json"), token_store).unwrap();
    let Some(controller) = start(state.path(), ctl.path()).await else { return };
    let base = format!("http://{}", controller.local_addr);
    let c = reqwest::Client::new();

    // Default JWT signing state moves into private core state; identity and
    // legacy source bytes remain stable for rollback.
    let mut core_key_paths = KeyPaths::for_controller(&state.path().join("core"));
    let core_master_path = ctl.path().join("state/controller-master.key");
    core_key_paths.master_key_file = Some(core_master_path.clone());
    let core_keys = KeyStore::open(core_key_paths.clone(), KeyStoreOptions::default()).unwrap();
    assert_eq!(core_keys.jwt().current_kid(), legacy_jwt_kid);
    assert_eq!(std::fs::read(&core_key_paths.jwt_key).unwrap(), legacy_jwt_bytes);
    assert_eq!(std::fs::read(ctl.path().join("state/controller-jwt.key")).unwrap(), legacy_jwt_bytes);
    assert!(controller.worker_log.exists());
    let users_path = state.path().join("core/users.json");
    let users_bytes = std::fs::read(&users_path).unwrap();
    assert_eq!(users_bytes, legacy_users_bytes, "existing user records import byte-for-byte");
    let users: Value = serde_json::from_slice(&users_bytes).unwrap();
    assert_eq!(users["users"][0]["username"], "admin");
    assert_eq!(std::fs::read(&legacy_users_path).unwrap(), legacy_users_bytes, "legacy users remain intact for rollback");
    assert_eq!(std::fs::metadata(users_path).unwrap().permissions().mode() & 0o777, 0o600);

    // Core routes.
    let (s, b) = send(c.post(format!("{base}/api/v1/auth/token")).json(&json!({"password": "core-auth-test-pw"}))).await;
    assert_eq!(s, 200);
    let admin = b["token"].as_str().unwrap().to_string();
    assert_eq!(send(c.post(format!("{base}/api/v1/auth/token")).json(&json!({"password": "x"}))).await.0, 401);
    let (s, b) = send(c.get(format!("{base}/api/v1/users")).bearer_auth(&admin)).await;
    assert_eq!((s, b["users"].as_array().map(Vec::len)), (200, Some(1)));

    // Legacy routes: 401 from the core; with a token the app sees the
    // principal and scopes and never the JWT.
    let (s, b) = send(c.get(format!("{base}/echo"))).await;
    assert_eq!((s, b), (401, json!({"error": "Authentication required", "auth_enabled": true})));
    let (s, b) = send(c.get(format!("{base}/echo?x=1")).bearer_auth(&admin).header("cookie", "a=b")).await;
    assert_eq!(s, 200);
    assert_eq!(b["principal"], json!({"kind": "user", "id": "admin"}));
    assert_eq!(b["scopes"], json!(["read", "write", "admin"]));
    let auth_seen = b["authorization"][0].as_str().unwrap();
    assert!(auth_seen.starts_with("Bearer ") && !auth_seen.contains(&admin), "JWT never reaches the capability");
    assert_eq!(b["cookie"], Value::Null);
    assert_eq!(b["carriers"], json!([]));
    assert_eq!(b["jwt_key_file"], core_key_paths.jwt_key.to_string_lossy().as_ref(), "legacy worker shares core JWT verification key");
    assert_eq!(b["users_file"], state.path().join("core/users.json").to_string_lossy().as_ref(), "legacy worker shares core user store");
    assert_eq!(b["mesh_registry"], ctl.path().join("mesh_registry.json").to_string_lossy().as_ref());
    assert_eq!(b["key_data_dir"], ctl.path().join("key_data").to_string_lossy().as_ref());
    // Public route: no principal; the edge strips the supplied credential.
    let (s, b) = send(c.get(format!("{base}/health")).bearer_auth(&admin)).await;
    assert_eq!((s, &b["principal"], &b["authorization"]), (200, &Value::Null, &json!([])));

    // D6 and D3 through the core's user routes and the legacy write route.
    let (s, milo) = send(c.post(format!("{base}/api/v1/users")).bearer_auth(&admin).json(&json!({"username": "milo", "password": "m-1"}))).await;
    assert_eq!(s, 200);
    let mid = milo["id"].as_str().unwrap();
    let (_, b) = send(c.post(format!("{base}/api/v1/auth/token")).json(&json!({"username": "milo", "password": "m-1"}))).await;
    let member = b["token"].as_str().unwrap().to_string();
    let (_, listed) = send(c.get(format!("{base}/api/v1/users")).bearer_auth(&admin)).await;
    let admin_id = listed["users"].as_array().unwrap().iter().find(|u| u["username"] == "admin").unwrap()["id"].as_str().unwrap();
    // A non-admin principal cannot delete another user's account; verify both
    // recipient state and continued usability of the target's credential.
    let (s, denied_delete) = send(c.delete(format!("{base}/api/v1/users/{admin_id}")).bearer_auth(&member)).await;
    assert_eq!(s, 403, "non-admin cannot delete another user: {denied_delete}");
    let (s, admin_view) = send(c.get(format!("{base}/api/v1/users/{admin_id}")).bearer_auth(&admin)).await;
    assert_eq!((s, admin_view["username"].as_str()), (200, Some("admin")), "denied deletion leaves recipient unchanged");
    assert_eq!(send(c.get(format!("{base}/echo")).bearer_auth(&admin)).await.0, 200, "recipient's existing credential remains usable");
    // Contrast the permitted self-target with the same principal targeting
    // another user: deny before mutation and leave that recipient unchanged.
    let (s, b) = send(c.put(format!("{base}/api/v1/users/{admin_id}")).bearer_auth(&member).json(&json!({"display_name": "Hijacked"}))).await;
    assert_eq!((s, b["detail"].as_str()), (403, Some("Cannot modify other users")));
    let (s, admin_view) = send(c.get(format!("{base}/api/v1/users/{admin_id}")).bearer_auth(&admin)).await;
    assert_eq!((s, admin_view["display_name"].as_str()), (200, Some("Admin")));
    let (s, b) = send(c.put(format!("{base}/api/v1/users/{mid}")).bearer_auth(&member).json(&json!({"display_name": "Milo M"}))).await;
    assert_eq!((s, b["display_name"].as_str()), (200, Some("Milo M")), "D6: self-update");
    let (s, b) = send(c.get(format!("{base}/api/v1/pairing")).bearer_auth(&member)).await;
    assert_eq!((s, b["detail"]["code"].as_str()), (403, Some("insufficient_scope")));
    assert_eq!(send(c.post(format!("{base}/echo")).bearer_auth(&member)).await.0, 200);
    assert_eq!(send(c.put(format!("{base}/api/v1/users/{mid}")).bearer_auth(&admin).json(&json!({"role": "guest"}))).await.0, 200);
    let (s, b) = send(c.post(format!("{base}/echo")).bearer_auth(&member)).await;
    assert_eq!((s, b["detail"]["code"].as_str()), (403, Some("insufficient_scope")), "D3: demotion applies at once");
    assert_eq!(send(c.delete(format!("{base}/api/v1/users/{mid}")).bearer_auth(&admin)).await.0, 200);
    assert_eq!(send(c.get(format!("{base}/echo")).bearer_auth(&member)).await.0, 401, "D3: deleted user");

    // The compatibility mirror remains enabled by default until C6 turns it off.
    let (s, registered) = send(c.post(format!("{base}/api/v1/nodes/register")).json(&json!({
        "id": "core-auth-new._ozma._udp.local.", "host": "192.0.2.33", "port": 7331,
        "protocol": {"major": 1, "minor": 0}, "proto": "1", "proto_major": "1", "proto_minor": "0",
        "role": "compute", "hw": "core-auth-test", "fw": "1", "cap": "hid",
        "mesh_transports": [], "api_port": "7382", "quic_port": "7384", "machine_class": "workstation",
        "capture_device": "", "display_outputs": "[]", "pci_devices": "[]",
    }))).await;
    assert_eq!(s, 200, "{registered}");
    assert!(registered["node_enrollment_token"].as_str().is_some());
    let mirrored: Value = serde_json::from_slice(&std::fs::read(ctl.path().join("node_tokens.json")).unwrap()).unwrap();
    assert_eq!(mirrored["nodes"]["n1"]["token"], "node-tok-1");
    assert_eq!(mirrored["nodes"]["core-auth-new._ozma._udp.local."]["token"], registered["node_enrollment_token"]);

    // Node credentials on a node-credential route only.
    let (s, b) = send(c.post(format!("{base}/api/v1/turn/credentials")).bearer_auth("node-tok-1")).await;
    assert_eq!((s, b["principal"].clone()), (200, json!({"kind": "node", "id": "n1"})));
    let (_, b) = send(c.get(format!("{base}/api/v1/turn/credentials")).bearer_auth("global-node-token")).await;
    assert_eq!(b["principal"], json!({"kind": "node", "id": "controller"}));
    let (s, b) = send(c.post(format!("{base}/api/v1/turn/credentials"))).await;
    assert_eq!((s, b["detail"]["code"].as_str()), (401, Some("mesh_node_token_required")));
    assert_eq!(send(c.get(format!("{base}/echo")).bearer_auth("node-tok-1")).await.0, 401);

    // A capability credential is checked by its recipient, not accepted as a
    // user identity. A user JWT reaches this handler but has no enrollment
    // effect; the dedicated one-time token succeeds exactly once.
    let (s, denied) = send(c.post(format!("{base}/api/v1/mesh/ca/enroll")).bearer_auth(&admin)).await;
    assert_eq!((s, denied["detail"].as_str()), (401, Some("Invalid enrollment credential")));
    let (s, accepted) = send(c.post(format!("{base}/api/v1/mesh/ca/enroll")).bearer_auth("one-time-enroll")).await;
    assert_eq!((s, accepted["authorization"].clone(), accepted["principal"].clone(), accepted["enrollments"].as_u64()), (200, json!(["Bearer one-time-enroll"]), Value::Null, Some(1)));

    // EDGE-WS-AUTH: ?token= checked at the upgrade and removed.
    let url = format!("ws://{}/api/v1/events", controller.local_addr);
    assert!(tokio_tungstenite::connect_async(url.clone()).await.is_err(), "no token: upgrade refused");
    let (mut ws, _) = tokio_tungstenite::connect_async(format!("{url}?a=1&token={admin}")).await.unwrap();
    let msg = ws.next().await.unwrap().unwrap();
    let first: Value = serde_json::from_str(msg.to_text().unwrap()).unwrap_or_else(|e| panic!("{e}: {msg:?}; worker log: {}", std::fs::read_to_string(&controller.worker_log).unwrap_or_default()));
    assert_eq!(first["principal"], json!({"kind": "user", "id": "admin"}));
    assert!(!first["query"].as_str().unwrap().contains(&admin));

    controller.shutdown().await.unwrap();
}
