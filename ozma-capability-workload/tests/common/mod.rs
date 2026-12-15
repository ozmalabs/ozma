// SPDX-License-Identifier: AGPL-3.0-only
//! Shared fixtures: signed manifests, a host on a real Unix socket, a
//! supervisor on a temp state dir, and HTTP calls through the host.
#![allow(dead_code)]

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use ozma_capability::context::{Principal, PrincipalId, PrincipalKind, SessionId};
use ozma_capability::fault::Fault;
use ozma_capability::host::{Authenticated, CallBody, Host, HostConfig, HttpCall, HttpOutcome, NoCoreService, ReplyBody};
use ozma_capability::manifest::{ManifestDocument, Method};
use ozma_capability::scopes::Scope;
use ozma_capability::set::CoreDescriptor;
use ozma_capability::signing::{sign_with_seed, ManifestKey, ManifestVerifier};
use ozma_capability_workload::native::file_digest;
use ozma_capability_workload::{
    InstanceState, InstanceStatus, LaunchRegistry, LaunchSpec, NativeConfig, NativeProcessBackend, RestartPolicy,
    Supervisor, SupervisorConfig, SupervisorEvent,
};
use serde_json::{json, Value};

pub const SEED: [u8; 32] = [7; 32];
pub const KEY_ID: &str = "test-key";

pub fn init_tracing() {
    let _ = tracing_subscriber::fmt()
        .with_env_filter(std::env::var("RUST_LOG").unwrap_or_else(|_| "warn".into()))
        .with_test_writer()
        .try_init();
}

pub fn core() -> CoreDescriptor {
    CoreDescriptor::from_value(&json!({
        "contract": {"major": 1, "minor": 1},
        "contracts": [{"contract": "org.ozma.controller.core", "major": 1, "minor": 0}],
        "topics": [],
        "reserved_routes": [{"id": "status", "path": "/api/v1/status", "methods": ["GET"]}]
    }))
    .unwrap()
}

pub fn signed(manifest: Value) -> ManifestDocument {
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

pub fn verifier() -> ManifestVerifier {
    let mut probe = signed(manifest("probe", "rust-process", &"0".repeat(64)));
    probe.signatures.clear();
    let public_key = sign_with_seed(&mut probe, "ml-dsa-65", KEY_ID, &SEED).unwrap();
    ManifestVerifier::default_policy(&[ManifestKey {
        algorithm: "ml-dsa-65".into(),
        key_id: KEY_ID.into(),
        public_key,
    }])
    .unwrap()
}

/// A process capability with one route `GET /api/v1/wl/<id>/{op}`.
pub fn manifest(id: &str, implementation: &str, digest: &str) -> Value {
    json!({
        "id": id, "version": "1.0.0", "contract": {"major": 1, "minor": 0},
        "implementation": implementation, "origin": {"kind": "in-tree"}, "entrypoint": id,
        "artifact_sha256": digest,
        "provides": [], "requires": [],
        "routes": [{"id": "op", "path": format!("/api/v1/wl/{id}/{{op}}"), "methods": ["GET"], "scope": "read", "kind": "http", "timeout_ms": 20000}],
        "events": {"publish": [], "subscribe": []}, "resources": [],
        "dispatch": {"template": {"id": format!("controller.{id}"), "revision": "1"}, "instance_key": "singleton"},
        "lifecycle": {"health_timeout_ms": 3000, "drain_timeout_ms": 300}
    })
}

pub fn worker_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_ozma-workload-test-worker"))
}

/// Test layout: socket, state dir and per-test files under one temp dir.
pub struct Fixture {
    pub dir: tempfile::TempDir,
    pub digest: String,
}

impl Fixture {
    pub fn new() -> Self {
        let dir = tempfile::Builder::new().prefix("ozma-b4-").tempdir().unwrap();
        Self {
            dir,
            digest: file_digest(worker_bin()).unwrap(),
        }
    }

