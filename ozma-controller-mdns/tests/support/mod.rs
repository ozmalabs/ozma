// SPDX-License-Identifier: AGPL-3.0-only
//! Test support: re-execution inside a private network namespace, a Python
//! zeroconf peer (`zc_helper.py`), a recording node feed and a test signer.
//!
//! Nothing here binds a socket outside the namespace: every test that
//! starts an [`ozma_controller_mdns::MdnsService`] calls [`netns`] first,
//! which re-runs that one test under `unshare -rn` and returns `false` in
//! the outer process.
#![allow(dead_code)]

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use ed25519_dalek::{Signer, SigningKey};
use ozma_controller_mdns::announce::{domain_message, key_id, AdSigner};
use ozma_controller_mdns::NodeFeed;
use serde_json::{json, Map, Value};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

pub const NETNS_ENV: &str = "OZMA_MDNS_NETNS";

pub fn crate_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

pub fn fixture(name: &str) -> Value {
    serde_json::from_slice(&std::fs::read(crate_dir().join("fixtures").join(name)).unwrap()).unwrap()
}

/// Run the calling test inside `unshare -rn`: loopback up with multicast
/// routed to it, and a veth pair `mv0`/`mv1` (`fd00:5353::1/64`,
/// `fd00:5353::2/64`, no DAD) for IPv6 multicast. `true` when already
/// inside, else re-execute this test there, assert it passed and return
/// `false`.
pub fn netns(test: &str) -> bool {
    if std::env::var(NETNS_ENV).as_deref() == Ok("1") {
        return true;
    }
    let exe = std::env::current_exe().unwrap();
    let script = "set -e; ip link set lo up; ip link set lo multicast on; ip route add 224.0.0.0/4 dev lo; \
                  ip link add mv0 type veth peer name mv1; \
                  ip addr add fd00:5353::1/64 dev mv0 nodad; ip addr add fd00:5353::2/64 dev mv1 nodad; \
                  ip link set mv0 up; ip link set mv1 up; exec \"$0\" \"$@\"";
    let status = std::process::Command::new("unshare")
        .args(["-rn", "sh", "-c", script])
        .arg(&exe)
        .args([test, "--exact", "--nocapture", "--test-threads=1"])
        .env(NETNS_ENV, "1")
        .status()
        .expect("unshare -rn is required for the live mDNS tests (no host interface is used)");
    assert!(status.success(), "{test} failed inside the private network namespace");
    false
}

/// Order-independent comparison of JSON values.
pub fn sorted(mut v: Vec<Value>) -> Vec<Value> {
    fn canon(v: &Value) -> String {
        match v {
            Value::Object(m) => {
                let mut keys: Vec<&String> = m.keys().collect();
                keys.sort();
                format!("{{{}}}", keys.iter().map(|k| format!("{k:?}:{}", canon(&m[*k]))).collect::<Vec<_>>().join(","))
            }
            other => other.to_string(),
        }
    }
    v.sort_by_key(canon);
    v
}

/// `zc_helper.py advertise`.
pub struct PyAdvertiser {
    child: tokio::process::Child,
    stdin: Option<tokio::process::ChildStdin>,
    stdout: tokio::io::Lines<BufReader<tokio::process::ChildStdout>>,
}

fn python() -> String {
    std::env::var("OZMA_MDNS_TEST_PYTHON").unwrap_or_else(|_| "python3".into())
}

impl PyAdvertiser {
    pub async fn start(services: &Value) -> Self {
        Self::start_on(services, &json!(["127.0.0.1"])).await
    }

    pub async fn start_on(services: &Value, interfaces: &Value) -> Self {
        let mut child = tokio::process::Command::new(python())
            .arg(crate_dir().join("tests/support/zc_helper.py"))
            .arg("advertise")
            .arg(services.to_string())
            .env("OZMA_ZC_INTERFACES", interfaces.to_string())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .expect("python3 with zeroconf");
        let stdin = child.stdin.take();
        let mut stdout = BufReader::new(child.stdout.take().unwrap()).lines();
        let line = tokio::time::timeout(std::time::Duration::from_secs(30), stdout.next_line()).await.unwrap().unwrap();
        assert_eq!(line.as_deref(), Some("ready"));
        Self { child, stdin, stdout }
    }

    pub async fn withdraw(&mut self, instance: &str) {
        let s = self.stdin.as_mut().unwrap();
        s.write_all(format!("withdraw {instance}\n").as_bytes()).await.unwrap();
        s.flush().await.unwrap();
        let line = self.stdout.next_line().await.unwrap();
        assert_eq!(line, Some(format!("withdrawn {instance}")));
    }

