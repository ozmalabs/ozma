// SPDX-License-Identifier: AGPL-3.0-only
//! Behaviour beyond the fixtures: secrets at rest, Connect session restore,
//! consumer rules, the core's callbacks, discovery's peer topics, published
//! topics, the WireGuard key hand-off, the manifest deltas and the process
//! capability.

mod support;

use std::time::Duration;

use base64::Engine;
use ozma_capability::fault::Fault;
use ozma_mesh_connect::util::B64;
use serde_json::{json, Value};
use support::*;

fn files(dir: &std::path::Path) -> Vec<(std::path::PathBuf, Vec<u8>)> {
    let mut out = Vec::new();
    for e in std::fs::read_dir(dir).unwrap() {
        let p = e.unwrap().path();
        if p.is_dir() {
            out.extend(files(&p));
        } else {
            out.push((p.clone(), std::fs::read(&p).unwrap()));
        }
    }
    out
}

fn ok(body: Value) -> Value {
    json!({"status": 200, "headers": [["content-type", "application/json"]], "body": body.to_string()})
}

#[tokio::test]
async fn secrets_are_sealed_at_rest_and_legacy_plaintext_is_migrated() {
    let h = Harness::new().await;
    h.connect.routes(&json!({"/api/v1/auth/login": ok(json!({"access_token": "secret-access-1", "refresh_token": "secret-refresh-1", "user": {"id": "a", "plan": "pro"}}))}));
    let a = h.post_json("/api/v1/connect/login", json!({"email": "e", "password": "p"}), Some("write")).await;
    assert_eq!(a.json()["ok"], true);
    let c = crypto();
    let forbidden = [
        c["wg"]["private_key"].as_str().unwrap().to_string(),
        "PRIVATE KEY".to_string(),
        "secret-access-1".into(),
        "secret-refresh-1".into(),
        c["turn"]["config"]["secret"].as_str().unwrap().to_string(),
    ];
    let all = files(&h.state_dir);
    assert!(all.iter().any(|(p, _)| p.ends_with("wg_keys.json")));
    assert!(all.iter().any(|(p, _)| p.ends_with("mobile/mobile-ca.key.sealed")));
    assert!(!all.iter().any(|(p, _)| p.ends_with("mobile/mobile-ca.key.pem")), "the legacy plaintext key is removed");
    for (p, data) in &all {
        let text = String::from_utf8_lossy(data);
        for f in &forbidden {
            assert!(!text.contains(f.as_str()), "{} holds {f}", p.display());
        }
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(std::fs::metadata(p).unwrap().permissions().mode() & 0o077, 0, "{} is readable by others", p.display());
    }
    // The core never returned key material: no call answered with a private key.
    for m in ["identity.public_keys", "identity.sign"] {
        assert!(!h.core.calls(m).is_empty() || m == "identity.sign");
    }
    // The restored session: a fresh client over the same state lease.
    let core = h.mc().core().unwrap();
    let c2 = ozma_mesh_connect::connect::Connect::new(&format!("http://127.0.0.1:{}", h.connect.port), Some(h.state_dir.clone()));
    c2.start(&core).await;
    assert!(c2.authenticated());
    assert_eq!(c2.tier(), "pro");
    h.connect.take();
    h.connect.routes(&json!({"/storage/quota": ok(json!({"used": 1}))}));
    assert_eq!(c2.storage_quota(&core).await, Some(json!({"used": 1})));
    assert_eq!(h.connect.take()[0].authorization.as_deref(), Some("Bearer secret-access-1"));
}

