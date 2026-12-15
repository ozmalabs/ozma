// SPDX-License-Identifier: AGPL-3.0-only
//! X.509 mesh CA at rest: SIGKILL `ozma-keystore mesh-ca-rotate` after each
//! of its steps (stage, archive, install) and recover; a master re-wrap with
//! the CA killed at each of its steps; the legacy `OZMA_MESH_CA_DIR` import
//! and reverse export round trip.

use std::io::{BufRead, BufReader};
use std::path::Path;
use std::process::{Command, Stdio};

use ozma_controller_keystore::at_rest::KeyPaths;
use ozma_controller_keystore::mesh_x509::feed::canonical_body;
use ozma_controller_keystore::mesh_x509::x509::{self, Cert};
use ozma_controller_keystore::mesh_x509::{ca, format_timestamp, MeshCaX509Options, Recovery};
use ozma_controller_keystore::rewrap::{self, NewMaster};
use ozma_controller_keystore::{KeyError, KeyStore, KeyStoreOptions};

const BIN: &str = env!("CARGO_BIN_EXE_ozma-keystore");

fn opts() -> KeyStoreOptions {
    KeyStoreOptions { mesh_ca_x509: MeshCaX509Options::existing_only(), ..Default::default() }
}

fn open(paths: &KeyPaths) -> KeyStore {
    KeyStore::open(paths.clone(), opts()).unwrap()
}

/// (current key ID, previous key ID, previous can sign).
fn snapshot(store: &KeyStore) -> (String, Option<String>, bool) {
    let keys = store.mesh_ca_x509_keys().unwrap();
    let cur = keys.iter().find(|k| k.current).unwrap().key_id.clone();
    let prev = keys.iter().find(|k| !k.current);
    (cur, prev.map(|p| p.key_id.clone()), prev.is_some_and(|p| p.can_sign))
}

fn now() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs() as i64
}

/// The CA signs a leaf TBS and, with `previous`, a feed body as the previous CA.
fn signs(store: &KeyStore, previous: bool) {
    let s = store.mesh_ca_x509().unwrap().unwrap();
    let (key, _) = x509::EcKey::generate();
    let subject = x509::name(&[(x509::OID_CN, "node-s")]);
    let t = now();
    let tbs = x509::tbs(&x509::TbsFields {
        serial: &x509::random_serial(),
        issuer_der: &s.current.cert.subject_der,
        not_before: t - 300,
        not_after: t + 86_400,
        subject_der: &subject,
        spki_der: &key.spki().der,
        extensions: vec![
            (&[2, 5, 29, 19], true, x509::basic_constraints(false, None)),
            (&[2, 5, 29, 15], true, x509::key_usage(&[0])),
            (&[2, 5, 29, 35], false, x509::authority_key_identifier(&s.current.cert.spki)),
            (&[2, 5, 29, 17], false, x509::san_dns(&["node-s"])),
        ],
    });
    let sig = store.mesh_ca_x509_sign_tbs(&s.current.key_id(), &tbs).unwrap();
    assert!(Cert::parse(&x509::assemble(&tbs, &sig)).unwrap().signed_by(&s.current.cert.spki));
    if previous {
        let p = s.previous.as_ref().unwrap();
        let body = canonical_body(&format_timestamp(t), &format_timestamp(t + 60), &p.ca.key_id(), &[]).unwrap();
        assert!(p.ca.cert.spki.verify(&body, &store.mesh_ca_x509_sign_feed(&p.ca.key_id(), &body).unwrap()));
    }
}

fn setup(dir: &Path) -> KeyPaths {
    let paths = KeyPaths::for_controller(dir);
    paths.load_master_key(true).unwrap();
    open(&paths).mesh_ca_x509_create().unwrap();
    paths
}

fn cmd(dir: &Path) -> Command {
    let mut c = Command::new(BIN);
    c.arg("--controller-dir").arg(dir);
    for v in ["OZMA_CONTROLLER_MASTER_KEY_FILE", "OZMA_CONTROLLER_KEY_PASSPHRASE_FILE", "OZMA_JWT_KEY_FILE", "OZMA_AUDIT_HMAC_KEY_FILE", "OZMA_MESH_CA_DIR", "OZMA_MESH_CA_ENABLED"] {
        c.env_remove(v);
    }
    c
}