    pub fn path(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    pub fn socket(&self) -> PathBuf {
        self.path("capabilities.sock")
    }

    pub fn state(&self) -> PathBuf {
        self.path("state")
    }

    pub fn marker(&self, cap: &str) -> PathBuf {
        self.path(&format!("{cap}.starts"))
    }

    /// Signed manifest for the Rust worker, written where the worker reads it.
    pub fn rust_doc(&self, cap: &str) -> ManifestDocument {
        let doc = signed(manifest(cap, "rust-process", &self.digest));
        std::fs::write(self.path(&format!("{cap}.capability.json")), serde_json::to_vec(&doc.to_value()).unwrap()).unwrap();
        doc
    }

    /// Launch spec for the Rust worker of `cap` in `mode`.
    pub fn rust_spec(&self, cap: &str, mode: &str, extra: &[&str]) -> LaunchSpec {
        let mut s = LaunchSpec::new(&self.digest, worker_bin(), worker_bin())
            .arg(self.path(&format!("{cap}.capability.json")).display().to_string())
            .arg("--mode")
            .arg(mode)
            .arg("--marker")
            .arg(self.marker(cap).display().to_string());
        for a in extra {
            s = s.arg(*a);
        }
        s
    }

    pub fn starts(&self, cap: &str) -> Vec<u32> {
        std::fs::read_to_string(self.marker(cap))
            .unwrap_or_default()
            .lines()
            .filter_map(|l| l.strip_prefix("start ").and_then(|p| p.parse().ok()))
            .collect()
    }
}

impl Drop for Fixture {
    /// A failed test must not leave workers behind: kill every worker this
    /// fixture's markers recorded.
    fn drop(&mut self) {
        let Ok(entries) = std::fs::read_dir(self.dir.path()) else { return };
        for e in entries.flatten() {
            if e.path().extension().is_some_and(|x| x == "starts") {
                for line in read(&e.path()).lines() {
                    if let Some(pid) = line.strip_prefix("start ").and_then(|p| p.parse::<i32>().ok()) {
                        if alive(pid as u32) {
                            // SAFETY: a worker this test started.
                            unsafe { libc::kill(pid, libc::SIGKILL) };
                        }
                    }
                }
            }
        }
        // And their (now empty) cgroup leaves.
        let Ok(records) = std::fs::read_dir(self.state().join("workloads")) else { return };
        std::thread::sleep(Duration::from_millis(100));
        for r in records.flatten() {
            let v: Value = serde_json::from_str(&read(&r.path())).unwrap_or(Value::Null);
            if let Some(leaf) = v["cgroup"].as_str() {
                let _ = std::fs::remove_dir(leaf);
            }
        }
    }
}

pub fn fast_policy() -> RestartPolicy {
    RestartPolicy {
        max_restarts: 5,
        window: Duration::from_secs(60),
        initial_backoff: Duration::from_millis(50),
        max_backoff: Duration::from_secs(2),
        jitter: 0.0,
        stable_after: Duration::from_secs(60),
    }
}

pub fn sup_config() -> SupervisorConfig {
    SupervisorConfig {
        restart: fast_policy(),
        adopt_timeout: Duration::from_secs(5),
        poll_interval: Duration::from_millis(100),
        ..SupervisorConfig::default()
    }
}

pub fn native_config(fix: &Fixture) -> NativeConfig {
    let mut c = NativeConfig::new(fix.state());
    c.stop_grace = Duration::from_millis(1500);
    c.kill_wait = Duration::from_secs(3);
    c
}

/// A host serving the fixture socket. Must run inside a runtime.
pub fn host(fix: &Fixture) -> Host {
    let mut config = HostConfig::new(core());
    config.connect_timeout = Duration::from_secs(5);
    // After a controller restart, hold reconnecting hellos until the
    // supervisor has readmitted their generation.
    config.readmission_window = Duration::from_secs(10);
    let host = Host::new(config, verifier(), Arc::new(NoCoreService));
    host.serve_unix(fix.socket()).unwrap();
    host
}

pub fn supervisor(fix: &Fixture, host: &Host, specs: Vec<LaunchSpec>, native: NativeConfig, config: SupervisorConfig) -> Supervisor {
    let mut registry = LaunchRegistry::new();
    for s in specs {
        registry.register(s).unwrap();
    }
    let _ = fix;
    // A worker another test forks in parallel holds inherited descriptors
    // (the previous owner's lock among them) until it executes, so the lock
    // can stay taken a moment after its owner closed it.
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    let backend = loop {
        match NativeProcessBackend::open(native.clone(), registry.clone()) {
            Ok(b) => break b,
            Err(e) if std::time::Instant::now() < deadline => {
                let _ = e;
                std::thread::sleep(Duration::from_millis(50));
            }
            Err(e) => panic!("open backend: {e}"),
        }
    };
    Supervisor::new(host.clone(), backend, config)
}

pub fn auth() -> Option<Authenticated> {
    Some(Authenticated {
        principal: Principal {
            kind: PrincipalKind::User,
            id: PrincipalId::new("alice").unwrap(),
        },
        scopes: vec![Scope::Admin],
        session: SessionId::new("s-1"),
        auth_method: None,
    })
}

/// `GET /api/v1/wl/<cap>/<op>?<query>` through the host.
pub async fn get(host: &Host, cap: &str, op: &str, query: &str) -> Result<Value, Fault> {
    let outcome = host
        .http(HttpCall {
            method: Method::Get,
            path: format!("/api/v1/wl/{cap}/{op}"),
            query: query.into(),
            headers: vec![],
            body: CallBody::Empty,
            content_length: None,
            auth: auth(),
            request_id: None,
            upgrade: false,
            client_cert: None,
        })
        .await;
    match outcome {
        HttpOutcome::Response {
            status: 200,
            body: ReplyBody::Bytes(b),
            ..
        } => Ok(serde_json::from_slice(&b).unwrap()),
        HttpOutcome::Fault(f) => Err(f),
        HttpOutcome::NotFound => Err(Fault::NotFound),
        other => panic!("unexpected outcome {other:?}"),
    }
}

pub async fn pid_of(host: &Host, cap: &str) -> u32 {
    get(host, cap, "pid", "").await.expect("pid")["pid"].as_u64().unwrap() as u32
}

/// Wait until the status satisfies `f`.
pub async fn wait_status(sup: &Supervisor, cap: &str, secs: u64, f: impl Fn(&InstanceStatus) -> bool) -> InstanceStatus {
    let mut w = sup.watch(cap).expect("supervised");
    let r = tokio::time::timeout(Duration::from_secs(secs), w.wait_for(|s| f(s))).await;
    match r {
        Ok(Ok(s)) => s.clone(),
        _ => panic!("timed out; status {:?}; history {:?}", sup.status(cap), sup.history(cap)),
    }
}

pub fn running(s: &InstanceStatus) -> bool {
    s.state == InstanceState::Running
}

/// Whether a PID is a live (non-zombie) process.
pub fn alive(pid: u32) -> bool {
    match std::fs::read_to_string(format!("/proc/{pid}/stat")) {
        Ok(s) => {
            let state = s.rfind(')').and_then(|i| s[i + 1..].split_whitespace().next().map(str::to_string));
            !matches!(state.as_deref(), Some("Z") | Some("X"))
        }
        Err(_) => false,
    }
}

pub fn position(h: &[SupervisorEvent], f: impl Fn(&SupervisorEvent) -> bool) -> Option<usize> {
    h.iter().position(f)
}

pub fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap()
}

pub fn read(path: &Path) -> String {
    std::fs::read_to_string(path).unwrap_or_default()
}