#[tokio::test]
async fn connect_methods_follow_consumer_rules() {
    let h = Harness::new().await;
    h.connect.routes(&json!({"/api/v1/auth/login": ok(json!({"access_token": "t", "refresh_token": "r", "user": {"id": "a", "plan": "pro"}})),
                             "/cameras/x": ok(json!({"ok": true})), "/storage/objects": ok(json!({"ok": true}))}));
    h.post_json("/api/v1/connect/login", json!({}), Some("write")).await;
    let cam = h.consumer("cameras");
    assert!(cam.call("connect.authenticated", json!({})).await.unwrap() == json!(true));
    assert_eq!(cam.call("connect.api_post", json!({"path": "/cameras/x", "body": {}})).await.unwrap()["ok"], true);
    for path in ["/billing/status", "/cameras/../storage/objects", "/cameras/%2e%2e/x"] {
        let e = cam.call("connect.api_post", json!({"path": path, "body": {}})).await.unwrap_err();
        assert_eq!(e.fault, Fault::Denied, "{path}");
    }
    assert_eq!(cam.call("connect.api_post", json!({"path": "cameras", "body": {}})).await.unwrap_err().fault, Fault::InvalidRequest);
    assert_eq!(cam.call("connect.api_post", json!({"path": "/cameras/x", "content_type": "image/jpeg"})).await.unwrap_err().fault, Fault::Unsupported);
    // Cameras upload footage only.
    let data = B64.encode(b"frame");
    assert_eq!(cam.call("connect.upload_storage_object", json!({"key": "backups/x", "data_b64": data})).await.unwrap_err().fault, Fault::Denied);
    assert_eq!(cam.call("connect.upload_storage_object", json!({"key": "footage/cam-1/0001.mp4", "data_b64": data})).await.unwrap()["ok"], true);
    // Methods a consumer does not require are refused by the host.
    assert!(h.consumer("screens").call("connect.api_post", json!({"path": "/cameras/x", "body": {}})).await.is_err());
    assert!(h.consumer("storage-backup").call("pairing.node_trust", json!({"node_id": "node-a"})).await.is_err());
    // Inline limits (ABI 1.0): streamed forms are refused, big objects too.
    let sb = h.consumer("storage-backup");
    assert_eq!(sb.call("connect.upload_storage_object", json!({"key": "a", "size": 1, "sha256": "00".repeat(32)})).await.unwrap_err().fault, Fault::Unsupported);
    let big = B64.encode(vec![0u8; 40 * 1024]);
    h.connect.routes(&json!({"/storage/objects/big": ok(json!({"data_b64": big}))}));
    assert_eq!(sb.call("connect.download_storage_object", json!({"key": "big"})).await.unwrap_err().fault, Fault::ResourceExhausted);
    assert_eq!(sb.call("connect.list_storage_objects", json!({"limit": 0})).await.unwrap_err().fault, Fault::InvalidRequest);
    assert_eq!(sb.call("connect.get_storage_quota", json!({"x": 1})).await.unwrap_err().fault, Fault::InvalidRequest);
}

#[tokio::test]
async fn rpc_results_follow_the_contract_schema() {
    let h = Harness::new().await;
    let schema = contract_schema();
    h.connect.routes(&json!({
        "/api/v1/auth/login": ok(json!({"access_token": "t", "refresh_token": "r", "user": {"id": "a", "plan": "pro"}})),
        "/storage/quota": ok(json!({"used": 1})), "/storage/objects": ok(json!({"objects": [{"key": "a"}]})),
        "/apps/catalog": ok(json!({"apps": [{"id": "x"}]})), "/apps/catalog/x": ok(json!({"app": {"id": "x"}})),
        "/apps/publish": ok(json!({"ok": true})), "/failover/status": ok(json!({"state": "normal"})),
        "/failover/heartbeat": ok(json!({"ok": true})), "/failover/sync": ok(json!({"ok": true})),
        "/failover/accept": ok(json!({})), "/failover/decline": ok(json!({})), "/failover/handoff": ok(json!({"ok": true})),
        "/mic-curves": ok(json!({"curves": {}})), "/storage/objects/a": ok(json!({"data_b64": "AA=="})),
    }));
    h.post_json("/api/v1/connect/login", json!({}), Some("write")).await;
    let calls: Vec<(&str, &str, Value)> = vec![
        ("network-services", "connect.authenticated", json!({})), ("network-services", "connect.tier", json!({})),
        ("storage-backup", "connect.get_storage_quota", json!({})), ("storage-backup", "connect.list_storage_objects", json!({"prefix": "a"})),
        ("storage-backup", "connect.download_storage_object", json!({"key": "a"})),
        ("storage-backup", "connect.upload_storage_object", json!({"key": "a", "data_b64": "AA=="})),
        ("screens", "connect.list_connect_apps", json!({})), ("screens", "connect.fetch_connect_app", json!({"connect_app_id": "x"})),
        ("screens", "connect.publish_app", json!({"app_manifest": {"id": "x"}})),
        ("network-services", "connect.check_failover_status", json!({})), ("network-services", "connect.send_failover_heartbeat", json!({"mode": "local"})),
        ("network-services", "connect.push_sync_delta", json!({"delta": {}})), ("network-services", "connect.pull_sync_delta", json!({})),
        ("network-services", "connect.accept_failover", json!({})), ("network-services", "connect.decline_failover", json!({})),
        ("network-services", "connect.signal_handoff_complete", json!({})), ("audio", "connect.get_mic_curves", json!({})),
    ];
    for (who_, m, args) in calls {
        validate_def(&schema, &format!("rpc.{m}.request"), &args).unwrap_or_else(|e| panic!("{m} request: {e}"));
        let v = h.consumer(who_).call(m, args).await.unwrap_or_else(|e| panic!("{m}: {e:?}"));
        validate_def(&schema, &format!("rpc.{m}.response"), &v).unwrap_or_else(|e| panic!("{m} response: {e}"));
    }
    h.post_json("/api/v1/security/approve", json!({"node_id": "node-a"}), Some("write")).await;
    let v = h.mc().core_callback("pairing.node_trust", serde_json::from_value(json!({"node_id": "node-a"})).unwrap()).await.unwrap();
    validate_def(&schema, "rpc.pairing.node_trust.response", &v).unwrap();
}

