// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Additional private resources and all-or-nothing storage recovery checks.
use super::*;
use ozma_capability::leases::{Holder, EPOCH_FILE, MARKER_FILE};
use rusqlite::{Connection, OpenFlags};
use std::os::unix::fs::MetadataExt;

pub(super) const SESSION: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
pub(super) const ASSETS: [&str; 3] = ["master.m3u8", "240p/index.m3u8", "240p/segment_00000.ts"];

pub(super) fn seed(root: &Path, large_direct: bool) {
    let script = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("src/shadow/sqlite/progress_write_test/dispatch/unix/stores.py");
    assert!(std::process::Command::new("python3")
        .arg("-IB")
        .arg(script)
        .args(large_direct.then_some("large-direct"))
        .current_dir(root)
        .env_clear()
        .env("PATH", env::var_os("PATH").unwrap())
        .status()
        .unwrap()
        .success());
    assert!(valid(root));
}

fn private(path: &Path, directory: bool) -> bool {
    fs::symlink_metadata(path).is_ok_and(|m| {
        m.mode() & 0o077 == 0
            && if directory {
                m.is_dir()
            } else {
                m.is_file() && m.nlink() == 1 && m.len() > 0
            }
    })
}

pub(super) fn read(path: &Path) -> rusqlite::Result<Connection> {
    Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )
}

// These probes have fixed fixture paths; no filename is taken from the request or DB.
pub(super) fn valid(root: &Path) -> bool {
    let compat = root.join("compat/compat.sqlite");
    let package = root.join("hls").join(SESSION);
    if !private(&compat, false) || !private(&package, true) || !private(&package.join("240p"), true)
    {
        return false;
    }
    let mapping = read(&compat).and_then(|db| {
        db.query_row(
            "SELECT count(*) FROM compat_item_ids WHERE user_id='alice' AND principal_scope='local'
         AND provider='jellyfin' AND provider_item_id='screen' AND length(compat_id)=36",
            [],
            |r| r.get::<_, i64>(0),
        )
    });
    if !matches!(mapping, Ok(1)) {
        return false;
    }
    let mut size = 0;
    for asset in ASSETS {
        let path = package.join(asset);
        if !private(&path, false) {
            return false;
        }
        let Ok(meta) = fs::symlink_metadata(path) else {
            return false;
        };
        size += meta.len();
    }
    matches!(read(&root.join("index/native.sqlite")).and_then(|db| db.query_row(
        "SELECT total_bytes FROM media_hls_sessions WHERE session_id=? AND state='ready' AND package_root=?",
        rusqlite::params![SESSION, package.to_str()], |r| r.get::<_, u64>(0))), Ok(bytes) if bytes == size)
}

