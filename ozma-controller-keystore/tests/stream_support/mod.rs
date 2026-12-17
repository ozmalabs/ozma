// SPDX-License-Identifier: AGPL-3.0-only
//! Shared fixture for the streamed seal tests (C4.2): a fixture controller
//! directory (generated master, a key_store.py password store with a fixed
//! test password; never a live key file), the key store behind a real
//! [`Host`], and an in-process cameras capability whose calls cross the
//! wire codec (`Host::connect_in_process`) at ABI 1.4.
#![allow(dead_code)]

use std::path::{Path, PathBuf};
use std::sync::Arc;

use bytes::Bytes;
use ozma_capability::capability::Capability;
use ozma_capability::client::{CallOptions, Connection, RpcReply, StreamCall};
use ozma_capability::fault::FaultError;
use ozma_capability::host::{Host, HostConfig};
use ozma_capability::manifest::{Lease, LeaseAccess, LeaseKind, LeaseUse, ManifestDocument};
use ozma_capability::session::Chunk;
use ozma_capability::set::CoreDescriptor;
use ozma_capability::signing::{sign_with_seed, ManifestKey, ManifestVerifier};
use ozma_controller_keystore::at_rest::KeyPaths;
use ozma_controller_keystore::service::StaticLeases;
use ozma_controller_keystore::{KeyStore, KeyStoreOptions, KeystoreService};
use serde_json::{json, Value};
use tokio::sync::mpsc;

pub const CORE: &str = "org.ozma.controller.core";
pub const PASSWORD: &str = "c42 fixture password";
const SEED: [u8; 32] = [42; 32];
const KEY_ID: &str = "c42-test";
/// Request body frame (raw bytes; under the 64 KiB frame once base64).
pub const FRAME: usize = 32 * 1024;

pub fn lease(id: &str, name: &str) -> Lease {
    Lease { id: id.into(), kind: LeaseKind::Secret, name: name.into(), use_: LeaseUse::Exclusive, share_within: None, access: LeaseAccess::ReadWrite, egress: None, overlap: None }
}

