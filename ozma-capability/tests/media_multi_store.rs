// SPDX-License-Identifier: AGPL-3.0-only
//! Four synthetic bindings; see docs/media-migration/multi-store.md.
mod common;

use async_trait::async_trait;
use ozma_capability::capability::{Capability, Cx, HandlerError};
use ozma_capability::client::CapabilityRuntime;
use ozma_capability::host::{Host, HostConfig, LeaseHolder, LeaseProvider, NoCoreService};
use ozma_capability::leases::{
    DurableStorageLeases, Holder, LeaseTable, ResourceKey, StorageEvidence, StorageMarker,
    StorageStart, EPOCH_FILE, MARKER_FILE,
};
use ozma_capability::manifest::{LeaseKind, ManifestDocument};
use ozma_capability::set::CoreDescriptor;
use ozma_capability::transport::unix::framed;
use ozma_capability::wire::{LeaseGrant, Phase, Readmit, ReadmitPhase};
use ozma_capability::Fault;
use serde_json::{json, Value};
use std::fs;
use std::os::unix::fs::DirBuilderExt;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use tokio::net::UnixStream;

const CAP: &str = "media-storage-probe";
const STORES: [&str; 4] = [
    "media-index",
    "playback-registry",
    "jellyfin-compat-state",
    "hls-packages",
];
const SNAPSHOT: &str = "private/storage-leases.json";

fn key(id: &str) -> ResourceKey {
    ResourceKey::new(LeaseKind::Storage, id)
}

#[derive(Default)]
struct Probe {
    phases: Mutex<Vec<Phase>>,
    remove_on_health: Option<PathBuf>,
}

#[async_trait]
impl Capability for Probe {
    async fn lifecycle(&self, phase: Phase, cx: &Cx) -> Result<Option<String>, HandlerError> {
        if phase != Phase::Ping {
            self.phases.lock().unwrap().push(phase);
        }
        if phase == Phase::Health {
            if let Some(path) = &self.remove_on_health {
                assert_eq!(cx.core.leases().len(), STORES.len());
                fs::remove_file(path).unwrap();
            }
            return Ok(Some("ready".into()));
        }
        Ok(None)
    }
}

struct Fixture {
    _temp: tempfile::TempDir,
    root: PathBuf,
    doc: ManifestDocument,
}

impl Fixture {
    fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        for id in STORES.into_iter().chain(["private"]) {
            fs::DirBuilder::new()
                .mode(0o700)
                .create(root.join(id))
                .unwrap();
        }
        let mut m = common::minimal(CAP);
        m["contract"]["minor"] = json!(6);
        m["resources"] = json!(STORES.map(
            |id| json!({"id":id,"name":id,"kind":"storage","use":"exclusive","access":"read-write"})
        ));
        Self {
            _temp: temp,
            root,
            doc: common::signed(m),
        }
    }

    fn provider(&self, table: LeaseTable, start: StorageStart) -> DurableStorageLeases {
        let root = self.root.clone();
        let evidence = StorageEvidence::new(
            root.join("private"),
            CAP.into(),
            Arc::new(move |_, lease| {
                let mut grant = LeaseGrant::new(lease.id.clone(), lease.kind);
                grant.path = Some(root.join(&lease.name).display().to_string());
                Ok((key(&lease.name), grant))
            }),
        )
        .unwrap();
        DurableStorageLeases::new(table, evidence, start)
    }

    fn host(&self, start: StorageStart) -> (Host, LeaseTable) {
        let table = LeaseTable::new();
        if matches!(start, StorageStart::Provision) {
            seed(&table);
        }
        let mut config = HostConfig::new(
            CoreDescriptor::from_value(&json!({
                "contract":{"major":1,"minor":6},"contracts":[],"topics":[],"reserved_routes":[]
            }))
            .unwrap(),
        );
        config.leases = Arc::new(self.provider(table.clone(), start));
        (common::host_with(config, Arc::new(NoCoreService)), table)
    }

    fn snapshot(&self) -> Vec<u8> {
        fs::read(self.root.join(SNAPSHOT)).unwrap()
    }

    fn owned(&self, table: &LeaseTable, generation: u64, advance: u64) -> Vec<LeaseGrant> {
        let owner = Holder::new(CAP, format!("g{generation}"));
        STORES
            .into_iter()
            .enumerate()
            .map(|(i, id)| {
                let epoch = i as u64 * 10 + advance;
                assert_eq!(table.holders(&key(id)), std::slice::from_ref(&owner));
                table.write(&key(id), &owner, epoch).unwrap();
                let dir = self.root.join(id);
                assert_eq!(
                    StorageMarker::read(&dir).unwrap(),
                    StorageMarker {
                        capability: CAP.into(),
                        resource: id.into(),
                        holder: owner.instance.clone(),
                        epoch,
                    }
                );
                let mut grant = LeaseGrant::new(id, LeaseKind::Storage);
                grant.path = Some(dir.display().to_string());
                grant.epoch = Some(epoch);
                grant
            })
            .collect()
    }
}

fn seed(table: &LeaseTable) {
    for (i, id) in STORES.into_iter().enumerate() {
        table.seed_epoch(&key(id), i as u64 * 10);
    }
}

