// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Real Unix transport, private storage grants and a lost POST response.
use super::*;
use ozma_capability::{
    client::CapabilityRuntime,
    host::{LeaseHolder, LeaseProvider},
    leases::{DurableStorageLeases, LeaseTable, ResourceKey, StorageEvidence, StorageStart},
    manifest::LeaseKind,
    wire::{LeaseGrant, Phase, ENV_LAUNCH_HANDLE, ENV_SOCKET},
    Fault, FaultError,
};
use std::{
    env, io::Write, mem::ManuallyDrop, os::unix::fs::DirBuilderExt, path::PathBuf, time::Duration,
};
use tokio::{process::Command, time::timeout};

const LOST: i32 = 73;
const LIMIT: Duration = Duration::from_secs(15);

fn grant(root: &Path) -> LeaseGrant {
    let mut wire = LeaseGrant::new("media-index", LeaseKind::Storage);
    wire.path = Some(root.join("index").to_str().unwrap().into());
    wire
}

fn evidence(root: &Path) -> StorageEvidence {
    let wire = grant(root);
    StorageEvidence::new(
        root.join("private"),
        "probe".into(),
        Arc::new(move |_, lease| {
            assert_eq!(lease.id, "media-index");
            assert_eq!(lease.name, "media/index");
            Ok((
                ResourceKey::new(LeaseKind::Storage, &lease.name),
                wire.clone(),
            ))
        }),
    )
    .unwrap()
}

struct Writer {
    root: PathBuf,
    manifest: Arc<Manifest>,
    generation: u64,
}

impl Writer {
    // Resolve from the test's fixed policy, never from a path in a request.
    fn verified(&self, cx: &Cx) -> Result<PathBuf, FaultError> {
        let holder = LeaseHolder {
            capability: "probe",
            manifest: &self.manifest,
            generation: self.generation,
            minor: cx.core.minor(),
        };
        let records = evidence(&self.root).restore_source(self.generation)(&holder)?;
        let [(_, record)] = records.as_slice() else {
            return Err(FaultError::new(
                Fault::Conflict,
                "expected one storage grant",
            ));
        };
        let mut expected = grant(&self.root);
        expected.epoch = Some(record.epoch);
        if holder.minor != 6 || cx.core.leases() != [expected] {
            return Err(FaultError::new(Fault::Conflict, "unexpected storage grant"));
        }
        Ok(self.root.join("index"))
    }
}

#[async_trait]
impl Capability for Writer {
    async fn lifecycle(&self, phase: Phase, cx: &Cx) -> Result<Option<String>, HandlerError> {
        if matches!(phase, Phase::Register | Phase::Serve) {
            self.verified(cx)?;
        }
        Ok(None)
    }

    async fn http(&self, request: HttpRequest, cx: Cx) -> Result<HttpResponse, HandlerError> {
        let Ok(path) = self.verified(&cx) else {
            return Ok(HttpResponse::json(
                503,
                &json!({"detail":"storage unavailable"}),
            ));
        };
        // The parent alone owns cleanup of the leased directory.
        let db = ManuallyDrop::new(Scratch(path));
        let now = fs::read_to_string(self.root.join("clock")).unwrap();
        fs::OpenOptions::new()
            .append(true)
            .open(self.root.join("dispatches"))
            .unwrap()
            .write_all(b"post\n")
            .unwrap();
        let response = write(&db, request, &now, || {
            // Fault injection after the progress row and audit trigger ran.
            if self.root.join("interrupt").exists() {
                fs::write(self.root.join("index/.ozma-lease-epoch"), "99").unwrap();
            }
            self.verified(&cx).is_ok()
        })
        .await;
        if response.status == 200 && self.root.join("lose-response").exists() {
            // SQLite committed, but the runtime has never seen the reply.
            std::process::exit(LOST);
        }
        Ok(response)
    }
}

