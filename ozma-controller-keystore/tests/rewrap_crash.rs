// SPDX-License-Identifier: AGPL-3.0-only
//! Re-wrap crash test: kill `ozma-keystore rewrap` (SIGKILL) at every step,
//! recover, and check every key loads under exactly one master with its
//! public key unchanged.

use std::io::{BufRead, BufReader};
use std::path::Path;
use std::process::{Command, Stdio};

use ozma_controller_keystore::at_rest::KeyPaths;
use ozma_controller_keystore::rewrap::{self, NewMaster, Recovery};
use ozma_controller_keystore::{KeyError, KeyStore, KeyStoreOptions, MasterSpec};

const BIN: &str = env!("CARGO_BIN_EXE_ozma-keystore");

fn setup(dir: &Path) -> (KeyPaths, Vec<(String, String)>, String) {
    let paths = KeyPaths::for_controller(dir);
    let master = paths.load_master_key(true).unwrap();
    let (reg, _, _) = ozma_controller_keystore::registry::create_for_tests(&master).unwrap();
    let text = ozma_controller_keystore::pyjson::indent2(&ozma_controller_keystore::pyjson::J::from_value(&reg, false)).unwrap();
    ozma_controller_keystore::fsio::write_private(&paths.registry, text.as_bytes()).unwrap();
    let store = KeyStore::open(paths.clone(), KeyStoreOptions::default()).unwrap();
    let snap = snapshot(&store);
    (paths, snap, store.root_key_id().unwrap())
}

fn snapshot(store: &KeyStore) -> Vec<(String, String)> {
    store.public_keys(0).into_iter().map(|k| (k.purpose.to_string(), k.key_id)).collect()
}

fn cmd(dir: &Path) -> Command {
    let mut c = Command::new(BIN);
    c.arg("--controller-dir").arg(dir);
    for v in ["OZMA_CONTROLLER_MASTER_KEY_FILE", "OZMA_CONTROLLER_KEY_PASSPHRASE_FILE", "OZMA_JWT_KEY_FILE", "OZMA_AUDIT_HMAC_KEY_FILE"] {
        c.env_remove(v);
    }
    c
}

/// Run a re-wrap that stops at `step`, then SIGKILL it.
fn kill_at(dir: &Path, step: u32) {
    let mut child = cmd(dir)
        .args(["rewrap", "--generate", "--test-pause-after", &step.to_string()])
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut line = String::new();
    BufReader::new(child.stderr.take().unwrap()).read_line(&mut line).unwrap();
    assert_eq!(line.trim(), format!("PAUSE {step}"), "step {step}");
    unsafe {
        libc::kill(child.id() as i32, libc::SIGKILL);
    }
    child.wait().unwrap();
}

#[test]
fn kill_mid_rewrite_then_recover() {
    // Envelopes: JWT key, root, registry; plus the generated master: 4 files.
    // Steps: 1 journal, 2-5 staged, 6 commit, 7-10 renames.
    for step in 1..=10u32 {
        let d = tempfile::tempdir().unwrap();
        let (paths, before, root_id) = setup(d.path());
        let old_master = std::fs::read(paths.default_master_path()).unwrap();
        kill_at(d.path(), step);
        assert!(
            matches!(KeyStore::open(paths.clone(), KeyStoreOptions::default()), Err(KeyError::RewrapPending(_))),
            "step {step}: the store refuses to open mid re-wrap"
        );
        let r = rewrap::recover(&paths).unwrap();
        let store = KeyStore::open(paths.clone(), KeyStoreOptions::default()).unwrap();
        assert_eq!(snapshot(&store), before, "step {step}: every key is unchanged");
        assert_eq!(store.root_key_id().unwrap(), root_id);
        let master_now = std::fs::read(paths.default_master_path()).unwrap();
        if step <= 5 {
            assert!(matches!(r, Recovery::RolledBack(_)), "step {step}: {r:?}");
            assert_eq!(master_now, old_master, "rolled back to the old master");
        } else {
            assert!(matches!(r, Recovery::RolledForward(_)), "step {step}: {r:?}");
            assert_ne!(master_now, old_master, "rolled forward to the new master");
        }
        let leftovers: Vec<_> = walk(d.path()).into_iter().filter(|p| p.ends_with(".rewrap") || p.ends_with(".tmp")).collect();
        assert!(leftovers.is_empty(), "step {step}: {leftovers:?}");
        assert_eq!(rewrap::recover(&paths).unwrap(), Recovery::Clean);
    }
}

fn walk(dir: &Path) -> Vec<String> {
    let mut out = Vec::new();
    for e in std::fs::read_dir(dir).unwrap().flatten() {
        let p = e.path();
        if p.is_dir() {
            out.extend(walk(&p));
        } else {
            out.push(p.display().to_string());
        }
    }
    out
}

#[test]
fn rewrap_to_passphrase_and_back() {
    let d = tempfile::tempdir().unwrap();
    let (paths, before, _) = setup(d.path());
    let pass = d.path().join("pass");
    ozma_controller_keystore::fsio::write_private(&pass, b"an operator passphrase, long enough\n").unwrap();
    let r = rewrap::rewrap(&paths, NewMaster::Spec(MasterSpec::Passphrase(pass.clone())), None).unwrap();
    assert_eq!(r.rewrapped.len(), 3);
    // The old master no longer opens the envelopes; the passphrase does.
    assert!(KeyStore::open(paths.clone(), KeyStoreOptions::default()).is_err());
    let mut with_pass = paths.clone();
    with_pass.passphrase_file = Some(pass);
    let store = KeyStore::open(with_pass.clone(), KeyStoreOptions::default()).unwrap();
    assert_eq!(snapshot(&store), before);
    drop(store);
    rewrap::rewrap(&with_pass, NewMaster::Generate, None).unwrap_err();
    std::fs::remove_file(paths.default_master_path()).unwrap();
    let r = rewrap::rewrap(&with_pass, NewMaster::Generate, None).unwrap();
    assert!(!r.notes.is_empty(), "the operator is told to unset the passphrase variable");
    assert_eq!(snapshot(&KeyStore::open(paths, KeyStoreOptions::default()).unwrap()), before);
}

#[test]
fn a_wrong_master_aborts_before_writing() {
    let d = tempfile::tempdir().unwrap();
    let (paths, _, _) = setup(d.path());
    ozma_controller_keystore::fsio::write_private(&paths.default_master_path(), &[9u8; 32]).unwrap();
    assert!(matches!(rewrap::rewrap(&paths, NewMaster::Generate, None), Err(KeyError::Decrypt(_))));
    assert!(std::fs::symlink_metadata(paths.rewrap_journal()).is_err());
}