fn kill_at(dir: &Path, args: &[&str], step: u32) {
    let mut child = cmd(dir).args(args).args(["--test-pause-after", &step.to_string()]).stdout(Stdio::null()).stderr(Stdio::piped()).spawn().unwrap();
    let mut line = String::new();
    BufReader::new(child.stderr.take().unwrap()).read_line(&mut line).unwrap();
    assert_eq!(line.trim(), format!("PAUSE {step}"), "step {step}");
    unsafe {
        libc::kill(child.id() as i32, libc::SIGKILL);
    }
    child.wait().unwrap();
}

fn leftovers(dir: &Path) -> Vec<String> {
    let mut out = Vec::new();
    for e in std::fs::read_dir(dir).unwrap().flatten() {
        let p = e.path();
        if p.is_dir() {
            out.extend(leftovers(&p));
        } else {
            let s = p.display().to_string();
            if s.ends_with(".tmp") || s.ends_with(".rewrap") || s.ends_with(ca::NEXT) {
                out.push(s);
            }
        }
    }
    out
}

#[test]
fn rotation_killed_at_each_step_recovers() {
    // Steps: 1 next.json staged, 2 previous.json archived (commit), 3 installed.
    for prior_rotation in [false, true] {
        for step in 1..=3u32 {
            let d = tempfile::tempdir().unwrap();
            let paths = setup(d.path());
            if prior_rotation {
                open(&paths).mesh_ca_x509_rotate(3600, None).unwrap();
            }
            let before = snapshot(&open(&paths));
            kill_at(d.path(), &["mesh-ca-rotate", "--overlap-secs", "3600"], step);
            let x = ca::dir(&paths.state_dir);
            assert_eq!(x.join(ca::NEXT).exists(), step < 3, "step {step}: staged pair present until the install");
            let store = open(&paths);
            let after = snapshot(&store);
            if step == 1 {
                assert_eq!(after, before, "step {step} (prior {prior_rotation}): rolled back, the CA and its previous unchanged");
            } else {
                assert_ne!(after.0, before.0, "step {step}: rolled forward to the new CA");
                assert_eq!((after.1.as_deref(), after.2), (Some(before.0.as_str()), true), "step {step}: the old CA is the previous one and still signs");
            }
            assert!(leftovers(d.path()).is_empty(), "step {step}: {:?}", leftovers(d.path()));
            signs(&store, after.2);
            assert_eq!(store.mesh_ca_x509_recover().unwrap(), Recovery::Clean);
        }
    }
}

#[test]
fn recovery_never_installs_a_bad_staged_pair() {
    let d = tempfile::tempdir().unwrap();
    let paths = setup(d.path());
    let before = snapshot(&open(&paths));
    let x = ca::dir(&paths.state_dir);
    // A torn temp file is dropped.
    std::fs::write(x.join("next.json.tmp"), b"{\"version\":").unwrap();
    assert_eq!(snapshot(&open(&paths)), before);
    assert!(!x.join("next.json.tmp").exists());
    // A staged pair whose key does not match its certificate is refused, and kept for the operator.
    let cur: serde_json::Value = serde_json::from_slice(&std::fs::read(x.join(ca::CURRENT)).unwrap()).unwrap();
    let other = tempfile::tempdir().unwrap();
    let opaths = setup(other.path());
    let ocur: serde_json::Value = serde_json::from_slice(&std::fs::read(ca::dir(&opaths.state_dir).join(ca::CURRENT)).unwrap()).unwrap();
    let mut bad = cur.clone();
    bad["certificate_pem"] = ocur["certificate_pem"].clone();
    ozma_controller_keystore::fsio::write_private(&x.join(ca::NEXT), serde_json::to_string(&bad).unwrap().as_bytes()).unwrap();
    let store = open(&paths);
    assert!(matches!(store.mesh_ca_x509(), Err(KeyError::Invalid(_))));
    assert!(x.join(ca::NEXT).exists());
    std::fs::remove_file(x.join(ca::NEXT)).unwrap();
    assert_eq!(snapshot(&open(&paths)), before);
}

