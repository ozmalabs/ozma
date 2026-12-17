// SPDX-License-Identifier: AGPL-3.0-only
//! Shared test helpers.
#![allow(dead_code)]

pub mod r5;

use std::path::PathBuf;

use serde_json::Value;

/// Directory of the SDK golden vectors: `$OZMA_CAPABILITY_VECTORS`, or the
/// A4 worktree next to this one.
pub fn golden_dir() -> PathBuf {
    match std::env::var_os("OZMA_CAPABILITY_VECTORS") {
        Some(p) => PathBuf::from(p),
        None => PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../sdk-a47/conformance/golden"),
    }
}

/// Load one vector file, or print why it is skipped.
pub fn golden(name: &str) -> Option<Value> {
    let path = golden_dir().join(name);
    match std::fs::read(&path) {
        Ok(bytes) => Some(serde_json::from_slice(&bytes).expect("vector JSON")),
        Err(e) => {
            eprintln!(
                "SKIP: vectors not found at {} ({e}); set OZMA_CAPABILITY_VECTORS to the SDK conformance/golden directory",
                path.display()
            );
            None
        }
    }
}

/// Apply vector patches (`path`, `value` or `remove`; an index equal to the
/// array length appends).
pub fn patched(base: &Value, patches: &[Value]) -> Value {
    let mut doc = base.clone();
    for p in patches {
        let path: Vec<&Value> = p["path"].as_array().unwrap().iter().collect();
        let mut parent = &mut doc;
        for k in &path[..path.len() - 1] {
            parent = match k {
                Value::String(s) => &mut parent[s.as_str()],
                Value::Number(n) => &mut parent[n.as_u64().unwrap() as usize],
                _ => unreachable!(),
            };
        }
        let last = path[path.len() - 1];
        let remove = p.get("remove").and_then(Value::as_bool).unwrap_or(false);
        match (parent, last) {
            (Value::Object(map), Value::String(k)) => {
                if remove {
                    map.remove(k);
                } else {
                    map.insert(k.clone(), p["value"].clone());
                }
            }
            (Value::Array(arr), Value::Number(n)) => {
                let i = n.as_u64().unwrap() as usize;
                if remove {
                    arr.remove(i);
                } else if i == arr.len() {
                    arr.push(p["value"].clone());
                } else {
                    arr[i] = p["value"].clone();
                }
            }
            _ => panic!("bad patch {p}"),
        }
    }
    doc
}

use std::sync::Arc;

use ozma_capability::host::{CoreService, Host, HostConfig};
use ozma_capability::manifest::ManifestDocument;
use ozma_capability::set::CoreDescriptor;
use ozma_capability::signing::{sign_with_seed, ManifestKey, ManifestVerifier};
use serde_json::json;

/// Test-only ML-DSA-65 seed.
pub const SEED: [u8; 32] = [7; 32];
pub const KEY_ID: &str = "test-key";

/// The core table used by runtime tests.
pub fn core() -> CoreDescriptor {
    CoreDescriptor::from_value(&json!({
        "contract": {"major": 1, "minor": 0},
        "contracts": [{"contract": "org.ozma.controller.core", "major": 1, "minor": 0}],
        "topics": [{"topic": "org.ozma.controller.core.node.online", "major": 1}],
        "reserved_routes": [
            {"id": "auth", "path": "/api/v1/auth/{rest:path}"},
            {"id": "status", "path": "/api/v1/status", "methods": ["GET"]}
        ]
    }))
    .unwrap()
}

/// Sign a manifest object with the test key; returns the document.
pub fn signed(manifest: Value) -> ManifestDocument {
    let mut doc = ManifestDocument::from_value(json!({
        "schema": "org.ozma.controller-capability/1",
        "manifest": manifest,
        "signatures": [{"algorithm": "ed25519", "key_id": "placeholder", "signature": "00"}]
    }))
    .unwrap();
    doc.signatures.clear();
    sign_with_seed(&mut doc, "ml-dsa-65", KEY_ID, &SEED).unwrap();
    // Round-trip through the strict parser, as the host would receive it.
    ManifestDocument::from_value(doc.to_value()).unwrap()
}

pub fn public_key() -> Vec<u8> {
    let mut doc = signed(json!(minimal("probe")));
    doc.signatures.clear();
    sign_with_seed(&mut doc, "ml-dsa-65", KEY_ID, &SEED).unwrap()
}

pub fn verifier() -> ManifestVerifier {
    ManifestVerifier::default_policy(&[ManifestKey {
        algorithm: "ml-dsa-65".into(),
        key_id: KEY_ID.into(),
        public_key: public_key(),
    }])
    .unwrap()
}

/// A manifest with no routes, contracts or events.
pub fn minimal(id: &str) -> Value {
    json!({
        "id": id, "version": "1.0.0", "contract": {"major": 1, "minor": 0},
        "implementation": "rust-inproc", "origin": {"kind": "in-tree"}, "entrypoint": id,
        "provides": [], "requires": [], "routes": [],
        "events": {"publish": [], "subscribe": []}, "resources": [],
        "dispatch": {"template": {"id": format!("controller.{id}"), "revision": "1"}, "instance_key": "singleton"},
        "lifecycle": {"health_timeout_ms": 2000, "drain_timeout_ms": 500}
    })
}

pub fn host_with(config: HostConfig, core_service: Arc<dyn CoreService>) -> Host {
    Host::new(config, verifier(), core_service)
}

pub fn init_tracing() {
    let _ = tracing_subscriber::fmt()
        .with_env_filter(std::env::var("RUST_LOG").unwrap_or_else(|_| "warn".into()))
        .with_test_writer()
        .try_init();
}

/// Leave a machine-readable result for a report under the target's tmp dir.
pub fn write_result_json(name: &str, value: &serde_json::Value) {
    let dir = std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("b11");
    let _ = std::fs::create_dir_all(&dir);
    let _ = std::fs::write(dir.join(format!("{name}.json")), serde_json::to_vec_pretty(value).unwrap());
}