fn manifest() -> Value {
    json!({
        "id": "cameras", "version": "1.0.0", "contract": {"major": 1, "minor": 4},
        "implementation": "rust-inproc", "origin": {"kind": "in-tree"}, "entrypoint": "cameras",
        "provides": [], "routes": [],
        "requires": [{"contract": CORE, "major": 1, "min_minor": 4,
                      "methods": ["secrets.open", "secrets.derive", "secrets.seal", "secrets.unseal", "secrets.close"]}],
        "events": {"publish": [], "subscribe": []}, "resources": [],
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

pub struct Wire {
    pub dir: tempfile::TempDir,
    pub ctl: PathBuf,
    pub paths: KeyPaths,
    pub store: Arc<KeyStore>,
    pub host: Host,
    pub conn: Connection,
}

/// The fixture: `zk` creates the key_store.py password store (footage
/// key; Argon2 at the policy floor so the test is quick).
pub async fn wire(zk: bool) -> Wire {
    let dir = tempfile::tempdir().unwrap();
    let ctl = dir.path().join("ctl");
    std::fs::create_dir_all(ctl.join("state")).unwrap();
    let paths = KeyPaths::for_controller(&ctl);
    let master = paths.load_master_key(true).unwrap();
    let (reg, _, _) = ozma_controller_keystore::registry::create_for_tests(&master).unwrap();
    ozma_controller_keystore::fsio::write_private(&paths.registry, serde_json::to_string_pretty(&reg).unwrap().as_bytes()).unwrap();
    let store = Arc::new(KeyStore::open(paths.clone(), KeyStoreOptions::default()).unwrap());
    if zk {
        let mut z = store.zk();
        z.argon2_m_override = Some(65536);
        z.init_password(PASSWORD).unwrap();
    }
    let leases = Arc::new(StaticLeases::default());
    let svc = Arc::new(KeystoreService::new(store.clone(), leases.clone()));
    let core = CoreDescriptor::from_value(&json!({
        "contract": {"major": 1, "minor": 4},
        "contracts": [{"contract": CORE, "major": 1, "minor": 5}],
        "topics": [], "reserved_routes": []
    }))
    .unwrap();
    let host = Host::new(HostConfig::new(core), verifier(), svc);
    let ticket = host.admit(&sign(manifest())).unwrap();
    leases.set("cameras", ticket.generation, vec![lease("footage-key", "cameras.footage"), lease("creds", "cameras.recording-backends")]);
    let conn = host.connect_in_process(&ticket, Arc::new(Idle)).await.unwrap();
    host.activate(&ticket).await.unwrap();
    Wire { dir, ctl, paths, store, host, conn }
}

impl Wire {
    pub async fn call(&self, method: &str, args: Value) -> Result<Value, FaultError> {
        self.conn.core.call_with(CORE, 1, method, args, CallOptions { timeout_ms: Some(120_000), ..Default::default() }).await.map(|(v, _)| v)
    }

    /// A streamed call: `body` is fed by `feed` (a task), the answer's
    /// frames go to `sink`. Returns the head and how the body ended
    /// (`None`: complete close).
    pub async fn streamed<F, S>(&self, method: &str, args: Value, feed: F, mut sink: S) -> Result<(Value, Option<u16>), FaultError>
    where
        F: FnOnce(mpsc::Sender<Bytes>) -> tokio::task::JoinHandle<()>,
        S: FnMut(&[u8]),
    {
        let (tx, rx) = mpsc::channel(4);
        let feeder = feed(tx);
        let call = StreamCall { body: Some(rx), response_stream: true, options: CallOptions { timeout_ms: Some(280_000), ..Default::default() } };
        let r = self.conn.core.call_stream(CORE, 1, method, args, call).await;
        feeder.abort();
        match r? {
            RpcReply::Value(v) => Ok((v, Some(0))),
            RpcReply::Streamed { head, mut body } => loop {
                match body.recv().await {
                    Some(Chunk::Data(b)) => sink(&b),
                    Some(Chunk::Close(code)) => return Ok((head, code)),
                    Some(other) => panic!("{other:?}"),
                    None => return Ok((head, Some(1006))),
                }
            },
        }
    }
}

/// Feed `data` in frames of [`FRAME`] bytes.
pub fn feed_bytes(data: Vec<u8>) -> impl FnOnce(mpsc::Sender<Bytes>) -> tokio::task::JoinHandle<()> {
    move |tx| {
        tokio::spawn(async move {
            for c in data.chunks(FRAME) {
                if tx.send(Bytes::copy_from_slice(c)).await.is_err() {
                    return;
                }
            }
        })
    }
}

/// Feed given frames as they are (reordered or cut by the caller).
pub fn feed_frames(frames: Vec<Vec<u8>>) -> impl FnOnce(mpsc::Sender<Bytes>) -> tokio::task::JoinHandle<()> {
    move |tx| {
        tokio::spawn(async move {
            for c in frames {
                if tx.send(Bytes::from(c)).await.is_err() {
                    return;
                }
            }
        })
    }
}

/// A deterministic payload byte at offset `i`.
pub fn byte_at(i: u64) -> u8 {
    (i.wrapping_mul(2_654_435_761) >> 13) as u8
}

pub fn payload(n: usize) -> Vec<u8> {
    (0..n as u64).map(byte_at).collect()
}

/// Python with `cryptography` and the controller modules, or `None` (the
/// test then says so; `OZMA_C42_REQUIRE_PYTHON=1` makes it a failure).
pub fn python() -> Option<(PathBuf, PathBuf)> {
    let py = PathBuf::from(std::env::var("OZMA_C42_PYTHON").unwrap_or_else(|_| "/usr/bin/python3".into()));
    let controller = std::env::var("OZMA_C42_CONTROLLER")
        .map(PathBuf::from)
        .unwrap_or_else(|_| Path::new(env!("CARGO_MANIFEST_DIR")).join("../controller"));
    let ok = controller.join("camera_recording.py").is_file()
        && std::process::Command::new(&py).args(["-c", "import cryptography"]).output().is_ok_and(|o| o.status.success());
    if !ok && std::env::var("OZMA_C42_REQUIRE_PYTHON").as_deref() == Ok("1") {
        panic!("python3 with cryptography and {} required", controller.display());
    }
    ok.then_some((py, controller))
}

/// Run `gate/segment_v2.py` against this fixture's key_store.py store.
pub fn segment_py(w: &Wire, py: &(PathBuf, PathBuf), args: &[&str]) -> std::process::Output {
    let pw = w.dir.path().join("pw");
    if !pw.exists() {
        std::fs::write(&pw, PASSWORD).unwrap();
    }
    let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("gate/segment_v2.py");
    let mut cmd = std::process::Command::new(&py.0);
    cmd.arg(script).arg(&py.1).arg(&w.paths.zk_dir).arg(&pw).args(args);
    for (k, _) in std::env::vars().filter(|(k, _)| k.starts_with("OZMA_")) {
        cmd.env_remove(k);
    }
    cmd.output().unwrap()
}
