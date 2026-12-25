// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Independent Host and lease table; only the private storage evidence is shared.
use super::*;
use ozma_capability::{
    host::HostError,
    leases::{Holder, EPOCH_FILE},
};

pub(super) fn snapshot(root: &Path, generation: u64, retired: bool) {
    let doc: Value =
        serde_json::from_slice(&fs::read(control(root).join("storage-leases.json")).unwrap())
            .unwrap();
    assert_eq!(doc["generation"], generation);
    assert_eq!(doc["retired"], retired);
    assert_eq!(doc["entries"].as_array().unwrap().len(), 4);
}

fn held(table: &LeaseTable, generation: u64) {
    for (_, name, _) in STORES {
        let key = ResourceKey::new(LeaseKind::Storage, name);
        assert_eq!(table.epoch(&key), generation);
        assert_eq!(
            table.holders(&key),
            [Holder::new("probe", format!("g{generation}"))]
        );
    }
}

pub(super) fn data_files(root: &Path) -> Vec<PathBuf> {
    let mut files = vec![root.join("dispatches")];
    for name in [
        "index/native.sqlite",
        "registry/native.sqlite",
        "compat/compat.sqlite",
    ] {
        for suffix in ["", "-wal", "-shm"] {
            let p = root.join(format!("{name}{suffix}"));
            if p.exists() {
                files.push(p);
            }
        }
    }
    files.extend(stores::ASSETS.map(|p| root.join("hls").join(stores::SESSION).join(p)));
    files
}

pub(super) async fn refused(root: &Path, label: &str, generation: u64) {
    let mut files = confined::evidence_paths(root);
    if label == "missing" {
        files[0] = control(root).join("withheld");
    }
    files.extend(data_files(root));
    let unchanged = confined::Files::new(files);
    let (doc, verifier) = signed_as(true, "probe");
    let table = LeaseTable::new();
    let mut config = process_config("probe", true);
    config.connect_timeout = LIMIT;
    config.leases = Arc::new(DurableStorageLeases::new(
        table.clone(),
        evidence(root),
        StorageStart::Retired,
    ));
    let host = Host::new(config, verifier, Arc::new(NoCoreService));
    host.reserve_generations(generation - 1);
    let listener = host.serve_unix(root.join(format!("{label}.sock"))).unwrap();
    let ticket = host.admit(&doc).unwrap();
    assert_eq!(ticket.generation, generation);
    assert!(host.handle_valid(&ticket.launch_handle));
    let mut child = Generation::launch(root, &host, &ticket)
        .env("TEST_COMPETING_HOST", "1")
        .spawn()
        .unwrap();
    let Err(HostError::Fault(error)) = host.activate(&ticket).await else {
        panic!("unexpected admission result: {label}")
    };
    assert_eq!(error.fault, Fault::Conflict);
    assert_eq!(
        error.detail,
        "storage ownership could not be verified or persisted"
    );
    assert!(timeout(LIMIT, child.wait())
        .await
        .unwrap()
        .unwrap()
        .success());
    assert_eq!(host.active_generation("probe"), None);
    assert!(table.snapshot().is_empty());
    assert!(!host.handle_valid(&ticket.launch_handle));
    assert!(host.serving_manifest("probe", generation).is_none());
    listener.abort();
    unchanged.check();
}

pub(super) async fn challenge(root: &Path, table: &LeaseTable, label: &str) {
    snapshot(root, 1, false);
    held(table, 1);
    if label == "dead" {
        drop(acquire(root).unwrap());
    }
    refused(root, label, 2).await;
    held(table, 1);
}

pub(super) async fn successor(old: &Generation, state: &mut Value) {
    let root = &old.root;
    snapshot(root, 1, true);
    let record = control(root).join("storage-leases.json");
    let saved = control(root).join("withheld");
    fs::rename(&record, &saved).unwrap();
    refused(root, "missing", 2).await;
    assert!(!record.exists());
    fs::rename(saved, record).unwrap();
    let mut next = Generation::with_profile(root, 2, ErrorProfile::A4)
        .await
        .unwrap();
    held(&next.table, 2);
    snapshot(root, 2, false);
    excluded(root).await;
    old.host.fence_generation("probe", 1);
    reject_stale(root, &old.manifest);
    refused(root, "late", 3).await;
    let jwt = state["jwt"].as_str();
    // Fencing closes dispatch; the Host may retain its registry entry until unload.
    assert_eq!(exchange(&old.router, progress::A, jwt, "").await.0, 503);
    old.host.unload("probe").await.unwrap();
    assert!(old.host.serving_manifest("probe", 1).is_none());
    snapshot(root, 2, false);
    resume(&next, state).await;
    held(&next.table, 2);
    next.retire(false).await;
    snapshot(root, 2, true);
    // Replay a previously valid epoch, one store at a time. Even a retired
    // snapshot cannot authorize generation 3 with mixed on-disk evidence.
    for (_, _, dir) in STORES {
        let epoch = root.join(dir).join(EPOCH_FILE);
        let original = fs::read(&epoch).unwrap();
        assert_eq!(original, b"2");
        fs::write(&epoch, b"1").unwrap();
        refused(root, dir, 3).await;
        fs::write(&epoch, original).unwrap();
    }
    state["successor"] = json!(true);
}

pub(super) async fn resume(next: &Generation, state: &Value) {
    let jwt = state["jwt"].as_str();
    let lease = &state["lease"];
    let read = format!(
        "{READ}?session_id={}",
        lease["session_id"].as_str().unwrap()
    );
    let mut paused = state["observed"].clone();
    paused["state"] = json!("paused");
    paused["position_ms"] = json!(725);
    paused["sequence"] = json!(2);
    assert!(send_to(&next.router, &read, jwt, "").await == (200, paused));
    let mut event = lease.clone();
    event["sequence"] = json!(2);
    event["position_ms"] = json!(800);
    event["event"] = json!("closed");
    assert_eq!(
        send_to(&next.router, EVENT, jwt, &event.to_string())
            .await
            .0,
        409
    );
    event["sequence"] = json!(3);
    event["event"] = json!("playing");
    assert_eq!(
        send_to(&next.router, EVENT, jwt, &event.to_string())
            .await
            .0,
        200
    );
    compatibility(next, state).await;
    let (status, _, body) = exchange(&next.router, progress::A, jwt, "").await;
    assert_eq!(status, 200);
    assert_eq!(
        serde_json::from_slice::<Value>(&body).unwrap()["progress"],
        state["expected"]
    );
    assert_eq!(fs::read(next.root.join("dispatches")).unwrap(), b"post\n");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn independent_signed_hosts_handoff() {
    let fixture = capture_fixture();
    for phase in ["before", "after"] {
        timeout(
            Duration::from_secs(90),
            run(&fixture, phase, Mode::Competing),
        )
        .await
        .unwrap();
    }
}