pub(super) async fn drift(root: &Path, router: &Loopback, auth: &CoreAuth, raw: &str) {
    let progress = auth.issue("fixture-user-1", &[Scope::Write]);
    let alice = auth.issue("alice", &[Scope::Write]);
    let open =
        json!({"offer_id":"offer","owner_id":"drift","encoder_id":"enc","destination_id":"dest"})
            .to_string();
    let denied = (503, json!({"detail":"storage unavailable"}));
    for (dir, file) in [
        ("compat", "compat.sqlite"),
        (
            "hls",
            "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa/240p/segment_00000.ts",
        ),
    ] {
        let epoch = root.join(dir).join(EPOCH_FILE);
        let prior = fs::read(&epoch).unwrap();
        fs::write(&epoch, "99").unwrap();
        assert_eq!(send(router, Some(&progress), raw).await, denied);
        assert_eq!(send_to(router, OPEN, Some(&alice), &open).await, denied);
        fs::write(&epoch, prior).unwrap();
        let path = root.join(dir).join(file);
        let moved = root.join("offline");
        fs::rename(&path, &moved).unwrap();
        assert_eq!(send(router, Some(&progress), raw).await, denied);
        assert!(!path.exists());
        fs::rename(moved, path).unwrap();
        assert!(valid(root));
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn missing_resource_blocks_startup_until_repaired() {
    let (scratch, _trace) = workspace(&capture_fixture());
    let root = scratch.0.canonicalize().unwrap();
    for (generation, path) in [
        (1, root.join("compat/compat.sqlite")),
        (2, root.join("hls").join(SESSION)),
    ] {
        let offline = root.join("offline");
        fs::rename(&path, &offline).unwrap();
        assert!(Generation::activate(&root, generation).await.is_none());
        let snapshot: Value =
            serde_json::from_slice(&fs::read(root.join("private/storage-leases.json")).unwrap())
                .unwrap();
        assert_eq!(snapshot["generation"], generation);
        assert_eq!(snapshot["retired"], true);
        assert_eq!(snapshot["entries"].as_array().unwrap().len(), 4);
        assert!(!path.exists());
        fs::rename(offline, path).unwrap();
    }
    Generation::start(&root, 3).await.retire(false).await;
}

#[test]
fn partial_snapshot_cannot_release_or_restore_a_subset() {
    let (scratch, _trace) = workspace(&capture_fixture());
    let root = scratch.0.canonicalize().unwrap();
    let (doc, _) = signed(true);
    let holder = LeaseHolder {
        capability: "probe",
        generation: 1,
        manifest: &doc.manifest,
        minor: 6,
    };
    let table = LeaseTable::new();
    let provider = |table, start| DurableStorageLeases::new(table, evidence(&root), start);
    let owner = provider(table.clone(), StorageStart::Provision);
    let grants = owner.grant(&holder, false).unwrap();
    assert_eq!(grants.len(), 4);
    let snapshot = root.join("private/storage-leases.json");
    let original = fs::read(&snapshot).unwrap();
    let before = table.snapshot();
    let restored = LeaseTable::new();
    let candidate = provider(restored.clone(), StorageStart::Readmit(1));
    let empty = restored.snapshot();
    for (id, _, dir) in &STORES[2..] {
        let mut partial: Value = serde_json::from_slice(&original).unwrap();
        partial["entries"]
            .as_array_mut()
            .unwrap()
            .retain(|entry| entry["request"]["id"] != *id);
        assert_eq!(partial["entries"].as_array().unwrap().len(), 3);
        fs::write(&snapshot, partial.to_string()).unwrap();
        assert_eq!(
            owner.finish("probe", 1, true).unwrap_err().fault,
            Fault::Conflict
        );
        assert_eq!(
            owner.before_serve(&holder).unwrap_err().fault,
            Fault::Conflict
        );
        assert_eq!(table.snapshot(), before);
        assert_eq!(
            candidate.restore(&holder).unwrap_err().fault,
            Fault::Conflict
        );
        assert_eq!(restored.snapshot(), empty);
        fs::write(&snapshot, &original).unwrap();
        let marker = root.join(dir).join(MARKER_FILE);
        let parked = root.join("offline");
        fs::rename(&marker, &parked).unwrap();
        assert_eq!(
            candidate.restore(&holder).unwrap_err().fault,
            Fault::Conflict
        );
        assert_eq!(restored.snapshot(), empty);
        fs::rename(parked, marker).unwrap();
    }
    // Model a stopped manager. No writer runs during evidence repair or restore.
    drop(owner);
    drop(table);
    candidate.restore(&holder).unwrap();
    candidate.before_serve(&holder).unwrap();
    for (_, name, _) in STORES {
        let key = ResourceKey::new(LeaseKind::Storage, name);
        assert_eq!(restored.holders(&key), [Holder::new("probe", "g1")]);
        assert_eq!(restored.epoch(&key), 1);
    }
    candidate.finish("probe", 1, true).unwrap();
    reject_stale(&root, &doc.manifest);
    for (_, name, _) in STORES {
        assert!(restored
            .holders(&ResourceKey::new(LeaseKind::Storage, name))
            .is_empty());
    }
}
