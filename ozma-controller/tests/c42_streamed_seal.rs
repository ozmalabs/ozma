// SPDX-License-Identifier: AGPL-3.0-only
//! C4.2 in the integrated core: streamed `secrets.seal` / `secrets.unseal`
//! reach the key store through `ControllerCore` (admission, the proposed
//! delta C42-STREAMED-SEAL's request schema, routing) over a real host
//! connection, from a capability with cameras' manifest shape at its own
//! ABI (1.1) and its `secret` leases. The single-shot forms are unchanged.

use std::collections::BTreeMap;
use std::sync::{Arc, OnceLock};

use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine;
use bytes::Bytes;
use ozma_capability::capability::Capability;
use ozma_capability::client::{CallOptions, RpcReply, StreamCall};
use ozma_capability::fault::Fault;
use ozma_capability::host::{Host, HostConfig};
use ozma_capability::manifest::ManifestDocument;
use ozma_capability::session::Chunk;
use ozma_capability::signing::{sign_with_seed, ManifestKey, ManifestVerifier};
use ozma_controller::contract;
use ozma_controller::core_service::{ControllerCore, CoreParts};
use serde_json::{json, Value};

const SEED: [u8; 32] = [43; 32];
const KEY_ID: &str = "c42-core";
const CORE: &str = "org.ozma.controller.core";
const PASSWORD: &str = "c42 core fixture password";

fn manifest() -> Value {
    json!({
        "id": "cameras", "version": "1.0.0", "contract": {"major": 1, "minor": 1},
        "implementation": "rust-process", "origin": {"kind": "in-tree"}, "entrypoint": "ozma-cameras",
        "provides": [], "routes": [],
        "requires": [{"contract": CORE, "major": 1, "min_minor": 4,
                      "methods": ["secrets.close", "secrets.derive", "secrets.open", "secrets.seal", "secrets.unseal", "settings.get"]}],
        "events": {"publish": [], "subscribe": []},
        "resources": [
            {"id": "footage-key", "kind": "secret", "name": "cameras.footage", "use": "exclusive", "access": "read"},
            {"id": "recording-backend-credentials", "kind": "secret", "name": "cameras.recording-backends", "use": "exclusive", "access": "read-write"}
        ],
        "dispatch": {"template": {"id": "controller.cameras", "revision": "1"}, "instance_key": "singleton"},
        "lifecycle": {"health_timeout_ms": 2000, "drain_timeout_ms": 500}
    })
}

fn sign(manifest: Value) -> ManifestDocument {
    let mut doc = ManifestDocument::from_value(json!({
        "schema": "org.ozma.controller-capability/1",
        "manifest": manifest,
        "signatures": [{"algorithm": "ed25519", "key_id": "placeholder", "signature": "00"}]
    }))
    .unwrap();
    doc.signatures.clear();
    sign_with_seed(&mut doc, "ml-dsa-65", KEY_ID, &SEED).unwrap();
    ManifestDocument::from_value(doc.to_value()).unwrap()
}

fn verifier() -> ManifestVerifier {
    let mut doc = sign(manifest());
    doc.signatures.clear();
    let pk = sign_with_seed(&mut doc, "ml-dsa-65", KEY_ID, &SEED).unwrap();
    ManifestVerifier::default_policy(&[ManifestKey { algorithm: "ml-dsa-65".into(), key_id: KEY_ID.into(), public_key: pk }]).unwrap()
}

struct Idle;
impl Capability for Idle {}

