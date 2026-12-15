// SPDX-License-Identifier: AGPL-3.0-only
//! C5: `ozma-controller state import` and `state export`.
//!
//! A controller directory in the Python formats (built here; the gate in
//! `gate/c5/` also runs the Python controller's own writers and loaders)
//! goes through import → export → import → export:
//!
//! * the export's Python files are byte for byte the source's;
//! * the second export is byte for byte the first;
//! * both core states are equal once unsealed (sealed tokens and key
//!   envelopes carry fresh nonces), and the core's own setup loads them;
//! * corrupt, partial and unknown-field inputs fail with the file named and
//!   leave nothing behind; a kill at every step leaves the old or the new
//!   state; files are 0600 in 0700 directories; nothing secret is printed.

use std::collections::BTreeMap;
use std::io::{BufRead, BufReader};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use ozma_controller::state_migration::{self, ExportOptions, ImportOptions};
use ozma_controller_core::nodes::info::NodeInfo;
use ozma_controller_core::nodes::store::{PersistedState, StateFile, TokenSeal};
use ozma_controller_keystore::mesh_x509::MeshCaX509Options;
use ozma_controller_keystore::pyjson::{indent2, J};
use ozma_controller_keystore::secrets::NodeTokenSealer;
use ozma_controller_keystore::{KeyPaths, KeyStore, KeyStoreOptions};
use serde_json::{json, Value};

const BIN: &str = env!("CARGO_BIN_EXE_ozma-controller");

const TOKENS: [(&str, &str, &str, f64); 4] = [
    ("desk-a._ozma._udp.local.", "c5-secret-token-desk-a-00000000000000000000", "registration", 1764028800.25),
    ("kiosk-d._ozma._udp.local.", "c5-secret-token-kiosk-d-0000000000000000000", "manual", 0.0),
    ("phone-e._ozma._udp.local.", "c5-secret-token-phone-e-0000000000000000000", "enrollment", 1764028801.5),
    ("rack-c._ozma._udp.local.", "c5-secret-token-rack-c-00000000000000000000", "rotation", 1764028802.125),
];
const REVOKED: [&str; 2] = ["gone-f._ozma._udp.local.", "never-g._ozma._udp.local."];
const HASHES: [&str; 2] = [
    "$argon2id$v=19$m=65536,t=3,p=1$YzVmaXh0dXJlc2FsdDAwMA$c5fixturehashAAAAAAAAAAAAAAAAAAAAAAAAAAAAA",
    "$argon2id$v=19$m=65536,t=3,p=1$YzVmaXh0dXJlc2FsdDAwMQ$c5fixturehashBBBBBBBBBBBBBBBBBBBBBBBBBBBBB",
];

fn private(dir: &Path) {
    std::fs::create_dir_all(dir).unwrap();
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700)).unwrap();
}

fn write(path: &Path, bytes: &[u8], mode: u32) {
    std::fs::write(path, bytes).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
}

fn x509_options(create: bool) -> KeyStoreOptions {
    KeyStoreOptions {
        mesh_ca_x509: MeshCaX509Options {
            enabled: true,
            legacy_dir: None,
            create_if_missing: create,
        },
        ..KeyStoreOptions::default()
    }
}

fn py(v: &Value, sort: bool) -> String {
    indent2(&J::from_value(v, sort)).unwrap()
}

