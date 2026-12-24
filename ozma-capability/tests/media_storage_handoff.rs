// SPDX-License-Identifier: AGPL-3.0-only
//! Isolated evidence for `MEDIA-STORAGE-LEASES` through the real host,
//! `CapabilityRuntime` client and `CoreClient::leases()`.
//!
//! The suite runs the same lifecycle at negotiated ABI 1.2 (legacy) and
//! negotiated ABI 1.6 (candidate), both over the actual client/host wire.
//! This is a synthetic media-shaped storage manifest, not the media worker or
//! its SQLite stores. The host drives exact grants, epochs, stop-then-start
//! hand-off and exclusive grant conflicts. `LeaseTable::write` and
//! `StorageMarker` checks are cooperative provider/worker helpers, not
//! automatic host file fencing. Marker files and checked writes are an
//! explicit fixture step: the host itself does not create storage
//! directories, write storage markers, seed epochs from disk or intercept
//! file writes. Those boundaries are asserted and documented in
//! `docs/media-migration/storage-handoff.md`.

mod common;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use bytes::Bytes;
use ozma_capability::capability::{Capability, Cx, HandlerError, HttpRequest, HttpResponse};
use ozma_capability::client::{CapabilityRuntime, Connection};
use ozma_capability::context::{AuthMethod, Principal, PrincipalId, PrincipalKind};
use ozma_capability::fault::{Fault, FaultError};
use ozma_capability::host::{
    Activation, Authenticated, CallBody, GenerationPhase, Host, HostConfig, HttpCall, HttpOutcome,
    LeaseResolver, NoCoreService, ReplyBody, TableLeases,
};
use ozma_capability::leases::{Holder, LeaseTable, ResourceKey, StorageMarker};
use ozma_capability::manifest::{LeaseKind, Method};
use ozma_capability::scopes::Scope;
use ozma_capability::set::{CoreDescriptor, RoutePolicy};
use ozma_capability::wire::{check_lease_grants_at, LeaseGrant, Phase};
use serde_json::{json, Value};

use common::{host_with, init_tracing, minimal, signed};

const CAPABILITY: &str = "media-storage-probe";
const MEDIA_INDEX: &str = "media-index";
const COMPAT_STATE: &str = "jellyfin-compat-state";
const HLS_PACKAGES: &str = "hls-packages";
const INDEX_NAME: &str = "media/index";
const COMPAT_NAME: &str = "media/jellyfin-compat";
const HLS_NAME: &str = "media/hls";

fn core_at(minor: u32) -> CoreDescriptor {
    CoreDescriptor::from_value(&json!({
        "contract": {"major": 1, "minor": minor},
        "contracts": [{"contract": "org.ozma.controller.core", "major": 1, "minor": 0}],
        "topics": [],
        "reserved_routes": []
    }))
    .unwrap()
}

/// Synthetic media-shaped manifest with the three storage resources named by
/// `capabilities/media/contract.md` (`media-index`,
/// `jellyfin-compat-state`, `hls-packages`). No production manifest, route
/// set or media path is copied; the test maps these names below a private
/// temporary root. The manifest contract minor is the negotiated ABI under
/// test (`2` legacy or `6` candidate ABI 1.6).
fn storage_manifest(id: &str, version: &str, abi_minor: u32) -> Value {
    let mut m = minimal(id);
    m["version"] = json!(version);
    m["contract"] = json!({"major": 1, "minor": abi_minor});
    m["routes"] = if id == CAPABILITY {
        json!([
            {"id": "info", "path": "/api/v1/media-storage-probe/info", "methods": ["GET"], "scope": "read", "kind": "http"}
        ])
    } else {
        json!([])
    };
    m["resources"] = json!([
        {"id": MEDIA_INDEX, "kind": "storage", "name": INDEX_NAME, "use": "exclusive", "access": "read-write"},
        {"id": COMPAT_STATE, "kind": "storage", "name": COMPAT_NAME, "use": "exclusive", "access": "read-write"},
        {"id": HLS_PACKAGES, "kind": "storage", "name": HLS_NAME, "use": "exclusive", "access": "read-write"}
    ]);
    m
}

