// SPDX-License-Identifier: AGPL-3.0-only
mod common;

use ozma_capability::host::{LeaseHolder, LeaseProvider, LeaseResolver, TableLeases};
use ozma_capability::leases::{
    Holder, LeaseTable, ResourceKey, StorageEvidence, StorageMarker, EPOCH_FILE, MARKER_FILE,
};
use ozma_capability::manifest::{LeaseKind, LeaseUse, Manifest};
use ozma_capability::wire::LeaseGrant;
use ozma_capability::Fault;
use serde_json::{json, Value};
use std::fs;
use std::io::Read;
use std::os::unix::fs::{symlink, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::Arc;

const CAP: &str = "media-storage-probe";
const FILE: &str = "storage-leases.json";
const STORES: [&str; 3] = ["media-index", "jellyfin-compat-state", "hls-packages"];

fn mode(path: &Path, bits: u32) {
    fs::set_permissions(path, fs::Permissions::from_mode(bits)).unwrap();
}

struct Fixture {
    _temp: tempfile::TempDir,
    state: PathBuf,
    storage: PathBuf,
    manifest: Manifest,
}

impl Fixture {
    fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let state = root.join("private");
        fs::create_dir(&state).unwrap();
        mode(&state, 0o700);
        let storage = root.join("storage");
        let mut value = common::minimal(CAP);
        value["contract"]["minor"] = json!(6);
        value["resources"] = json!(STORES.map(|id| {
            fs::create_dir_all(storage.join(id)).unwrap();
            mode(&storage.join(id), 0o700);
            json!({"id":id,"kind":"storage","name":id,"use":"exclusive","access":"read-write"})
        }));
        let f = Self {
            _temp: temp,
            state,
            storage,
            manifest: common::signed(value).manifest,
        };
        let provider = f.provider(7);
        provider
            .table
            .seed_epoch(&ResourceKey::new(LeaseKind::Storage, STORES[2]), 11);
        f.grant(&provider, 7);
        f.store().initialize(&provider.table, &f.h(7)).unwrap();
        f
    }

    fn h(&self, generation: u64) -> LeaseHolder<'_> {
        LeaseHolder {
            capability: CAP,
            generation,
            manifest: &self.manifest,
            minor: 6,
        }
    }

    fn resolver(&self) -> Box<LeaseResolver> {
        let root = self.storage.clone();
        Box::new(move |_, lease| {
            let mut wire = LeaseGrant::new(lease.id.clone(), lease.kind);
            wire.path = Some(root.join(&lease.id).display().to_string());
            Ok((ResourceKey::new(lease.kind, &lease.id), wire))
        })
    }

    fn store(&self) -> StorageEvidence {
        StorageEvidence::new(self.state.clone(), CAP.into(), Arc::from(self.resolver())).unwrap()
    }

    fn provider(&self, generation: u64) -> TableLeases {
        TableLeases::new(LeaseTable::new(), self.resolver())
            .with_restore_source(self.store().restore_source(generation))
    }

    fn grant(&self, p: &TableLeases, generation: u64) {
        for g in p.grant(&self.h(generation), false).unwrap() {
            StorageMarker {
                capability: CAP.into(),
                resource: g.id,
                holder: format!("g{generation}"),
                epoch: g.epoch.unwrap(),
            }
            .write(Path::new(&g.path.unwrap()))
            .unwrap();
        }
    }

    fn refuse(&self) {
        let p = self.provider(7);
        assert_eq!(p.restore(&self.h(7)).unwrap_err().fault, Fault::Conflict);
        assert!(p.table.snapshot().is_empty());
    }
}

#[test]
fn fresh_provider_recovers_only_the_recorded_workload_and_epochs() {
    let f = Fixture::new();
    let p = f.provider(7);
    assert!(p.requires_vacant_handoff_on_readmit());
    assert!(f.provider(8).restore(&f.h(7)).is_err());
    assert!(p.restore(&f.h(8)).is_err());
    assert!(p
        .restore(&LeaseHolder {
            capability: "other",
            ..f.h(7)
        })
        .is_err());
    p.restore(&f.h(7)).unwrap();
    p.restore(&f.h(7)).unwrap();
    for (name, epoch) in STORES.into_iter().zip([1, 1, 12]) {
        let key = ResourceKey::new(LeaseKind::Storage, name);
        p.table.write(&key, &Holder::new(CAP, "g7"), epoch).unwrap();
        assert!(p
            .table
            .write(&key, &Holder::new(CAP, "g7"), epoch - 1)
            .is_err());
    }
    let newer = f.provider(7);
    newer
        .table
        .seed_epoch(&ResourceKey::new(LeaseKind::Storage, STORES[2]), 13);
    assert!(newer.restore(&f.h(7)).is_err());
    assert!(newer.table.snapshot().is_empty());
}