/// A Python-layout controller directory with every core field set.
fn fixture(dir: &Path) {
    private(dir);
    private(&dir.join("state"));
    // JWT key and master (generated as load_jwt_keypair does), the mesh
    // registry keys, a `none` key store blob.
    let keys = KeyStore::open(KeyPaths::for_controller(dir), KeyStoreOptions::default()).unwrap();
    let master = KeyPaths::for_controller(dir).load_master_key(false).unwrap();
    let (mut reg, _, _) = ozma_controller_keystore::registry::create_for_tests(&master).unwrap();
    reg["nodes"] = json!({"desk-a._ozma._udp.local.": {"certificate": {"node_id": "desk-a._ozma._udp.local."}}});
    reg["revocations"] = json!([]);
    write(&dir.join("mesh_registry.json"), py(&reg, false).as_bytes(), 0o600);
    keys.zk().init_none(true).unwrap();
    drop(keys);
    // The X.509 mesh CA, rotated with an overlap, as a legacy directory.
    let maker = dir.parent().unwrap().join(format!("{}-ca-maker", dir.file_name().unwrap().to_string_lossy()));
    private(&maker.join("state"));
    let ca = KeyStore::open(KeyPaths::for_controller(&maker), x509_options(false)).unwrap();
    ca.mesh_ca_x509_create().unwrap();
    ca.mesh_ca_x509_rotate(30 * 24 * 3600, None).unwrap();
    ca.mesh_ca_x509_export(&dir.join("mesh_ca"), false).unwrap();
    // users.json as UserManager writes it.
    let users = json!({"users": [
        {"id": "11111111-1111-4111-8111-111111111111", "username": "admin", "display_name": "Admin", "email": "", "connect_account_id": "",
         "role": "owner", "created_at": 1764028800.123, "last_seen": 1764028800.123, "password_hash": HASHES[0]},
        {"id": "22222222-2222-4222-8222-222222222222", "username": "alice", "display_name": "Alice \u{c5}berg", "email": "alice@example.test",
         "connect_account_id": "connect-acct-alice", "role": "member", "created_at": 1764028801.5, "last_seen": 1764029000.75, "password_hash": HASHES[1]},
        {"id": "33333333-3333-4333-8333-333333333333", "username": "guest", "display_name": "guest", "email": "", "connect_account_id": "",
         "role": "guest", "created_at": 0.0, "last_seen": 0.0, "password_hash": ""}
    ], "zone": {"id": "zone-1", "owner_user_id": "22222222-2222-4222-8222-222222222222", "name": "Alice's Home", "subdomain": "alice"}});
    write(&dir.join("users.json"), py(&users, false).as_bytes(), 0o600);
    // node_tokens.json as NodeTokenStore._save writes it.
    let mut nodes = serde_json::Map::new();
    for (id, token, source, at) in TOKENS {
        nodes.insert(id.into(), json!({"token": token, "source": source, "updated_at": at}));
    }
    let tokens = json!({"version": 1, "nodes": nodes, "revoked": REVOKED});
    write(&dir.join("node_tokens.json"), format!("{}\n", py(&tokens, true)).as_bytes(), 0o600);
    let meta = json!({"caf\u{e9}-vm._ozma._udp.local.": {"vm_guest_ip": "10.20.0.10"}, "desk-a._ozma._udp.local.": {"vm_guest_ip": "10.20.0.11"}});
    write(&dir.join("nodes_meta.json"), py(&meta, false).as_bytes(), 0o644);
    write(&dir.join("scenarios.json"), b"{\"scenarios\": []}", 0o644);
}

fn import_into(from: &Path, state: &Path, force: bool) -> anyhow::Result<Value> {
    state_migration::import(&ImportOptions {
        from: from.to_path_buf(),
        state: state.to_path_buf(),
        node_token_store: from.join("node_tokens.json"),
        mesh_ca_dir: from.join("mesh_ca"),
        force,
    })
}

fn export_to(state: &Path, to: &Path) -> Value {
    state_migration::export(&ExportOptions {
        state: state.to_path_buf(),
        to: to.to_path_buf(),
    })
    .unwrap()
}

struct Seal(NodeTokenSealer);

impl TokenSeal for Seal {
    fn seal(&self, node_id: &str, token: &str) -> std::io::Result<(String, String)> {
        Ok((self.0.seal(node_id, token).map_err(std::io::Error::other)?, self.0.lookup_digest(token).map_err(std::io::Error::other)?))
    }
    fn unseal(&self, node_id: &str, sealed: &str) -> std::io::Result<String> {
        Ok(self.0.unseal(node_id, sealed).map_err(std::io::Error::other)?.to_string())
    }
}

fn core_keys(state: &Path) -> KeyStore {
    KeyStore::open(state_migration::core_key_paths(&state.join("core")), x509_options(false)).unwrap()
}

fn nodes_file(state: &Path, keys: &KeyStore) -> StateFile {
    StateFile::in_state_dir(state).with_seal(Arc::new(Seal(keys.node_tokens().unwrap())))
}