fn vacant(table: &LeaseTable, advance: u64) {
    for (i, id) in STORES.into_iter().enumerate() {
        assert!(table.holders(&key(id)).is_empty(), "{id}");
        assert_eq!(
            table.epoch(&key(id)),
            if advance == 0 {
                0
            } else {
                i as u64 * 10 + advance
            },
            "{id}"
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn readmission_requires_every_binding_before_restoring_any_epoch() {
    let f = Fixture::new();
    // Leave active evidence without a live writer. Each attempt starts empty.
    let table = LeaseTable::new();
    seed(&table);
    f.provider(table, StorageStart::Provision)
        .grant(
            &LeaseHolder {
                capability: CAP,
                generation: 7,
                manifest: &f.doc.manifest,
                minor: 6,
            },
            false,
        )
        .unwrap();
    let original = f.snapshot();
    for (i, id) in STORES.into_iter().enumerate().chain([(4, "intact")]) {
        let dir = f.root.join(id);
        let marker = (i < 4).then(|| StorageMarker::read(&dir).unwrap());
        match i {
            0 => fs::remove_file(dir.join(MARKER_FILE)).unwrap(),
            1 => {
                let mut stale = marker.clone().unwrap();
                stale.epoch -= 1;
                stale.write(&dir).unwrap(); // internally consistent stale pair
            }
            2 => fs::write(dir.join(EPOCH_FILE), b"broken").unwrap(),
            3 => {
                let mut partial: Value = serde_json::from_slice(&original).unwrap();
                partial["entries"]
                    .as_array_mut()
                    .unwrap()
                    .retain(|e| e["request"]["id"] != id);
                assert_eq!(partial["entries"].as_array().unwrap().len(), 3);
                fs::write(f.root.join(SNAPSHOT), partial.to_string()).unwrap();
            }
            _ => {}
        }
        let before = f.snapshot();
        let (host, table) = f.host(StorageStart::Readmit(7));
        let socket = f.root.join(format!("r{i}.sock"));
        let listener = host.serve_unix(&socket).unwrap();
        let ticket = host
            .readmit(&f.doc, 7, "lh-survivor-recorded", true)
            .unwrap();
        let probe = Arc::new(Probe::default());
        let runtime = CapabilityRuntime::new(ticket.manifest.clone(), probe.clone());
        let endpoint = framed(UnixStream::connect(&socket).await.unwrap(), CAP);
        let _conn = runtime
            .reconnect_endpoint(
                endpoint,
                &ticket.launch_handle,
                Readmit {
                    generation: 7,
                    phase: ReadmitPhase::Serving,
                },
            )
            .await
            .unwrap();
        let result = host.activate(&ticket).await;
        if let Some(marker) = marker {
            assert_eq!(result.unwrap_err().fault(), Fault::Conflict, "{id}");
            assert_eq!(host.active_generation(CAP), None);
            assert!(!probe.phases.lock().unwrap().contains(&Phase::Serve));
            vacant(&table, 0);
            assert_eq!(f.snapshot(), before);
            marker.write(&dir).unwrap();
            fs::write(f.root.join(SNAPSHOT), &original).unwrap();
        } else {
            result.unwrap();
            assert_eq!(host.active_generation(CAP), Some(7));
            f.owned(&table, 7, 1);
            host.unload(CAP).await.unwrap();
            vacant(&table, 1);
        }
        listener.abort();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn missing_playback_epoch_rolls_back_all_and_blocks_reopen_until_reconciled() {
    let f = Fixture::new();
    let playback = f.root.join("playback-registry");
    for generation in 1..=3 {
        let start = if generation == 1 {
            StorageStart::Provision
        } else {
            StorageStart::Retired
        };
        let (host, table) = f.host(start);
        host.reserve_generations(generation - 1);
        let socket = f.root.join(format!("g{generation}.sock"));
        let listener = host.serve_unix(&socket).unwrap();
        let ticket = host.admit(&f.doc).unwrap();
        assert_eq!(ticket.generation, generation);
        let probe = Arc::new(Probe {
            remove_on_health: (generation == 1).then(|| playback.join(EPOCH_FILE)),
            ..Probe::default()
        });
        let runtime = CapabilityRuntime::new(ticket.manifest.clone(), probe.clone());
        let conn = runtime
            .connect_unix(&socket, &ticket.launch_handle)
            .await
            .unwrap();
        let before = (generation == 2).then(|| f.snapshot());
        let result = host.activate(&ticket).await;
        let phases = probe.phases.lock().unwrap().clone();
        if generation < 3 {
            assert_eq!(result.unwrap_err().fault(), Fault::Conflict);
            assert_eq!(host.active_generation(CAP), None);
            assert!(!playback.join(EPOCH_FILE).exists());
            if let Some(before) = before {
                assert_eq!(phases, [Phase::Unregister]);
                assert!(conn.core.leases().is_empty());
                vacant(&table, 0);
                assert_eq!(f.snapshot(), before);
                // Recreate only the damaged pair from the known fixture values.
                StorageMarker {
                    capability: CAP.into(),
                    resource: "playback-registry".into(),
                    holder: "g1".into(),
                    epoch: 11,
                }
                .write(&playback)
                .unwrap();
            } else {
                assert_eq!(phases, [Phase::Register, Phase::Health, Phase::Unregister]);
                vacant(&table, 1);
                assert_eq!(
                    serde_json::from_slice::<Value>(&f.snapshot()).unwrap()["retired"],
                    true
                );
            }
        } else {
            result.unwrap();
            assert_eq!(phases, [Phase::Register, Phase::Health, Phase::Serve]);
            assert_eq!(host.active_generation(CAP), Some(3));
            assert_eq!(conn.core.leases(), f.owned(&table, 3, 2));
            for (i, id) in STORES.into_iter().enumerate() {
                assert!(table
                    .write(&key(id), &Holder::new(CAP, "g1"), i as u64 * 10 + 1)
                    .is_err());
            }
            host.unload(CAP).await.unwrap();
            vacant(&table, 2);
        }
        listener.abort();
    }
}