#[test]
fn rewrap_covers_the_x509_ca_and_survives_a_kill_at_each_step() {
    // jwt key, root, current.json, previous.json, registry, master: 6 files;
    // 1 journal, 2-7 staged, 8 commit, 9-14 renames.
    for step in 1..=14u32 {
        let d = tempfile::tempdir().unwrap();
        let paths = setup(d.path());
        let master = paths.load_master_key(false).unwrap();
        let (reg, _, _) = ozma_controller_keystore::registry::create_for_tests(&master).unwrap();
        ozma_controller_keystore::fsio::write_private(&paths.registry, serde_json::to_string_pretty(&reg).unwrap().as_bytes()).unwrap();
        let store = open(&paths);
        store.root_key_id().unwrap();
        store.mesh_ca_x509_rotate(3600, None).unwrap();
        let before = snapshot(&store);
        drop(store);
        let old_master = std::fs::read(paths.default_master_path()).unwrap();
        kill_at(d.path(), &["rewrap", "--generate"], step);
        rewrap::recover(&paths).unwrap();
        let store = open(&paths);
        assert_eq!(snapshot(&store), before, "step {step}");
        signs(&store, true);
        let changed = std::fs::read(paths.default_master_path()).unwrap() != old_master;
        assert_eq!(changed, step >= 8, "step {step}");
        assert!(leftovers(d.path()).is_empty(), "step {step}: {:?}", leftovers(d.path()));
    }
    // Uninterrupted: both CA files are re-wrapped.
    let d = tempfile::tempdir().unwrap();
    let paths = setup(d.path());
    open(&paths).mesh_ca_x509_rotate(3600, None).unwrap();
    let r = rewrap::rewrap(&paths, NewMaster::Generate, None).unwrap();
    let x = ca::dir(&paths.state_dir);
    assert!(r.rewrapped.contains(&x.join(ca::CURRENT)) && r.rewrapped.contains(&x.join(ca::PREVIOUS)), "{:?}", r.rewrapped);
    signs(&open(&paths), true);
}

fn files(dir: &Path) -> Vec<(String, Vec<u8>)> {
    let mut v: Vec<(String, Vec<u8>)> = std::fs::read_dir(dir).unwrap().flatten().map(|e| (e.file_name().to_string_lossy().to_string(), std::fs::read(e.path()).unwrap())).collect();
    v.sort();
    v
}