fn storage_dir(root: &Path, name: &str) -> PathBuf {
    root.join(name)
}

/// Test-local resource policy: a manifest storage lease maps by its resource
/// `name` to one temporary directory. This is the public `LeaseResolver`
/// seam (`TableLeases::new`), not the host's development placeholder and not
/// production media configuration. Mapping by name lets a second synthetic
/// capability contend for the exact same host resource.
fn storage_resolver(root: PathBuf) -> Box<LeaseResolver> {
    Box::new(move |_manifest, lease| {
        if lease.kind != LeaseKind::Storage {
            return Err(FaultError::new(Fault::Unsupported, "this probe leases storage only"));
        }
        let key = ResourceKey::new(lease.kind, lease.name.clone());
        let mut grant = LeaseGrant::new(lease.id.clone(), lease.kind);
        grant.path = Some(storage_dir(&root, &lease.name).display().to_string());
        Ok((key, grant))
    })
}

fn host_with_leases(table: LeaseTable, root: &Path, abi_minor: u32) -> Host {
    let mut config = HostConfig::new(core_at(abi_minor));
    config.route_policy = RoutePolicy::default();
    config.leases = Arc::new(TableLeases::new(table, storage_resolver(root.to_path_buf())));
    host_with(config, Arc::new(NoCoreService))
}

fn expected_storage_grant(id: &str, root: &Path, name: &str, epoch: Option<u64>) -> LeaseGrant {
    let mut g = LeaseGrant::new(id, LeaseKind::Storage);
    g.path = Some(storage_dir(root, name).display().to_string());
    g.epoch = epoch;
    g
}

fn holder(generation: u64) -> Holder {
    Holder::new(CAPABILITY, format!("g{generation}"))
}

fn key(name: &str) -> ResourceKey {
    ResourceKey::new(LeaseKind::Storage, name)
}

fn user() -> Option<Authenticated> {
    Some(Authenticated {
        principal: Principal {
            kind: PrincipalKind::User,
            id: PrincipalId::new("media-test-viewer").unwrap(),
        },
        scopes: vec![Scope::Read],
        session: None,
        auth_method: Some(AuthMethod::Jwt),
    })
}

fn info_call() -> HttpCall {
    HttpCall {
        method: Method::Get,
        path: "/api/v1/media-storage-probe/info".into(),
        query: String::new(),
        headers: Vec::new(),
        body: CallBody::Empty,
        content_length: None,
        auth: user(),
        request_id: None,
        upgrade: false,
        client_cert: None,
    }
}