#[tokio::test]
#[ignore = "started by unix_progress_handoff"]
async fn worker() {
    let Ok(generation) = env::var("PROGRESS_GENERATION") else {
        return;
    };
    let generation = generation.parse().unwrap();
    let manifest = Arc::new(signed(true).0.manifest);
    let writer = Arc::new(Writer {
        root: env::current_dir().unwrap(),
        manifest: manifest.clone(),
        generation,
    });
    let runtime = CapabilityRuntime::new(manifest, writer);
    runtime.set_offer_minor(6);
    let mut conn = runtime
        .connect_unix(
            env::var(ENV_SOCKET).unwrap(),
            &env::var(ENV_LAUNCH_HANDLE).unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(conn.generation, generation);
    conn.closed().await;
}

fn reject_stale(root: &Path, manifest: &Manifest) {
    let stale =
        DurableStorageLeases::new(LeaseTable::new(), evidence(root), StorageStart::Readmit(1));
    let holder = LeaseHolder {
        capability: "probe",
        generation: 1,
        manifest,
        minor: 6,
    };
    assert_eq!(stale.restore(&holder).unwrap_err().fault, Fault::Conflict);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn unix_progress_handoff() {
    let fixture = capture_fixture();
    let case = |name: &str| fixture.cases.iter().find(|c| c.name == name).unwrap();
    let insert = case("insert below threshold");
    let update = case("session at threshold");
    let replacement = case("replacement grant direct");
    let reset = case("admin reset");
    let (scratch, _) = seeded(&fixture);
    let root = scratch.0.canonicalize().unwrap();
    for dir in ["private", "index"] {
        fs::DirBuilder::new()
            .mode(0o700)
            .create(root.join(dir))
            .unwrap();
    }
    let db = Scratch(root.join("index"));
    fs::rename(root.join("native.sqlite"), db.0.join("native.sqlite")).unwrap();
    let log = root.join("dispatches");
    fs::write(&log, []).unwrap();
    db.open().execute_batch("CREATE TABLE writes(at TEXT);
        CREATE TRIGGER inserted AFTER INSERT ON media_playback_progress BEGIN INSERT INTO writes VALUES(new.updated_at); END;
        CREATE TRIGGER updated AFTER UPDATE ON media_playback_progress BEGIN INSERT INTO writes VALUES(new.updated_at); END;").unwrap();
    let check = |expected: &[&str]| {
        let aborted = usize::from(root.join("aborted").exists());
        assert_eq!(
            fs::read(&log).unwrap(),
            b"post\n".repeat(expected.len() + aborted)
        );
        let times: String = db
            .open()
            .query_row(
                "SELECT json_group_array(at ORDER BY rowid) FROM writes",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(&times).unwrap(),
            json!(expected)
        );
    };
    let clock = root.join("clock");
    let lose = root.join("lose-response");
    for generation in [1, 2] {
        let (doc, verifier) = signed(true);
        let start = if generation == 1 {
            StorageStart::Provision
        } else {
            StorageStart::Retired
        };
        let table = LeaseTable::new();
        let mut config = HostConfig::new(legacy::media_abi16_descriptor());
        config.connect_timeout = LIMIT;
        config.leases = Arc::new(DurableStorageLeases::new(
            table.clone(),
            evidence(&root),
            start,
        ));
        let host = Host::new(config, verifier, Arc::new(NoCoreService));
        host.reserve_generations(generation - 1);
        let listener = host
            .serve_unix(root.join(format!("{generation}.sock")))
            .unwrap();
        let ticket = host.admit(&doc).unwrap();
        assert_eq!(ticket.generation, generation);
        let mut child = Command::new(env::current_exe().unwrap())
            .args([
                "--ignored",
                "--exact",
                "shadow::sqlite::progress_write_test::dispatch::unix::worker",
                "--nocapture",
            ])
            .current_dir(&root)
            .stdout(std::process::Stdio::null())
            .env_clear()
            .envs(host.launch_environment(&ticket))
            .env("PROGRESS_GENERATION", generation.to_string())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        host.activate(&ticket).await.unwrap();
        assert_eq!(host.negotiated_minor("probe", generation), Some(6));
        let key = ResourceKey::new(LeaseKind::Storage, "media/index");
        assert_eq!(table.epoch(&key), generation);
        let (router, auth) = controller(
            host.clone(),
            ticket.manifest.clone(),
            &root,
            Implementation::RustProcess,
        );
        let token = auth.issue("fixture-user-1", &[Scope::Write]);
        if generation == 1 {
            fs::write(&clock, &insert.now).unwrap();
            let before = progress_rows(&db.open());
            let read = auth.issue("fixture-user-1", &[Scope::Read]);
            assert_eq!(send(&router, Some(&read), &insert.raw).await.0, 403);
            let epoch = db.0.join(".ozma-lease-epoch");
            fs::write(&epoch, "99").unwrap();
            assert_eq!(
                send(&router, Some(&token), &insert.raw).await,
                (503, json!({"detail":"storage unavailable"}))
            );
            fs::write(&epoch, "1").unwrap();
            check(&[]);
            assert_eq!(progress_rows(&db.open()), before);
            fs::write(root.join("interrupt"), []).unwrap();
            assert_eq!(
                send(&router, Some(&token), &insert.raw).await,
                (503, json!({"detail":"storage unavailable"}))
            );
            assert_eq!(fs::read(&epoch).unwrap(), b"99");
            fs::rename(root.join("interrupt"), root.join("aborted")).unwrap();
            check(&[]);
            assert_eq!(progress_rows(&db.open()), before);
            fs::write(&epoch, "1").unwrap();
            assert_eq!(
                send(&router, Some(&token), &insert.raw).await,
                (200, insert.body.clone())
            );
            assert_eq!(progress_rows(&db.open()), insert.rows);
            fs::write(&clock, &update.now).unwrap();
            fs::write(&lose, []).unwrap();
            let reply = timeout(LIMIT, send(&router, Some(&token), &update.raw))
                .await
                .unwrap();
            assert_eq!(
                timeout(LIMIT, child.wait()).await.unwrap().unwrap().code(),
                Some(LOST)
            );
            assert_eq!(reply.0, 504, "{reply:?}");
            host.fence_generation("probe", generation);
            fs::remove_file(&lose).unwrap();
            assert_eq!(progress_rows(&db.open()), update.rows);
            check(&[&insert.now, &update.now]);
        } else {
            reject_stale(&root, &doc.manifest);
            assert_eq!(progress_rows(&db.open()), update.rows);
            check(&[&insert.now, &update.now]);
            fs::write(&clock, &replacement.now).unwrap();
            assert_eq!(
                send(&router, Some(&token), &replacement.raw).await,
                (200, replacement.body.clone())
            );
            assert_eq!(progress_rows(&db.open()), replacement.rows);
            fs::write(&clock, &reset.now).unwrap();
            let admin = auth.issue("fixture-user-1", &[Scope::Admin]);
            assert_eq!(
                send(&router, Some(&admin), &reset.raw).await,
                (200, reset.body.clone())
            );
            check(&[&insert.now, &update.now, &replacement.now, &reset.now]);
            host.unload("probe").await.unwrap();
            assert!(timeout(LIMIT, child.wait())
                .await
                .unwrap()
                .unwrap()
                .success());
            assert_eq!(progress_rows(&db.open()), reset.rows);
        }
        assert!(table.holders(&key).is_empty());
        reject_stale(&root, &doc.manifest);
        listener.abort();
    }
}