#[test]
fn missing_partial_duplicate_and_stale_records_never_repair_themselves() {
    let f = Fixture::new();
    let file = f.state.join(FILE);
    let bytes = fs::read(&file).unwrap();
    let saved: Value = serde_json::from_slice(&bytes).unwrap();
    for case in 0..10 {
        let mut bad = saved.clone();
        match case {
            0 => bad["entries"][2]["marker"]["holder"] = json!("rust"),
            1 => bad["entries"][2]["marker"]["resource"] = json!("wrong-resource"),
            2 => bad["entries"][2]["marker"]["epoch"] = json!(11),
            3 => bad["entries"][2]["key_name"] = json!("different"),
            4 => bad["capability"] = json!("other"),
            5 => bad["generation"] = json!(6),
            6 => bad["format"] = json!(2),
            7 => bad["entries"][2] = saved["entries"][0].clone(),
            8 => {
                bad["entries"].as_array_mut().unwrap().pop();
            }
            _ => bad["extra"] = json!(true),
        }
        assert_ne!(bad, saved, "case {case} must change the snapshot");
        fs::write(&file, bad.to_string()).unwrap();
        f.refuse();
    }
    fs::write(&file, &bytes[..bytes.len() / 2]).unwrap();
    f.refuse();
    fs::rename(&file, f.state.join(format!("{FILE}.tmp"))).unwrap();
    f.refuse();
    let p = f.provider(7);
    f.grant(&p, 7);
    assert!(f.store().record(&p.table, &f.h(7)).is_err());
    assert!(!file.exists());
}

#[test]
fn marker_pair_must_be_complete_and_match_independent_snapshot() {
    let f = Fixture::new();
    let dir = f.storage.join(STORES[2]);
    let original = StorageMarker::read(&dir).unwrap();
    for name in [MARKER_FILE, EPOCH_FILE] {
        fs::remove_file(dir.join(name)).unwrap();
        f.refuse();
        original.write(&dir).unwrap();
    }
    fs::write(dir.join(EPOCH_FILE), "13").unwrap(); // crash between marker renames
    f.refuse();
    for epoch in [0, 11, 13, u64::MAX] {
        StorageMarker {
            epoch,
            ..original.clone()
        }
        .write(&dir)
        .unwrap();
        f.refuse();
    }
    StorageMarker {
        holder: "python".into(),
        ..original
    }
    .write(&dir)
    .unwrap();
    f.refuse();
}

#[test]
fn incompatible_policy_or_replaced_storage_is_refused() {
    let mut f = Fixture::new();
    f.manifest.resources[0].use_ = LeaseUse::Shared;
    f.refuse();
    f.manifest.resources[0].use_ = LeaseUse::Exclusive;
    f.manifest.resources[0].name.push('x');
    f.refuse();
    f.manifest.resources[0].name.pop();
    let dir = f.storage.join(STORES[0]);
    let marker = StorageMarker::read(&dir).unwrap();
    fs::rename(&dir, f.storage.join("old")).unwrap();
    fs::create_dir(&dir).unwrap();
    mode(&dir, 0o700);
    marker.write(&dir).unwrap();
    f.refuse();
}

#[test]
fn private_modes_links_and_rechecking_after_open() {
    let f = Fixture::new();
    let p = f.provider(7);
    let dir = f.storage.join(STORES[0]);
    mode(&f.state, 0o750);
    assert!(p.restore(&f.h(7)).is_err());
    mode(&f.state, 0o700);
    for path in [
        f.state.join(FILE),
        dir.join(MARKER_FILE),
        dir.join(EPOCH_FILE),
    ] {
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        mode(&path, 0o644);
        f.refuse();
        mode(&path, 0o600);
        let alt = path.with_extension("backup");
        fs::hard_link(&path, &alt).unwrap();
        f.refuse();
        fs::remove_file(&path).unwrap();
        symlink(&alt, &path).unwrap();
        f.refuse();
        fs::rename(&alt, &path).unwrap();
    }
    p.restore(&f.h(7)).unwrap();
}