fn sha_bytes(b: &[u8]) -> String {
    use sha2::Digest;
    sha2::Sha256::digest(b).iter().map(|x| format!("{x:02x}")).collect()
}

fn file_sha(path: &Path) -> Option<String> {
    std::fs::read(path).ok().map(|b| sha_bytes(&b))
}

/// The core state, unsealed: what must be equal across a round trip.
fn core_view(state: &Path) -> Value {
    let core = state.join("core");
    let keys = core_keys(state);
    let registry = nodes_file(state, &keys).load().unwrap().unwrap();
    let ca = keys.mesh_ca_x509().unwrap().unwrap();
    let mut files = BTreeMap::new();
    for rel in [
        "users.json",
        "mesh_registry.json",
        "state/controller-master.key",
        "state/controller-jwt.key",
        "state/controller-keystore.key",
        "state/controller-keystore.json",
        "key_data/key.json",
        "settings.json",
    ] {
        files.insert(rel, file_sha(&core.join(rel)));
    }
    json!({
        "registry": serde_json::to_value(&registry).unwrap(),
        "files": files,
        "jwt": keys.jwt().current_kid(),
        "mesh_ca_x509": {
            "current": ca.current.key_id(),
            "current_der": sha_bytes(&ca.current.cert.der),
            "current_key": ca.current.has_key(),
            "previous": ca.previous.as_ref().map(|p| (p.ca.key_id(), p.ca.has_key(), p.overlap_until.clone())),
        },
    })
}

fn tree(root: &Path) -> BTreeMap<String, (u32, Option<Vec<u8>>)> {
    let mut out = BTreeMap::new();
    if !root.exists() {
        return out;
    }
    let mut stack = vec![root.to_path_buf()];
    while let Some(d) = stack.pop() {
        for e in std::fs::read_dir(&d).unwrap() {
            let e = e.unwrap();
            let p = e.path();
            let md = std::fs::symlink_metadata(&p).unwrap();
            let rel = p.strip_prefix(root).unwrap().to_string_lossy().to_string();
            if md.is_dir() {
                stack.push(p.clone());
                out.insert(rel, (md.permissions().mode() & 0o777, None));
            } else {
                out.insert(rel, (md.permissions().mode() & 0o777, Some(std::fs::read(&p).unwrap())));
            }
        }
    }
    out
}

const PYTHON_FILES: [&str; 13] = [
    "users.json",
    "node_tokens.json",
    "nodes_meta.json",
    "mesh_registry.json",
    "state/controller-master.key",
    "state/controller-jwt.key",
    "key_data/key.json",
    "key_data/blob_auth.key",
    "mesh_ca/mesh-ca.cert.pem",
    "mesh_ca/mesh-ca.key.pem",
    "mesh_ca/mesh-ca.previous.cert.pem",
    "mesh_ca/mesh-ca.previous.key.pem",
    "mesh_ca/mesh-ca.rotation.json",
];