async fn info(host: &Host) -> Value {
    match host.http(info_call()).await {
        HttpOutcome::Response { status: 200, body: ReplyBody::Bytes(b), .. } => serde_json::from_slice(&b).unwrap(),
        other => panic!("expected 200 info response, got {other:?}"),
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct LifecycleEvent {
    worker: &'static str,
    phase: Phase,
}

/// A synthetic worker that records the leases delivered through
/// `CoreClient::leases()` during `register`. Its marker checks and checked
/// writes are fixture behaviour for a cooperative owner, not host storage
/// enforcement.
struct MediaWorker {
    label: &'static str,
    holder: &'static str,
    log: Arc<Mutex<Vec<LifecycleEvent>>>,
    grants: Mutex<Vec<LeaseGrant>>,
    markers: Mutex<BTreeMap<String, StorageMarker>>,
}

impl MediaWorker {
    fn new(label: &'static str, holder: &'static str, log: Arc<Mutex<Vec<LifecycleEvent>>>) -> Arc<Self> {
        Arc::new(Self {
            label,
            holder,
            log,
            grants: Mutex::new(Vec::new()),
            markers: Mutex::new(BTreeMap::new()),
        })
    }

    fn grants(&self) -> Vec<LeaseGrant> {
        self.grants.lock().unwrap().clone()
    }

    fn grant(&self, id: &str) -> LeaseGrant {
        self.grants()
            .into_iter()
            .find(|g| g.id == id)
            .unwrap_or_else(|| panic!("{} did not receive lease {id}", self.label))
    }

    /// Fixture/provider step that the host does not do: create the granted
    /// storage directory if needed and write the marker plus ABI 1.1 epoch
    /// record before the owner writes. Mirrors the core provider's marker
    /// write; this is not a host guarantee.
    fn install_markers(&self) -> Vec<StorageMarker> {
        let mut installed = Vec::new();
        for id in [MEDIA_INDEX, COMPAT_STATE, HLS_PACKAGES] {
            let grant = self.grant(id);
            let dir = PathBuf::from(grant.path.as_ref().expect("storage grant has a path"));
            std::fs::create_dir_all(&dir).unwrap();
            let marker = StorageMarker {
                capability: CAPABILITY.into(),
                resource: id.into(),
                holder: self.holder.into(),
                epoch: grant.epoch.expect("exclusive storage grant has an epoch"),
            };
            marker.write(&dir).unwrap();
            self.markers.lock().unwrap().insert(id.to_string(), marker.clone());
            installed.push(marker);
        }
        installed
    }

    /// Fixture-level cooperative write: check the on-disk marker against the
    /// grant this worker received, then write a disposable plain file.
    fn write_checked(&self, resource: &str, file: &str, bytes: &[u8]) -> Result<(), Fault> {
        let marker = self.markers.lock().unwrap().get(resource).cloned().expect("fixture marker installed");
        let dir = PathBuf::from(self.grant(resource).path.expect("storage grant path"));
        if let Err(fenced) = marker.check(&dir) {
            return Err(fenced.fault());
        }
        std::fs::write(dir.join(file), bytes).unwrap();
        Ok(())
    }

    fn read_checked(&self, resource: &str, file: &str) -> Result<Vec<u8>, Fault> {
        let marker = self.markers.lock().unwrap().get(resource).cloned().expect("fixture marker installed");
        let dir = PathBuf::from(self.grant(resource).path.expect("storage grant path"));
        if let Err(fenced) = marker.check(&dir) {
            return Err(fenced.fault());
        }
        Ok(std::fs::read(dir.join(file)).unwrap())
    }
}

#[async_trait]
impl Capability for MediaWorker {
    async fn lifecycle(&self, phase: Phase, cx: &Cx) -> Result<Option<String>, HandlerError> {
        self.log.lock().unwrap().push(LifecycleEvent {
            worker: self.label,
            phase,
        });
        if phase == Phase::Register {
            *self.grants.lock().unwrap() = cx.core.leases();
        }
        if phase == Phase::Health {
            return Ok(Some(format!("{} synthetic storage owner ready", self.label)));
        }
        Ok(None)
    }

    async fn http(&self, req: HttpRequest, _cx: Cx) -> Result<HttpResponse, HandlerError> {
        match req.route.as_str() {
            "info" => Ok(HttpResponse::json(
                200,
                &json!({
                    "worker": self.label,
                    "lease_ids": self.grants().iter().map(|g| g.id.clone()).collect::<Vec<_>>(),
                }),
            )),
            _ => Ok(HttpResponse::new(404, Bytes::new())),
        }
    }
}

async fn activate_worker(
    host: &Host,
    socket: &Path,
    doc: &ozma_capability::manifest::ManifestDocument,
    worker: Arc<MediaWorker>,
) -> (ozma_capability::host::Ticket, Connection) {
    let ticket = host.admit(doc).unwrap();
    let runtime = CapabilityRuntime::new(ticket.manifest.clone(), worker);
    let connection = runtime.connect_unix(socket, &ticket.launch_handle).await.unwrap();
    host.activate(&ticket).await.unwrap();
    (ticket, connection)
}

async fn exact_register_grant_handoff_rejects_rival_and_stale_marker_at(abi_minor: u32) {
    init_tracing();
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("storage");
    let socket = temp.path().join("capabilities.sock");
    let table = LeaseTable::new();
    let host = host_with_leases(table.clone(), &root, abi_minor);
    let listener = host.serve_unix(&socket).unwrap();

    let log = Arc::new(Mutex::new(Vec::new()));
    let doc1 = signed(storage_manifest(CAPABILITY, "1.0.0", abi_minor));
    let worker1 = MediaWorker::new("worker-g1", "g1", log.clone());
    let (ticket1, mut conn1) = activate_worker(&host, &socket, &doc1, worker1.clone()).await;

    assert_eq!(ticket1.generation, 1);
    assert_eq!(conn1.generation, 1);
    assert_eq!(conn1.core.minor(), abi_minor);
    assert_eq!(host.active_generation(CAPABILITY), Some(1));
    assert_eq!(host.negotiated_minor(CAPABILITY, 1), Some(abi_minor));

    // Exact registration grant: one record per requested resource, in
    // manifest order, with the host's epoch and the temporary path. The
    // capability sees the same records through CoreClient::leases().
    let expected_g1 = vec![
        expected_storage_grant(MEDIA_INDEX, &root, INDEX_NAME, Some(1)),
        expected_storage_grant(COMPAT_STATE, &root, COMPAT_NAME, Some(1)),
        expected_storage_grant(HLS_PACKAGES, &root, HLS_NAME, Some(1)),
    ];
    assert_eq!(worker1.grants(), expected_g1);
    assert_eq!(conn1.core.leases(), expected_g1);
    check_lease_grants_at(&doc1.manifest, Some(&worker1.grants()), abi_minor).unwrap();
    let info1 = info(&host).await;
    assert_eq!(info1, json!({"worker": "worker-g1", "lease_ids": [MEDIA_INDEX, COMPAT_STATE, HLS_PACKAGES]}));

    // Host lease-table state: one exclusive holder per key at epoch 1. The
    // cooperative write-check API refuses another holder or a stale epoch;
    // the host does not call this check on file writes itself.
    for name in [INDEX_NAME, COMPAT_NAME, HLS_NAME] {
        let k = key(name);
        assert_eq!(table.holders(&k), vec![holder(1)]);
        assert_eq!(table.epoch(&k), 1);
        assert!(table.write(&k, &holder(1), 1).is_ok());
        assert_eq!(table.write(&k, &holder(1), 0).unwrap_err().fault, Fault::Conflict);
        assert_eq!(table.write(&k, &Holder::new(CAPABILITY, "intruder"), 1).unwrap_err().fault, Fault::Conflict);
    }

    // Gap asserted rather than hidden: the host and TableLeases have not
    // created the granted storage directories or written markers.
    for name in [INDEX_NAME, COMPAT_NAME, HLS_NAME] {
        let dir = storage_dir(&root, name);
        assert!(!dir.exists(), "host unexpectedly created {}", dir.display());
        assert!(!dir.join(ozma_capability::leases::MARKER_FILE).exists());
        assert!(!dir.join(ozma_capability::leases::EPOCH_FILE).exists());
    }

    // Extra fixture/provider step (not a host guarantee): the fixture
    // creates the private directories, writes the contract marker files
    // from the grants, then a cooperative owner checks the
    // marker before each disposable write.
    assert_eq!(
        worker1.install_markers(),
        vec![
            StorageMarker { capability: CAPABILITY.into(), resource: MEDIA_INDEX.into(), holder: "g1".into(), epoch: 1 },
            StorageMarker { capability: CAPABILITY.into(), resource: COMPAT_STATE.into(), holder: "g1".into(), epoch: 1 },
            StorageMarker { capability: CAPABILITY.into(), resource: HLS_PACKAGES.into(), holder: "g1".into(), epoch: 1 },
        ]
    );
    worker1.write_checked(MEDIA_INDEX, "catalog.txt", b"catalog owned by g1").unwrap();
    worker1.write_checked(COMPAT_STATE, "compat.txt", b"compat owned by g1").unwrap();
    worker1.write_checked(HLS_PACKAGES, "hls.txt", b"hls owned by g1").unwrap();
    assert_eq!(std::fs::read(storage_dir(&root, INDEX_NAME).join("catalog.txt")).unwrap(), b"catalog owned by g1");
    assert_eq!(std::fs::read(storage_dir(&root, HLS_NAME).join("hls.txt")).unwrap(), b"hls owned by g1");

    // Host guarantee: exclusive storage forbids overlap, so generation 2 is
    // a stop-then-start hand-off. The old generation drains and unregisters
    // before the new generation is granted epochs 2 and registered.
    let doc2 = signed(storage_manifest(CAPABILITY, "1.0.1", abi_minor));
    let worker2 = MediaWorker::new("worker-g2", "g2", log.clone());
    let ticket2 = host.admit(&doc2).unwrap();
    assert_eq!(ticket2.generation, 2);
    let runtime2 = CapabilityRuntime::new(ticket2.manifest.clone(), worker2.clone());
    let conn2 = runtime2.connect_unix(&socket, &ticket2.launch_handle).await.unwrap();
    let activation = host.activate(&ticket2).await.unwrap();
    assert!(matches!(
        activation,
        Activation::Serving { generation: 2, replaced: Some(1), unavailable_ms: Some(_) }
    ));
    tokio::time::timeout(Duration::from_secs(5), conn1.closed()).await.unwrap();

    let events = log.lock().unwrap().clone();
    let pos = |worker: &str, phase: Phase| {
        events
            .iter()
            .position(|e| e.worker == worker && e.phase == phase)
            .unwrap_or_else(|| panic!("missing {worker} {phase:?} in {events:?}"))
    };
    assert!(pos("worker-g1", Phase::Serve) < pos("worker-g1", Phase::Drain), "{events:?}");
    assert!(pos("worker-g1", Phase::Drain) < pos("worker-g1", Phase::Unregister), "{events:?}");
    assert!(pos("worker-g1", Phase::Unregister) < pos("worker-g2", Phase::Register), "{events:?}");
    assert_eq!(host.phase(CAPABILITY, 1), Some(GenerationPhase::Unregistered));
    assert_eq!(host.phase(CAPABILITY, 2), Some(GenerationPhase::Serving));

    let expected_g2 = vec![
        expected_storage_grant(MEDIA_INDEX, &root, INDEX_NAME, Some(2)),
        expected_storage_grant(COMPAT_STATE, &root, COMPAT_NAME, Some(2)),
        expected_storage_grant(HLS_PACKAGES, &root, HLS_NAME, Some(2)),
    ];
    assert_eq!(worker2.grants(), expected_g2);
    assert_eq!(conn2.core.leases(), expected_g2);
    for name in [INDEX_NAME, COMPAT_NAME, HLS_NAME] {
        let k = key(name);
        assert_eq!(table.holders(&k), vec![holder(2)]);
        assert_eq!(table.epoch(&k), 2);
        assert!(table.write(&k, &holder(2), 2).is_ok());
        assert_eq!(table.write(&k, &holder(1), 1).unwrap_err().fault, Fault::Conflict);
        assert_eq!(table.write(&k, &holder(1), 2).unwrap_err().fault, Fault::Conflict);
    }
    assert_eq!(info(&host).await, json!({"worker": "worker-g2", "lease_ids": [MEDIA_INDEX, COMPAT_STATE, HLS_PACKAGES]}));

    // Extra fixture/provider step: the new owner's marker is installed. The
    // old cooperative owner is then fenced on its next checked write, and
    // cannot overwrite the new owner's data. The host did not intercept the
    // file write; the stale rejection comes from StorageMarker::check in the
    // fixture, as in a cooperative media worker.
    worker2.install_markers();
    worker2.write_checked(MEDIA_INDEX, "catalog.txt", b"catalog owned by g2").unwrap();
    worker2.write_checked(COMPAT_STATE, "compat.txt", b"compat owned by g2").unwrap();
    worker2.write_checked(HLS_PACKAGES, "hls.txt", b"hls owned by g2").unwrap();
    assert_eq!(worker1.write_checked(MEDIA_INDEX, "catalog.txt", b"stale g1 write").unwrap_err(), Fault::Conflict);
    assert_eq!(worker1.write_checked(COMPAT_STATE, "compat.txt", b"stale g1 write").unwrap_err(), Fault::Conflict);
    assert_eq!(worker1.write_checked(HLS_PACKAGES, "hls.txt", b"stale g1 write").unwrap_err(), Fault::Conflict);
    assert_eq!(std::fs::read(storage_dir(&root, INDEX_NAME).join("catalog.txt")).unwrap(), b"catalog owned by g2");
    assert_eq!(std::fs::read(storage_dir(&root, COMPAT_NAME).join("compat.txt")).unwrap(), b"compat owned by g2");
    assert_eq!(std::fs::read(storage_dir(&root, HLS_NAME).join("hls.txt")).unwrap(), b"hls owned by g2");
    assert_eq!(StorageMarker::read_epoch(&storage_dir(&root, INDEX_NAME)).unwrap(), 2);
    assert_eq!(StorageMarker::read_epoch(&storage_dir(&root, COMPAT_NAME)).unwrap(), 2);
    assert_eq!(StorageMarker::read_epoch(&storage_dir(&root, HLS_NAME)).unwrap(), 2);

    // Host guarantee: while the media capability holds the exclusive storage lease,
    // another capability asking for the same named storage resource cannot
    // activate (conflict before register; no marker or route is granted).
    let rival_log = Arc::new(Mutex::new(Vec::new()));
    let rival_doc = signed(storage_manifest("media-rival", "1.0.0", abi_minor));
    let rival = MediaWorker::new("rival", "g1", rival_log.clone());
    let rival_ticket = host.admit(&rival_doc).unwrap();
    let rival_runtime = CapabilityRuntime::new(rival_ticket.manifest.clone(), rival.clone());
    let rival_conn = rival_runtime.connect_unix(&socket, &rival_ticket.launch_handle).await.unwrap();
    let err = host.activate(&rival_ticket).await.unwrap_err();
    assert_eq!(err.fault(), Fault::Conflict, "rival exclusive storage grant: {err:?}");
    assert!(rival.grants().is_empty(), "rival reached register despite refused grant");
    assert!(!rival_log.lock().unwrap().iter().any(|e| e.phase == Phase::Register));
    assert_eq!(host.active_generation(CAPABILITY), Some(2));
    assert_eq!(host.active_generation("media-rival"), None);
    drop(rival_conn);

    host.unload(CAPABILITY).await.unwrap();
    assert!(table.holders(&key(INDEX_NAME)).is_empty());
    assert!(table.holders(&key(COMPAT_NAME)).is_empty());
    assert!(table.holders(&key(HLS_NAME)).is_empty());
    listener.abort();
}

async fn restart_continues_epoch_on_disposable_storage_and_refuses_old_writer_at(abi_minor: u32) {
    init_tracing();
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("storage");
    let socket1 = temp.path().join("host1.sock");
    let socket2 = temp.path().join("host2.sock");

    // First host process-equivalent: fresh in-memory lease table, same
    // temporary storage root, synthetic manifest.
    let table1 = LeaseTable::new();
    let host1 = host_with_leases(table1.clone(), &root, abi_minor);
    let listener1 = host1.serve_unix(&socket1).unwrap();
    let doc = signed(storage_manifest(CAPABILITY, "1.0.0", abi_minor));
    let log1 = Arc::new(Mutex::new(Vec::new()));
    let worker1 = MediaWorker::new("worker-before-restart", "g1", log1.clone());
    let (ticket1, mut conn1) = activate_worker(&host1, &socket1, &doc, worker1.clone()).await;
    assert_eq!(ticket1.generation, 1);
    assert_eq!(conn1.core.minor(), abi_minor);
    assert_eq!(host1.negotiated_minor(CAPABILITY, 1), Some(abi_minor));
    assert_eq!(worker1.grants(), vec![
        expected_storage_grant(MEDIA_INDEX, &root, INDEX_NAME, Some(1)),
        expected_storage_grant(COMPAT_STATE, &root, COMPAT_NAME, Some(1)),
        expected_storage_grant(HLS_PACKAGES, &root, HLS_NAME, Some(1)),
    ]);

    // Fixture/provider installs markers and the cooperative owner writes
    // disposable plain-text state into all three temporary storage areas.
    worker1.install_markers();
    worker1.write_checked(MEDIA_INDEX, "state.txt", b"disposable media index state v1").unwrap();
    worker1.write_checked(COMPAT_STATE, "state.txt", b"disposable compat state v1").unwrap();
    worker1.write_checked(HLS_PACKAGES, "state.txt", b"disposable hls state v1").unwrap();
    assert_eq!(StorageMarker::read_epoch(&storage_dir(&root, INDEX_NAME)).unwrap(), 1);
    assert_eq!(StorageMarker::read_epoch(&storage_dir(&root, COMPAT_NAME)).unwrap(), 1);
    assert_eq!(StorageMarker::read_epoch(&storage_dir(&root, HLS_NAME)).unwrap(), 1);

    // Orderly stop of the first host/worker before the next owner starts.
    host1.unload(CAPABILITY).await.unwrap();
    tokio::time::timeout(Duration::from_secs(5), conn1.closed()).await.unwrap();
    assert!(table1.holders(&key(INDEX_NAME)).is_empty());
    assert!(table1.holders(&key(COMPAT_NAME)).is_empty());
    assert!(table1.holders(&key(HLS_NAME)).is_empty());
    listener1.abort();

    // Restart equivalent: a brand-new host and in-memory lease table. The
    // host does not read markers itself; as the core provider does on start
    // (CapabilityManager::new), this fixture seeds each resource epoch from
    // the durable marker/epoch record on disk. It also reserves the recorded
    // generation, as the workload backend does after a core restart.
    let table2 = LeaseTable::new();
    for (name, path) in [
        (INDEX_NAME, storage_dir(&root, INDEX_NAME)),
        (COMPAT_NAME, storage_dir(&root, COMPAT_NAME)),
        (HLS_NAME, storage_dir(&root, HLS_NAME)),
    ] {
        let seen = StorageMarker::read(&path)
            .map(|m| m.epoch)
            .unwrap_or(0)
            .max(StorageMarker::read_epoch(&path).unwrap_or(0));
        assert_eq!(seen, 1);
        table2.seed_epoch(&key(name), seen);
    }
    let host2 = host_with_leases(table2.clone(), &root, abi_minor);
    host2.reserve_generations(ticket1.generation);
    let listener2 = host2.serve_unix(&socket2).unwrap();
    let log2 = Arc::new(Mutex::new(Vec::new()));
    let worker2 = MediaWorker::new("worker-after-restart", "g2", log2.clone());
    let (ticket2, conn2) = activate_worker(&host2, &socket2, &doc, worker2.clone()).await;
    assert_eq!(ticket2.generation, 2, "recorded generation reserved across restart");
    assert_eq!(conn2.core.minor(), abi_minor);
    assert_eq!(host2.negotiated_minor(CAPABILITY, 2), Some(abi_minor));
    assert_eq!(worker2.grants(), vec![
        expected_storage_grant(MEDIA_INDEX, &root, INDEX_NAME, Some(2)),
        expected_storage_grant(COMPAT_STATE, &root, COMPAT_NAME, Some(2)),
        expected_storage_grant(HLS_PACKAGES, &root, HLS_NAME, Some(2)),
    ]);

    // Gap asserted: the fresh host granted epoch 2 but did not rewrite the
    // disk markers; they still say epoch 1 until the fixture/provider step.
    assert_eq!(StorageMarker::read_epoch(&storage_dir(&root, INDEX_NAME)).unwrap(), 1);
    assert_eq!(StorageMarker::read_epoch(&storage_dir(&root, COMPAT_NAME)).unwrap(), 1);
    assert_eq!(StorageMarker::read_epoch(&storage_dir(&root, HLS_NAME)).unwrap(), 1);

    // Extra fixture/provider step installs epoch 2 markers. The new
    // cooperative owner reads the surviving disposable state, writes the
    // next version, and the old owner's marker is now stale.
    worker2.install_markers();
    assert_eq!(worker2.read_checked(MEDIA_INDEX, "state.txt").unwrap(), b"disposable media index state v1");
    assert_eq!(worker2.read_checked(COMPAT_STATE, "state.txt").unwrap(), b"disposable compat state v1");
    assert_eq!(worker2.read_checked(HLS_PACKAGES, "state.txt").unwrap(), b"disposable hls state v1");
    worker2.write_checked(MEDIA_INDEX, "state.txt", b"disposable media index state v2").unwrap();
    worker2.write_checked(COMPAT_STATE, "state.txt", b"disposable compat state v2").unwrap();
    worker2.write_checked(HLS_PACKAGES, "state.txt", b"disposable hls state v2").unwrap();
    assert_eq!(worker1.write_checked(MEDIA_INDEX, "state.txt", b"stale pre-restart write").unwrap_err(), Fault::Conflict);
    assert_eq!(worker1.write_checked(COMPAT_STATE, "state.txt", b"stale pre-restart write").unwrap_err(), Fault::Conflict);
    assert_eq!(worker1.write_checked(HLS_PACKAGES, "state.txt", b"stale pre-restart write").unwrap_err(), Fault::Conflict);
    assert_eq!(std::fs::read(storage_dir(&root, INDEX_NAME).join("state.txt")).unwrap(), b"disposable media index state v2");
    assert_eq!(std::fs::read(storage_dir(&root, COMPAT_NAME).join("state.txt")).unwrap(), b"disposable compat state v2");
    assert_eq!(std::fs::read(storage_dir(&root, HLS_NAME).join("state.txt")).unwrap(), b"disposable hls state v2");

    // Host lease-table check after restart: current holder/epoch accepted,
    // stale holder/epoch refused; the new holder owns the only lease.
    for name in [INDEX_NAME, COMPAT_NAME, HLS_NAME] {
        let k = key(name);
        assert_eq!(table2.epoch(&k), 2);
        assert_eq!(table2.holders(&k), vec![holder(2)]);
        assert!(table2.write(&k, &holder(2), 2).is_ok());
        assert_eq!(table2.write(&k, &holder(1), 1).unwrap_err().fault, Fault::Conflict);
    }

    host2.unload(CAPABILITY).await.unwrap();
    listener2.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn exact_register_grant_handoff_rejects_rival_and_stale_marker_abi_1_2() {
    exact_register_grant_handoff_rejects_rival_and_stale_marker_at(2).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn exact_register_grant_handoff_rejects_rival_and_stale_marker_abi_1_6() {
    exact_register_grant_handoff_rejects_rival_and_stale_marker_at(6).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn restart_continues_epoch_on_disposable_storage_and_refuses_old_writer_abi_1_2() {
    restart_continues_epoch_on_disposable_storage_and_refuses_old_writer_at(2).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn restart_continues_epoch_on_disposable_storage_and_refuses_old_writer_abi_1_6() {
    restart_continues_epoch_on_disposable_storage_and_refuses_old_writer_at(6).await;
}