#[test]
fn nested_storage_roots_are_refused_in_either_manifest_order() {
    let mut f = Fixture::new();
    let p = f.provider(7);
    p.restore(&f.h(7)).unwrap();
    let state = f.state.with_file_name("fresh");
    fs::create_dir(&state).unwrap();
    mode(&state, 0o700);
    let nested = f.storage.join(STORES[0]).join(STORES[1]);
    fs::rename(f.storage.join(STORES[1]), &nested).unwrap();
    let policy = f.resolver();
    let store = StorageEvidence::new(
        state.clone(),
        CAP.into(),
        Arc::new(move |m, lease| {
            let (key, mut wire) = policy(m, lease)?;
            if lease.id == STORES[1] {
                wire.path = Some(nested.display().to_string());
            }
            Ok((key, wire))
        }),
    )
    .unwrap();
    for _ in 0..2 {
        assert!(store.initialize(&p.table, &f.h(7)).is_err());
        assert!(!state.join(FILE).exists());
        f.manifest.resources.reverse();
    }
}

#[test]
fn corrupt_retired_marker_cannot_authorize_a_successor() {
    let f = Fixture::new();
    let store = f.store();
    let p = f.provider(7);
    p.restore(&f.h(7)).unwrap();
    store.retire(7).unwrap();
    p.release(CAP, 7);
    f.grant(&p, 8);
    let file = f.state.join(FILE);
    let saved: Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
    for (field, value) in [
        ("capability", json!("other")),
        ("resource", json!("other")),
        ("holder", json!("g8")),
        ("epoch", json!(0)),
        ("epoch", json!(u64::MAX)),
        ("epoch", json!(2)), // equal to the successor's media-index epoch
    ] {
        let mut bad = saved.clone();
        let entry = bad["entries"]
            .as_array_mut()
            .unwrap()
            .iter_mut()
            .find(|e| e["request"]["id"] == STORES[0])
            .unwrap();
        entry["marker"][field] = value;
        let bytes = serde_json::to_vec(&bad).unwrap();
        fs::write(&file, &bytes).unwrap();
        assert!(store.record(&p.table, &f.h(8)).is_err(), "{field}");
        assert_eq!(fs::read(&file).unwrap(), bytes);
    }
    fs::write(&file, saved.to_string()).unwrap();
    store.record(&p.table, &f.h(8)).unwrap();
}

#[test]
fn publication_requires_live_table_ownership_and_advancing_epochs() {
    let f = Fixture::new();
    let store = f.store();
    let p = f.provider(7);
    assert!(store.record(&p.table, &f.h(7)).is_err());
    p.restore(&f.h(7)).unwrap();
    assert!(store.initialize(&p.table, &f.h(7)).is_err());
    store.record(&p.table, &f.h(7)).unwrap();
    let reset = f.provider(8);
    f.grant(&reset, 8);
    assert!(store.record(&reset.table, &f.h(8)).is_err());
    store.retire(7).unwrap();
    p.release(CAP, 7);
    let retired = fs::read(f.state.join(FILE)).unwrap();
    assert!(store.record(&reset.table, &f.h(8)).is_err());
    assert_eq!(fs::read(f.state.join(FILE)).unwrap(), retired);
    assert!(f.provider(8).restore(&f.h(8)).is_err());
}

#[test]
fn interrupted_publication_retirement_and_atomic_successor() {
    let f = Fixture::new();
    let store = f.store();
    let file = f.state.join(FILE);
    let tmp = f.state.join(format!("{FILE}.tmp"));
    fs::write(&tmp, b"{\"format\":").unwrap();
    let p = f.provider(7);
    p.restore(&f.h(7)).unwrap();
    assert!(store.retire(6).is_err());
    store.retire(7).unwrap();
    f.refuse();
    p.release(CAP, 7);
    f.grant(&p, 8);
    let before = fs::read(&file).unwrap();
    let mut open = fs::File::open(&file).unwrap();
    fs::create_dir(&tmp).unwrap(); // force failure before rename
    assert!(store.record(&p.table, &f.h(8)).is_err());
    assert_eq!(fs::read(&file).unwrap(), before);
    assert!(f.provider(8).restore(&f.h(8)).is_err());
    fs::remove_dir(&tmp).unwrap();
    store.record(&p.table, &f.h(8)).unwrap();
    let mut old = Vec::new();
    open.read_to_end(&mut old).unwrap();
    assert_eq!(old, before);
    assert_ne!(fs::read(&file).unwrap(), old);
    assert!(!tmp.exists());
    f.refuse();
    f.provider(8).restore(&f.h(8)).unwrap();
}