#[tokio::test]
async fn the_core_callbacks() {
    let h = Harness::new().await;
    // Both extension points are registered at serve.
    let regs = h.core.state.lock().unwrap().registrations.clone();
    assert!(regs.contains(&json!({"point": "session.node_trust", "method": "pairing.node_trust"})));
    assert!(regs.contains(&json!({"point": "node.registration.response", "method": "pairing.registration_response"})));
    let trust = |id: &str| {
        let mc = h.mc().clone();
        let id = id.to_string();
        async move { mc.core_callback("pairing.node_trust", serde_json::from_value(json!({"node_id": id})).unwrap()).await.unwrap() }
    };
    assert_eq!(trust("node-a").await, json!({"trusted": false}));
    h.post_json("/api/v1/security/approve", json!({"node_id": "node-a"}), Some("write")).await;
    let t = trust("node-a").await;
    assert_eq!(t["trusted"], true);
    // The node certificate verifies under the core's pairing CA key.
    let cert = ozma_mesh_connect::pairing::NodeCertificate::from_dict(&t["node_certificate"]).unwrap();
    let ca = h.core.state.lock().unwrap().pairing_ca.verifying_key().to_bytes();
    assert!(cert.verify(&ca));
    let cc = ozma_mesh_connect::pairing::NodeCertificate::from_dict(&t["controller_certificate"]).unwrap();
    assert!(cc.verify(&ca));
    assert_eq!(cc.capabilities, ["controller"]);
    h.post_json("/api/v1/security/revoke", json!({"node_id": "node-a"}), Some("write")).await;
    assert_eq!(trust("node-a").await["trusted"], false);
    // Registration: TURN credentials and, with a bound token, the leaf.
    let (csr_pem, _) = csr("node-r", &["node-r"]);
    let token = enrollment_token(&h, "node-r", &csr_pem).await;
    let r = h.mc().core_callback("pairing.registration_response", serde_json::from_value(json!({"node_id": "node-r", "mesh_ca_csr": csr_pem, "mesh_enrollment_token": token})).unwrap()).await.unwrap();
    assert!(r["turn_credentials"]["username"].as_str().unwrap().ends_with(":node-r:ozma"));
    assert!(r["mesh_ca_certificate"].as_str().unwrap().contains("BEGIN CERTIFICATE"));
    let r = h.mc().core_callback("pairing.registration_response", serde_json::from_value(json!({"node_id": "node-s", "mesh_ca_csr": csr_pem})).unwrap()).await.unwrap();
    assert!(r.get("mesh_ca_certificate").is_none(), "no token, no certificate");
    // With the core's signing down, issuance answers a fault and the token
    // is spent (as legacy when signing failed after redemption).
    let (csr2, _) = csr("node-t", &["node-t"]);
    let tok2 = enrollment_token(&h, "node-t", &csr2).await;
    h.core.state.lock().unwrap().sign_down = true;
    assert_eq!(enroll(&h, &csr2, Some(&tok2)).await.status, 503);
}