#[test]
fn legacy_import_and_reverse_export_round_trip() {
    use std::os::unix::fs::PermissionsExt;
    let a = tempfile::tempdir().unwrap();
    let pa = setup(a.path());
    let sa = open(&pa);
    sa.mesh_ca_x509_rotate(3600, None).unwrap();
    let snap = snapshot(&sa);
    // Export A as a legacy directory.
    let legacy = a.path().join("legacy");
    sa.mesh_ca_x509_export(&legacy, false).unwrap();
    let names: Vec<String> = files(&legacy).into_iter().map(|(n, _)| n).collect();
    assert_eq!(names, ["mesh-ca.cert.pem", "mesh-ca.key.pem", "mesh-ca.previous.cert.pem", "mesh-ca.previous.key.pem", "mesh-ca.rotation.json"]);
    for (n, _) in files(&legacy) {
        assert_eq!(std::fs::metadata(legacy.join(&n)).unwrap().permissions().mode() & 0o777, 0o600, "{n}");
    }
    let rotation: serde_json::Value = serde_json::from_slice(&std::fs::read(legacy.join("mesh-ca.rotation.json")).unwrap()).unwrap();
    assert_eq!(rotation["previous_fingerprint"].as_str(), snap.1.as_deref());
    assert_eq!(rotation["previous_key_present"], true);
    assert!(matches!(sa.mesh_ca_x509_export(&legacy, false), Err(KeyError::Conflict(_))), "an existing pair is not replaced without overwrite");
    let original = files(&legacy);

    // Import into B: same CA, same previous, same overlap deadline string.
    let b = tempfile::tempdir().unwrap();
    let pb = KeyPaths::for_controller(b.path());
    let sb = open(&pb);
    let imp = sb.mesh_ca_x509_import(&legacy, false).unwrap();
    assert_eq!((imp.key_id.as_str(), imp.previous_key_id.as_deref(), imp.previous_key), (snap.0.as_str(), snap.1.as_deref(), true));
    assert_eq!(imp.overlap_until.as_deref(), rotation["overlap_until"].as_str());
    assert_eq!(snapshot(&sb), snap);
    signs(&sb, true);
    assert_eq!(files(&legacy), original, "the legacy directory is left as it was");
    assert!(matches!(sb.mesh_ca_x509_import(&legacy, false), Err(KeyError::Conflict(_))));
    // The store's envelope: key_at_rest, purpose mesh-ca-x509, under B's master.
    let cur: serde_json::Value = serde_json::from_slice(&std::fs::read(ca::dir(&pb.state_dir).join(ca::CURRENT)).unwrap()).unwrap();
    assert_eq!((cur["private_key_enc"]["alg"].as_str(), cur["private_key_enc"]["purpose"].as_str()), (Some("AES-256-GCM"), Some("mesh-ca-x509")));
    assert!(!serde_json::to_string(&cur).unwrap().contains("PRIVATE KEY"));

    // Reverse export from B reproduces A's export byte for byte.
    let back = b.path().join("back");
    sb.mesh_ca_x509_export(&back, false).unwrap();
    assert_eq!(files(&back), original);

    // Ending the overlap and exporting over the directory drops the previous key file.
    sb.mesh_ca_x509_set_overlap(0).unwrap();
    sb.mesh_ca_x509_export(&back, true).unwrap();
    let names: Vec<String> = files(&back).into_iter().map(|(n, _)| n).collect();
    assert!(!names.contains(&"mesh-ca.previous.key.pem".to_string()));
    let rotation: serde_json::Value = serde_json::from_slice(&std::fs::read(back.join("mesh-ca.rotation.json")).unwrap()).unwrap();
    assert_eq!(rotation["previous_key_present"], false);

    // Python's staged-pair rule: a complete staged pair is what Python installs next.
    let staged = b.path().join("staged");
    std::fs::create_dir_all(&staged).unwrap();
    for (from, to) in [("mesh-ca.cert.pem", "mesh-ca.next.cert.pem"), ("mesh-ca.key.pem", "mesh-ca.next.key.pem"), ("mesh-ca.previous.cert.pem", "mesh-ca.cert.pem"), ("mesh-ca.previous.key.pem", "mesh-ca.key.pem")] {
        std::fs::copy(legacy.join(from), staged.join(to)).unwrap();
    }
    let c = tempfile::tempdir().unwrap();
    let sc = open(&KeyPaths::for_controller(c.path()));
    let imp = sc.mesh_ca_x509_import(&staged, false).unwrap();
    assert!(imp.from_staged);
    assert_eq!(imp.key_id, snap.0);
    // A lone staged file is ignored (Python discards it).
    std::fs::remove_file(staged.join("mesh-ca.next.key.pem")).unwrap();
    let imp = sc.mesh_ca_x509_import(&staged, true).unwrap();
    assert_eq!((imp.key_id.as_str(), imp.from_staged), (snap.1.as_deref().unwrap(), false));
    // A key that does not match its certificate is refused.
    std::fs::copy(legacy.join("mesh-ca.key.pem"), staged.join("mesh-ca.key.pem")).unwrap();
    assert!(matches!(sc.mesh_ca_x509_import(&staged, true), Err(KeyError::Invalid(_))));
    // An empty directory holds nothing to import.
    let empty = c.path().join("empty");
    std::fs::create_dir_all(&empty).unwrap();
    assert!(matches!(sc.mesh_ca_x509_import(&empty, true), Err(KeyError::Missing(_))));
}

#[test]
fn first_use_imports_the_configured_legacy_dir_or_creates() {
    let a = tempfile::tempdir().unwrap();
    let pa = setup(a.path());
    let legacy = a.path().join("legacy");
    open(&pa).mesh_ca_x509_export(&legacy, false).unwrap();
    let want = snapshot(&open(&pa));
    let enabled = |legacy: Option<std::path::PathBuf>| KeyStoreOptions {
        mesh_ca_x509: MeshCaX509Options { enabled: true, legacy_dir: legacy, create_if_missing: true },
        ..Default::default()
    };
    // With a legacy pair: imported, not regenerated.
    let b = tempfile::tempdir().unwrap();
    let sb = KeyStore::open(KeyPaths::for_controller(b.path()), enabled(Some(legacy.clone()))).unwrap();
    assert!(!ca::exists(&ca::dir(&b.path().join("state"))), "opening writes nothing");
    assert_eq!(snapshot(&sb), want);
    // Without one: created once, then stable.
    let c = tempfile::tempdir().unwrap();
    let pc = KeyPaths::for_controller(c.path());
    let first = snapshot(&KeyStore::open(pc.clone(), enabled(Some(c.path().join("none")))).unwrap());
    assert_eq!(snapshot(&KeyStore::open(pc.clone(), enabled(None)).unwrap()), first);
    // Disabled: nothing listed, nothing created.
    let d = tempfile::tempdir().unwrap();
    let sd = KeyStore::open(KeyPaths::for_controller(d.path()), KeyStoreOptions::default()).unwrap();
    assert!(sd.mesh_ca_x509_keys().unwrap().is_empty());
    assert!(!ca::dir(&d.path().join("state")).exists());
}