#[test]
fn round_trip_is_lossless() {
    let t = tempfile::tempdir().unwrap();
    let (fx, s1, e1, s2, e2) = (t.path().join("fx"), t.path().join("s1"), t.path().join("e1"), t.path().join("s2"), t.path().join("e2"));
    fixture(&fx);
    let r = import_into(&fx, &s1, false).unwrap();
    assert_eq!(r["result"], "imported", "{r:#}");
    assert_eq!(r["counts"]["users"]["users"], 3);
    assert_eq!(r["counts"]["users"]["by_role"], json!({"guest": 1, "member": 1, "owner": 1}));
    assert_eq!(r["counts"]["users"]["zone"], true);
    assert_eq!(r["counts"]["node_tokens"]["tokens"], 4);
    assert_eq!(r["counts"]["node_tokens"]["revoked"], 2);
    assert_eq!(r["counts"]["nodes_meta"], 2);
    assert_eq!(r["counts"]["keys"]["controller_identity"], true);
    assert_eq!(r["counts"]["mesh_ca_x509"]["previous_key"], true);
    assert_eq!(r["normalised"], json!([]));

    // The core ran: a registered node with owner, shares and seats, focus
    // and a scenario on it, a setting written through settings.set.
    {
        let keys = core_keys(&s1);
        let file = nodes_file(&s1, &keys);
        let mut st: PersistedState = file.load().unwrap().unwrap();
        let mut n = NodeInfo::new("desk-a._ozma._udp.local.", "192.0.2.10");
        n.owner_user_id = "22222222-2222-4222-8222-222222222222".into();
        n.shared_with = vec!["33333333-3333-4333-8333-333333333333".into()];
        n.share_permissions.insert("33333333-3333-4333-8333-333333333333".into(), json!("view"));
        n.seat_count = 2;
        n.capabilities = vec!["video".into(), "hid".into()];
        n.registration_source = "direct".into();
        st.nodes.push(n);
        st.nodes.push(NodeInfo::new("rack-c._ozma._udp.local.", "192.0.2.11"));
        st.focus.active_node_id = Some("desk-a._ozma._udp.local.".into());
        st.focus.scenario_id = Some("work".into());
        st.focus.scenario_bound = true;
        st.generation = 7;
        file.save(&st).unwrap();
    }
    write(
        &s1.join("core/settings.json"),
        &serde_json::to_vec_pretty(&json!({"version": 1, "keys": {"grid.name": {"value": "Show", "revision": 2, "writer": "grid"}, "audio.enabled": {"value": false, "revision": 1, "writer": "audio"}}})).unwrap(),
        0o600,
    );

    let x = export_to(&s1, &e1);
    assert_eq!(x["counts"]["registry_nodes_in_sidecar"], 2);
    let src = tree(&fx);
    let out = tree(&e1);
    for f in PYTHON_FILES {
        assert_eq!(out.get(f).map(|e| &e.1), src.get(f).map(|e| &e.1), "{f} differs from the source");
    }
    assert_eq!(out["nodes_meta.json"].0, 0o644);
    for (name, (mode, bytes)) in &out {
        let want = if bytes.is_none() { 0o700 } else if name == "nodes_meta.json" { 0o644 } else { 0o600 };
        assert_eq!(*mode, want, "export {name} mode {mode:o}");
    }

    let r2 = import_into(&e1, &s2, false).unwrap();
    assert_eq!(r2["result"], "imported", "{r2:#}");
    assert_eq!(r2["counts"]["registry"], json!({"nodes": 2, "focus": true, "scenario": true, "from_export": true}));
    assert_eq!(r2["counts"]["settings"]["keys"], 2);
    assert_eq!(r2["normalised"], json!([]));
    assert_eq!(core_view(&s1), core_view(&s2));
    export_to(&s2, &e2);
    assert_eq!(tree(&e1), tree(&e2), "the second export differs from the first");
}

#[tokio::test]
async fn the_core_opens_the_imported_state() {
    let t = tempfile::tempdir().unwrap();
    let (fx, s1) = (t.path().join("fx"), t.path().join("s1"));
    fixture(&fx);
    import_into(&fx, &s1, false).unwrap();
    let kid = core_keys(&s1).jwt().current_kid();
    // The binary's own setup, pointed at the core directory as G-core will.
    let setup = ozma_controller::core_auth::setup(ozma_controller::core_auth::SetupPaths {
        controller_dir: &s1.join("core"),
        state_dir: &s1,
        legacy_plain_tokens: false,
        host: Arc::new(OnceLock::new()),
    })
    .unwrap();
    for (id, token, _, _) in TOKENS {
        assert_eq!(setup.nodes.registry.node_api_token(id).as_deref(), Some(token), "{id}");
    }
    let persisted = setup.nodes.registry.persisted();
    assert_eq!(persisted.tokens.revoked.iter().cloned().collect::<Vec<_>>(), REVOKED.to_vec());
    assert_eq!(persisted.meta.len(), 2);
    assert_eq!(setup.keys.jwt().current_kid(), kid);
    assert!(setup.keys.has_key(ozma_controller_keystore::signing::CoreKey::ControllerIdentity));
    let users = ozma_controller_auth::users::UserStore::open(s1.join("core/users.json"));
    assert_eq!(users.find_by_username("alice").unwrap().email, "alice@example.test");
    assert!(!s1.join("core/node_tokens.json").exists(), "no plain token file in the core state");
}