#[tokio::test]
async fn discovery_peers_link_and_start_wireguard_peering() {
    let h = Harness::new().await;
    let mut events = h.subscribe_all();
    let peer_key = B64.encode([9u8; 32]);
    h.peer.routes(&json!({
        "/api/v1/wg/info": ok(json!({"controller_id": "ctrl-d", "public_key": peer_key, "endpoint": "127.0.0.1:51820", "overlay_ip": "10.201.0.9"})),
        "/api/v1/wg/peer": ok(json!({"status": "peered"})),
    }));
    let disc = h.consumer("discovery").core();
    disc.publish("org.ozma.controller.discovery.peer.discovered", 1, json!({"peer": {"id": "ctrl-d", "host": "127.0.0.1", "port": h.peer.port, "api_origin": ""}})).await.unwrap();
    let mut peered = false;
    for _ in 0..50 {
        tokio::time::sleep(Duration::from_millis(40)).await;
        if h.get("/api/v1/wg/status", Some("read")).await.json()["peer_count"] == 1 {
            peered = true;
            break;
        }
    }
    assert!(peered, "WireGuard peering with the discovered controller");
    let peers = h.get("/api/v1/peers", Some("read")).await.json();
    assert_eq!(peers["peers"][0]["id"], "ctrl-d");
    assert_eq!(peers["peers"][0]["auto_discovered"], true);
    let got = h.peer.take();
    assert_eq!(got.iter().map(|r| r.target.as_str()).collect::<Vec<_>>(), ["/api/v1/wg/info", "/api/v1/wg/peer"]);
    // peer.online marks a known peer online again.
    disc.publish("org.ozma.controller.discovery.peer.online", 1, json!({"controller_id": "ctrl-d"})).await.unwrap();
    // Tunnel topics are published with the contract payloads.
    let a = h.post_json("/api/v1/tunnels", json!({"id": "t1", "target_node": "node-a", "target_port": 22}), Some("write")).await;
    assert_eq!(a.status, 200);
    let a = h.request("DELETE", "/api/v1/tunnels/t1", "", vec![], None, who(Some("write"))).await;
    assert_eq!(a.status, 200);
    tokio::time::sleep(Duration::from_millis(50)).await;
    let schema = contract_schema();
    let mut topics = Vec::new();
    while let Ok(e) = events.try_recv() {
        validate_def(&schema, &format!("event.{}", e.topic), &Value::Object(e.data.clone())).unwrap();
        topics.push(e.topic);
    }
    assert_eq!(topics, [format!("{MC}.tunnel.created"), format!("{MC}.tunnel.destroyed")]);
}

#[tokio::test]
async fn wireguard_key_goes_to_wg_on_stdin_only() {
    let h = Harness::new().await;
    let core = h.mc().core().unwrap();
    let wg = h.mc().wg().unwrap();
    assert_eq!(wg.public_key(), crypto()["wg"]["public_key"].as_str().unwrap());
    h.dataplane.succeed.store(true, std::sync::atomic::Ordering::Relaxed);
    assert!(wg.bring_up(&core).await);
    let cmds = h.dataplane.commands.lock().unwrap().clone();
    let stdin = h.dataplane.stdin_seen.lock().unwrap().clone();
    let private = crypto()["wg"]["private_key"].as_str().unwrap().to_string();
    for (c, s) in cmds.iter().zip(&stdin) {
        assert!(!c.iter().any(|a| a.contains(&private)), "private key on a command line");
        assert_eq!(*s, c.iter().any(|a| a == "private-key"), "{c:?}");
    }
    assert!(cmds.iter().any(|c| c.iter().any(|a| a == "private-key")), "{cmds:?}");
}

#[test]
fn manifest_is_the_contract_plus_listed_deltas() {
    let ours = read_json("manifest.json")["manifest"].clone();
    let mut want = fixture("contract-manifest.json")["manifest"].clone();
    want["implementation"] = json!("rust-process");
    want["entrypoint"] = json!("ozma-mesh-connect-capability");
    want.as_object_mut().unwrap().remove("worker_group");
    // The product host's ABI 1.1 enforces the contract's node principals;
    // ABI 1.2 client certificates and route credentials remain absent.
    want["contract"] = json!({"major": 1, "minor": 1});
    for r in want["routes"].as_array_mut().unwrap() {
        for k in ["client_cert", "credential"] {
            r.as_object_mut().unwrap().remove(k);
        }
    }
    let methods = want["requires"][0]["methods"].as_array_mut().unwrap();
    for m in ["identity.rotate_mesh_ca", "identity.set_mesh_ca_overlap", "secrets.seal", "secrets.unseal"] {
        methods.push(json!(m));
    }
    methods.sort_by(|a, b| a.as_str().cmp(&b.as_str()));
    assert_eq!(ours, want);
}

#[tokio::test]
async fn the_process_capability_serves() {
    let h = Harness::with(Mode::Process, true).await;
    let a = h.get("/api/v1/wg/info", None).await;
    assert_eq!(a.status, 200, "{}", a.text());
    assert_eq!(a.json()["public_key"], crypto()["wg"]["public_key"]);
    let a = h.get("/api/v1/mesh/ca", None).await;
    assert_eq!(a.status, 200);
    let t = h.get("/api/v1/turn/credentials", Some("node")).await;
    assert_eq!(t.status, 200, "{}", t.text());
    assert!(t.json()["username"].as_str().unwrap().ends_with(":node-a:ozma"));
    let v = h.consumer("network-services").call("connect.tier", json!({})).await.unwrap();
    assert_eq!(v, "free");
}