    pub async fn stop(mut self) {
        drop(self.stdin.take());
        let _ = tokio::time::timeout(std::time::Duration::from_secs(10), self.child.wait()).await;
    }
}

/// `zc_helper.py browse`: what Python zeroconf sees of `types` in `seconds`.
pub async fn py_browse(types: &[&str], seconds: f64) -> Map<String, Value> {
    py_browse_on(types, seconds, &json!(["127.0.0.1"])).await
}

pub async fn py_browse_on(types: &[&str], seconds: f64, interfaces: &Value) -> Map<String, Value> {
    let out = tokio::process::Command::new(python())
        .arg(crate_dir().join("tests/support/zc_helper.py"))
        .arg("browse")
        .arg(serde_json::to_string(types).unwrap())
        .arg(seconds.to_string())
        .env("OZMA_ZC_INTERFACES", interfaces.to_string())
        .output()
        .await
        .expect("python3 with zeroconf");
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    serde_json::from_slice::<Value>(&out.stdout).unwrap().as_object().cloned().unwrap()
}

/// A node feed that records what the core registry would get.
#[derive(Default, Clone)]
pub struct RecordingFeed {
    pub nodes: Arc<Mutex<BTreeMap<String, Value>>>,
    pub calls: Arc<Mutex<Vec<(String, Value)>>>,
}

impl RecordingFeed {
    pub fn node(&self, id: &str) -> Option<Value> {
        self.nodes.lock().unwrap().get(id).cloned()
    }

    pub fn calls(&self, kind: &str) -> Vec<Value> {
        self.calls.lock().unwrap().iter().filter(|(k, _)| k == kind).map(|(_, v)| v.clone()).collect()
    }

    /// Forget a node, as the registry's eviction does.
    pub fn evict(&self, id: &str) {
        self.nodes.lock().unwrap().remove(id);
    }
}

#[async_trait]
impl NodeFeed for RecordingFeed {
    async fn upsert(&self, registration: Value) -> Result<(), String> {
        let id = registration["id"].as_str().unwrap_or_default().to_string();
        self.calls.lock().unwrap().push(("upsert".into(), registration.clone()));
        self.nodes.lock().unwrap().insert(id, registration);
        Ok(())
    }

    async fn remove(&self, node_id: &str) {
        self.calls.lock().unwrap().push(("remove".into(), json!(node_id)));
        self.nodes.lock().unwrap().remove(node_id);
    }

    fn holds(&self, node_id: &str) -> bool {
        self.nodes.lock().unwrap().contains_key(node_id)
    }
}

/// An Ed25519 key signing as the key store's scoped core domain does.
pub struct TestSigner(pub SigningKey);

impl TestSigner {
    pub fn new(seed: u8) -> Arc<Self> {
        Arc::new(Self(SigningKey::from_bytes(&[seed; 32])))
    }
}

impl TestSigner {
    pub fn pk(&self) -> [u8; 32] {
        self.0.verifying_key().to_bytes()
    }
}

impl AdSigner for TestSigner {
    fn public_key(&self) -> Option<[u8; 32]> {
        Some(self.pk())
    }

    fn sign(&self, public: &[u8; 32], payload: &[u8]) -> Result<[u8; 64], String> {
        if public != &self.pk() {
            return Err("key changed".into());
        }
        Ok(self.0.sign(&domain_message(&key_id(public), payload)).to_bytes())
    }
}

/// A key that appears later (main.py creating the controller identity on
/// a first start) and can change.
#[derive(Default)]
pub struct LateSigner(pub Mutex<Option<SigningKey>>);

impl LateSigner {
    pub fn set(&self, seed: u8) {
        *self.0.lock().unwrap() = Some(SigningKey::from_bytes(&[seed; 32]));
    }
}

impl AdSigner for LateSigner {
    fn public_key(&self) -> Option<[u8; 32]> {
        self.0.lock().unwrap().as_ref().map(|k| k.verifying_key().to_bytes())
    }

    fn sign(&self, public: &[u8; 32], payload: &[u8]) -> Result<[u8; 64], String> {
        let g = self.0.lock().unwrap();
        let k = g.as_ref().filter(|k| &k.verifying_key().to_bytes() == public).ok_or("key changed")?;
        Ok(k.sign(&domain_message(&key_id(public), payload)).to_bytes())
    }
}

pub async fn wait_for<F: Fn() -> bool>(what: &str, secs: u64, f: F) {
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(secs);
    while !f() {
        assert!(tokio::time::Instant::now() < deadline, "timed out waiting for {what}");
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
}