#[test]
fn idempotent_and_refuses_to_overwrite() {
    let t = tempfile::tempdir().unwrap();
    let (fx, s1) = (t.path().join("fx"), t.path().join("s1"));
    fixture(&fx);
    import_into(&fx, &s1, false).unwrap();
    let before = tree(&s1);
    let r = import_into(&fx, &s1, false).unwrap();
    assert_eq!(r["result"], "unchanged");
    assert_eq!(tree(&s1), before, "a repeated import wrote something");
    // The core changed its state: no longer the source's, so refused...
    write(&s1.join("core/settings.json"), br#"{"version": 1, "keys": {}}"#, 0o600);
    let before = tree(&s1);
    let e = import_into(&fx, &s1, false).unwrap_err().to_string();
    assert!(e.contains("--force"), "{e}");
    assert_eq!(tree(&s1), before);
    // ...and with --force replaced, the old state kept in the backup.
    let r = import_into(&fx, &s1, true).unwrap();
    assert_eq!(r["result"], "imported");
    let moved = PathBuf::from(r["replaced_state_moved_to"].as_str().unwrap());
    assert!(moved.join("settings.json").exists());
    assert!(!s1.join("core/settings.json").exists());
    // A core state the server created itself (no import) is refused too.
    let s3 = t.path().join("s3");
    private(&s3.join("core"));
    write(&s3.join("core/nodes.json"), b"{}", 0o600);
    assert!(import_into(&fx, &s3, false).is_err());
}

fn copy_tree(from: &Path, to: &Path) {
    for (rel, (mode, bytes)) in tree(from) {
        let p = to.join(&rel);
        match bytes {
            None => {
                std::fs::create_dir_all(&p).unwrap();
                std::fs::set_permissions(&p, std::fs::Permissions::from_mode(mode)).unwrap();
            }
            Some(b) => {
                std::fs::create_dir_all(p.parent().unwrap()).unwrap();
                write(&p, &b, mode);
            }
        }
    }
    std::fs::set_permissions(to, std::fs::Permissions::from_mode(0o700)).unwrap();
}

#[test]
fn bad_inputs_fail_closed_and_write_nothing() {
    let t = tempfile::tempdir().unwrap();
    let fx = t.path().join("fx");
    fixture(&fx);
    type Mutate = fn(&Path);
    let cases: Vec<(&str, &str, Mutate)> = vec![
        ("users.json", "corrupt JSON", |d| write(&d.join("users.json"), b"{\"users\": [", 0o600)),
        ("users.json", "unknown user field", |d| {
            let mut v: Value = serde_json::from_slice(&std::fs::read(d.join("users.json")).unwrap()).unwrap();
            v["users"][0]["mfa_secret"] = json!("x");
            write(&d.join("users.json"), v.to_string().as_bytes(), 0o600);
        }),
        ("users.json", "user without id", |d| {
            let mut v: Value = serde_json::from_slice(&std::fs::read(d.join("users.json")).unwrap()).unwrap();
            v["users"][1]["id"] = json!("");
            write(&d.join("users.json"), v.to_string().as_bytes(), 0o600);
        }),
        ("users.json", "unknown role", |d| {
            let mut v: Value = serde_json::from_slice(&std::fs::read(d.join("users.json")).unwrap()).unwrap();
            v["users"][1]["role"] = json!("superuser");
            write(&d.join("users.json"), v.to_string().as_bytes(), 0o600);
        }),
        ("node_tokens.json", "truncated (partial write)", |d| {
            let b = std::fs::read(d.join("node_tokens.json")).unwrap();
            write(&d.join("node_tokens.json"), &b[..b.len() / 2], 0o600);
        }),
        ("node_tokens.json", "unknown source", |d| {
            let s = String::from_utf8(std::fs::read(d.join("node_tokens.json")).unwrap()).unwrap().replace("\"manual\"", "\"phone\"");
            write(&d.join("node_tokens.json"), s.as_bytes(), 0o600);
        }),
        ("node_tokens.json", "unknown entry field", |d| {
            let s = String::from_utf8(std::fs::read(d.join("node_tokens.json")).unwrap()).unwrap().replace("\"source\": \"manual\"", "\"source\": \"manual\", \"note\": 1");
            write(&d.join("node_tokens.json"), s.as_bytes(), 0o600);
        }),
        ("node_tokens.json", "tombstone for a node with a token", |d| {
            let s = String::from_utf8(std::fs::read(d.join("node_tokens.json")).unwrap()).unwrap().replace("\"never-g._ozma._udp.local.\"", "\"rack-c._ozma._udp.local.\"");
            write(&d.join("node_tokens.json"), s.as_bytes(), 0o600);
        }),
        ("nodes_meta.json", "corrupt JSON", |d| write(&d.join("nodes_meta.json"), b"{\"a\": ", 0o644)),
        ("nodes_meta.json", "unknown key", |d| write(&d.join("nodes_meta.json"), br#"{"a": {"vm_guest_ip": "10.0.0.1", "mac": "x"}}"#, 0o644)),
        ("mesh_registry.json", "corrupt JSON", |d| write(&d.join("mesh_registry.json"), b"{", 0o600)),
        ("mesh_registry.json", "unknown top-level field", |d| {
            let mut v: Value = serde_json::from_slice(&std::fs::read(d.join("mesh_registry.json")).unwrap()).unwrap();
            v["pending"] = json!({});
            write(&d.join("mesh_registry.json"), v.to_string().as_bytes(), 0o600);
        }),
        ("key.json", "corrupt key store blob", |d| write(&d.join("key_data/key.json"), br#"{"version": 1}"#, 0o600)),
        ("controller-jwt.key", "missing JWT key", |d| std::fs::remove_file(d.join("state/controller-jwt.key")).unwrap()),
        ("controller-jwt.key", "truncated JWT key envelope", |d| {
            let b = std::fs::read(d.join("state/controller-jwt.key")).unwrap();
            write(&d.join("state/controller-jwt.key"), &b[..b.len() - 9], 0o600);
        }),
        ("controller-master.key", "missing master key", |d| std::fs::remove_file(d.join("state/controller-master.key")).unwrap()),
        ("mesh CA", "certificate without its key", |d| std::fs::remove_file(d.join("mesh_ca/mesh-ca.key.pem")).unwrap()),
        ("mesh CA", "corrupt certificate", |d| write(&d.join("mesh_ca/mesh-ca.cert.pem"), b"-----BEGIN CERTIFICATE-----\nAAAA\n-----END CERTIFICATE-----\n", 0o600)),
        ("re-wrap", "interrupted master re-wrap", |d| write(&d.join("state/controller-keystore-rewrap.json"), b"{}", 0o600)),
        ("ozma-core-export.json", "unknown sidecar field", |d| {
            write(&d.join("ozma-core-export.json"), br#"{"format": "ozma-core-export", "version": 1, "registry": {"nodes": []}, "extra": 1}"#, 0o600)
        }),
        ("ozma-core-export.json", "unknown node field", |d| {
            write(&d.join("ozma-core-export.json"), br#"{"format": "ozma-core-export", "version": 1, "registry": {"nodes": [{"id": "n", "host": "h", "port": 1, "role": "r", "hw": "h", "fw_version": "f", "proto_version": 1, "api_token": "t"}]}}"#, 0o600)
        }),
        ("users.json", "symlink", |d| {
            std::fs::rename(d.join("users.json"), d.join("users.real.json")).unwrap();
            std::os::unix::fs::symlink(d.join("users.real.json"), d.join("users.json")).unwrap();
        }),
    ];
    for (i, (file, what, mutate)) in cases.into_iter().enumerate() {
        let src = t.path().join(format!("case-{i}"));
        copy_tree(&fx, &src);
        mutate(&src);
        let state = t.path().join(format!("state-{i}"));
        let e = import_into(&src, &state, false).expect_err(what);
        let msg = format!("{e:#}");
        assert!(msg.contains(file) || (file == "mesh CA" && msg.contains("mesh")) || (file == "re-wrap" && msg.contains("re-wrap")), "{what}: error does not name {file}: {msg}");
        assert!(!state.exists(), "{what}: the failed import left {}", state.display());
        for (_, token, _, _) in TOKENS {
            assert!(!msg.contains(token), "{what}: the error quotes a token");
        }
        // An existing state directory is left as it was.
        let state = t.path().join(format!("existing-{i}"));
        private(&state);
        let before = tree(&state);
        assert!(import_into(&src, &state, false).is_err());
        assert_eq!(tree(&state), before, "{what}: wrote into an existing state directory");
    }
}

fn run_paused(args: &[&str], step: &str) {
    let mut child = Command::new(BIN)
        .args(args)
        .env(state_migration::PAUSE_ENV, step)
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut lines = BufReader::new(child.stderr.take().unwrap()).lines();
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        let line = lines.next().expect("the import ended without pausing").unwrap();
        if line == format!("paused at {step}") {
            break;
        }
        assert!(Instant::now() < deadline, "no pause at {step}");
    }
    child.kill().unwrap(); // SIGKILL
    child.wait().unwrap();
}

#[test]
fn a_kill_at_any_step_leaves_the_old_or_the_new_state() {
    let t = tempfile::tempdir().unwrap();
    let (fx, other) = (t.path().join("fx"), t.path().join("other"));
    fixture(&fx);
    fixture(&other);
    let reference = t.path().join("reference");
    import_into(&fx, &reference, false).unwrap();
    // A source without the core's key store root gets a new root on every
    // import, so compare everything else.
    let view = |s: &Path| {
        let mut v = core_view(s);
        let files = v["files"].as_object_mut().unwrap();
        files.remove("state/controller-keystore.key");
        files.remove("state/controller-keystore.json");
        v
    };
    let new_view = view(&reference);
    for step in ["backup", "staging", "staged", "swapped"] {
        // First import: no state before.
        let state = t.path().join(format!("first-{step}"));
        let (f, s) = (fx.to_string_lossy().to_string(), state.to_string_lossy().to_string());
        run_paused(&["state", "import", "--from", &f, "--state", &s], step);
        if step == "swapped" {
            assert_eq!(view(&state), new_view, "{step}: incomplete new state");
        } else {
            assert!(!state.join("core").exists(), "{step}: a core state appeared before the swap");
        }
        let r = import_into(&fx, &state, false).unwrap();
        assert!(r["result"] == "imported" || (step == "swapped" && r["result"] == "unchanged"), "{step}: {r:#}");
        assert_eq!(view(&state), new_view);
        assert!(!std::fs::read_dir(&state).unwrap().any(|e| e.unwrap().file_name().to_string_lossy().starts_with(".import-")), "{step}: staging left");

        // Forced import over an existing state.
        let state = t.path().join(format!("force-{step}"));
        import_into(&other, &state, false).unwrap();
        let old_view = view(&state);
        let s = state.to_string_lossy().to_string();
        run_paused(&["state", "import", "--from", &f, "--state", &s, "--force"], step);
        let now = view(&state);
        if step == "swapped" {
            assert_eq!(now, new_view, "{step}: incomplete new state");
        } else {
            assert_eq!(now, old_view, "{step}: the old state changed before the swap");
        }
        let r = import_into(&fx, &state, true).unwrap();
        assert!(r["result"] == "imported" || r["result"] == "unchanged");
        assert_eq!(view(&state), new_view);
        // The replaced state survives somewhere under backups/.
        let kept = tree(&state.join("backups"))
            .iter()
            .filter(|(k, v)| k.ends_with("core/state/controller-jwt.key") || (k.ends_with("core-replaced/state/controller-jwt.key") && v.1.is_some()))
            .count();
        assert!(kept >= 1, "{step}: the replaced state was not kept");
    }
}

#[test]
fn permissions_are_private() {
    let t = tempfile::tempdir().unwrap();
    let (fx, s1) = (t.path().join("fx"), t.path().join("s1"));
    fixture(&fx);
    // A loose source file mode is not carried over.
    std::fs::set_permissions(fx.join("nodes_meta.json"), std::fs::Permissions::from_mode(0o644)).unwrap();
    import_into(&fx, &s1, false).unwrap();
    for (name, (mode, bytes)) in tree(&s1) {
        let want = if bytes.is_none() { 0o700 } else { 0o600 };
        assert_eq!(mode, want, "{name} has mode {mode:o}");
    }
    assert_eq!(std::fs::metadata(&s1).unwrap().permissions().mode() & 0o777, 0o700);
}

#[test]
fn no_secret_is_printed() {
    let t = tempfile::tempdir().unwrap();
    let (fx, s1, e1) = (t.path().join("fx"), t.path().join("s1"), t.path().join("e1"));
    fixture(&fx);
    let mut secrets: Vec<String> = TOKENS.iter().map(|t| t.1.to_string()).collect();
    secrets.extend(HASHES.iter().map(|h| h.to_string()));
    let jwt: Value = serde_json::from_slice(&std::fs::read(fx.join("state/controller-jwt.key")).unwrap()).unwrap();
    secrets.push(jwt["ct"].as_str().unwrap().to_string());
    let master = std::fs::read(fx.join("state/controller-master.key")).unwrap();
    {
        use base64::Engine;
        secrets.push(master.iter().map(|b| format!("{b:02x}")).collect());
        secrets.push(base64::engine::general_purpose::STANDARD.encode(&master));
        secrets.push(base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(&master));
    }
    let pem = std::fs::read_to_string(fx.join("mesh_ca/mesh-ca.key.pem")).unwrap();
    secrets.push(pem.lines().nth(1).unwrap().to_string());
    let s = |p: &Path| p.to_string_lossy().to_string();
    let mut outputs = Vec::new();
    for args in [
        vec!["state", "import", "--from", &s(&fx), "--state", &s(&s1)],
        vec!["state", "export", "--state", &s(&s1), "--to", &s(&e1)],
        vec!["state", "import", "--from", &s(&e1), "--state", &s(&s1), "--force"],
    ] {
        let o = Command::new(BIN).args(&args).output().unwrap();
        assert!(o.status.success(), "{args:?}: {}", String::from_utf8_lossy(&o.stderr));
        outputs.push(o);
    }
    // A failing import with a bad token entry.
    let bad = t.path().join("bad");
    copy_tree(&fx, &bad);
    let text = std::fs::read_to_string(bad.join("node_tokens.json")).unwrap().replace("\"manual\"", &format!("\"{}\"", TOKENS[0].1));
    write(&bad.join("node_tokens.json"), text.as_bytes(), 0o600);
    let o = Command::new(BIN).args(["state", "import", "--from", &s(&bad), "--state", &s(&t.path().join("s9"))]).output().unwrap();
    assert!(!o.status.success());
    outputs.push(o);
    for o in outputs {
        let all = format!("{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr));
        assert!(!all.contains("PRIVATE KEY"), "{all}");
        for sec in &secrets {
            assert!(!all.contains(sec.as_str()), "printed a secret: {all}");
        }
    }
}

#[test]
fn python_tolerances_are_normalised_and_reported() {
    let t = tempfile::tempdir().unwrap();
    let (fx, s1, e1) = (t.path().join("fx"), t.path().join("s1"), t.path().join("e1"));
    fixture(&fx);
    // NodeTokenStore accepts a bare map with integer times; nodes_meta in
    // insertion order; neither is what Python itself writes.
    write(&fx.join("node_tokens.json"), br#"{"b": {"token": " tb ", "source": "rotation", "updated_at": 5}, "a": {"token": "ta"}}"#, 0o600);
    write(&fx.join("nodes_meta.json"), br#"{"z": {"vm_guest_ip": "10.0.0.2"}, "a": {"vm_guest_ip": "10.0.0.1"}}"#, 0o644);
    let r = import_into(&fx, &s1, false).unwrap();
    assert_eq!(r["normalised"].as_array().unwrap().len(), 2, "{r:#}");
    export_to(&s1, &e1);
    assert_eq!(
        std::fs::read_to_string(e1.join("node_tokens.json")).unwrap(),
        "{\n  \"nodes\": {\n    \"a\": {\n      \"source\": \"manual\",\n      \"token\": \"ta\",\n      \"updated_at\": 0.0\n    },\n    \"b\": {\n      \"source\": \"rotation\",\n      \"token\": \"tb\",\n      \"updated_at\": 5.0\n    }\n  },\n  \"revoked\": [],\n  \"version\": 1\n}\n"
    );
    assert_eq!(
        std::fs::read_to_string(e1.join("nodes_meta.json")).unwrap(),
        "{\n  \"a\": {\n    \"vm_guest_ip\": \"10.0.0.1\"\n  },\n  \"z\": {\n    \"vm_guest_ip\": \"10.0.0.2\"\n  }\n}"
    );
}