fn body(data: Vec<u8>) -> tokio::sync::mpsc::Receiver<Bytes> {
    let (tx, rx) = tokio::sync::mpsc::channel(4);
    tokio::spawn(async move {
        for c in data.chunks(32 * 1024) {
            if tx.send(Bytes::copy_from_slice(c)).await.is_err() {
                return;
            }
        }
    });
    rx
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn streamed_seal_through_the_integrated_core() {
    let dir = tempfile::tempdir().unwrap();
    let ctl = dir.path().join("ctl");
    let state = dir.path().join("state");
    std::fs::create_dir_all(&ctl).unwrap();
    std::fs::create_dir_all(&state).unwrap();
    std::env::remove_var("OZMA_AUTH");
    let paths = ozma_controller_keystore::KeyPaths::from_env(&ctl);
    let master = paths.load_master_key(true).unwrap();
    let (reg, _, _) = ozma_controller_keystore::registry::create_for_tests(&master).unwrap();
    ozma_controller_keystore::fsio::write_private(&paths.registry, serde_json::to_string_pretty(&reg).unwrap().as_bytes()).unwrap();
    let host_cell = Arc::new(OnceLock::new());
    let setup = ozma_controller::core_auth::setup(ozma_controller::core_auth::SetupPaths {
        controller_dir: &ctl,
        state_dir: &state,
        legacy_plain_tokens: false,
        host: host_cell.clone(),
    })
    .unwrap();
    {
        let mut zk = setup.keys.zk();
        zk.argon2_m_override = Some(65536);
        zk.init_password(PASSWORD).unwrap();
    }
    let nodes = ozma_controller::node_gateway::NodeAccess::new(setup.nodes.registry.clone(), host_cell.clone()).unwrap();
    let core = ControllerCore::build(CoreParts {
        setup: &setup,
        host: host_cell.clone(),
        state_dir: &state,
        controller_dir: &ctl,
        plan_settings: BTreeMap::new(),
        plan_leases: BTreeMap::new(),
        nodes,
        api_port: None,
        host_routes: BTreeMap::new(),
    })
    .unwrap();
    let host = Host::new(HostConfig::new(ozma_controller::legacy::core_descriptor()), verifier(), core.clone());
    let _ = host_cell.set(host.clone());
    core.attach(&host);
    let ticket = host.admit(&sign(manifest())).unwrap();
    let conn = host.connect_in_process(&ticket, Arc::new(Idle)).await.unwrap();
    host.activate(&ticket).await.unwrap();
    let opts = || CallOptions { timeout_ms: Some(60_000), ..Default::default() };
    let call = |m: &'static str, a: Value| {
        let c = conn.core.clone();
        async move { c.call_with(CORE, 1, m, a, opts()).await.map(|(v, _)| v) }
    };
    let stream = |m: &'static str, a: Value, data: Vec<u8>| {
        let c = conn.core.clone();
        async move {
            let r = c.call_stream(CORE, 1, m, a, StreamCall { body: Some(body(data)), response_stream: true, options: opts() }).await?;
            let RpcReply::Streamed { head, body: mut s } = r else { panic!("not streamed") };
            let mut out = Vec::new();
            loop {
                match s.recv().await {
                    Some(Chunk::Data(b)) => out.extend_from_slice(&b),
                    Some(Chunk::Close(code)) => return Ok::<_, ozma_capability::FaultError>((head, out, code)),
                    other => panic!("{other:?}"),
                }
            }
        }
    };

    let footage = call("secrets.derive", json!({"lease": "footage-key", "purpose": "footage", "operations": ["seal", "unseal"]})).await.unwrap();
    let creds = call("secrets.open", json!({"lease": "recording-backend-credentials", "operations": ["seal", "unseal"]})).await.unwrap();
    for h in [&footage, &creds] {
        let pt: Vec<u8> = (0..200 * 1024u32).map(|i| (i * 7) as u8).collect();
        let aad = B64.encode(b"org.ozma.controller.cameras/segment/c42");
        let (head, sealed, end) = stream("secrets.seal", json!({"handle": h["handle"], "aad_b64": aad, "content_length": pt.len()}), pt.clone()).await.unwrap();
        assert_eq!(end, None);
        assert_eq!(contract::schema().check("rpc-stream.secrets.seal.response", &head), Some(Ok(())), "{head}");
        assert_eq!(head["key_id"], h["key_id"]);
        let (head, back, end) = stream("secrets.unseal", json!({"handle": h["handle"], "aad_b64": aad, "content_length": sealed.len()}), sealed.clone()).await.unwrap();
        assert_eq!(end, None);
        assert_eq!(contract::schema().check("rpc-stream.secrets.unseal.response", &head), Some(Ok(())), "{head}");
        assert_eq!(back, pt);
        // Tampered: a fault from the key store, through the core.
        let mut bad = sealed.clone();
        bad[sealed.len() / 2] ^= 2;
        let e = stream("secrets.unseal", json!({"handle": h["handle"], "aad_b64": aad, "content_length": bad.len()}), bad).await.unwrap_err();
        assert_eq!(e.fault, Fault::InvalidRequest);
    }
    // The core checks the streamed form's schema before the key store runs.
    let e = stream("secrets.seal", json!({"handle": footage["handle"]}), vec![1, 2, 3]).await.unwrap_err();
    assert_eq!(e.fault, Fault::InvalidRequest);
    let e = stream("secrets.seal", json!({"handle": footage["handle"], "content_length": 3, "plaintext_b64": "AAAA"}), vec![1, 2, 3]).await.unwrap_err();
    assert_eq!(e.fault, Fault::InvalidRequest);
    // Other methods still take no streamed body.
    let e = stream("settings.get", json!({"key": "cameras.x"}), vec![1]).await.unwrap_err();
    assert_eq!(e.fault, Fault::Unsupported);
    // Single-shot forms unchanged: 16 KiB inline, 16 KiB + 1 refused by
    // the contract schema (plaintext_b64 maxLength) or the key store.
    let s = call("secrets.seal", json!({"handle": footage["handle"], "plaintext_b64": B64.encode(vec![5u8; 16 * 1024])})).await.unwrap();
    assert_eq!(contract::schema().check("rpc.secrets.seal.response", &s), Some(Ok(())));
    let raw = B64.decode(s["sealed"].as_str().unwrap()).unwrap();
    let (_, back, _) = stream("secrets.unseal", json!({"handle": footage["handle"], "content_length": raw.len()}), raw).await.unwrap();
    assert_eq!(back, vec![5u8; 16 * 1024], "a single-shot value opens streamed");
    let e = call("secrets.seal", json!({"handle": footage["handle"], "plaintext_b64": B64.encode(vec![5u8; 16 * 1024 + 1])})).await.unwrap_err();
    assert!(matches!(e.fault, Fault::InvalidRequest | Fault::ResourceExhausted), "{e:?}");
}
