// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Real Unix transport, private storage grants and a lost POST response.
mod direct;
mod hls;
mod native_posts;
mod native_reads;
mod ownership;
mod placement;
mod playback;
mod progress;
mod provider_sync;
mod schedule;
mod stores;
pub(super) mod tickets;
mod watches;
mod workflows;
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

// Send each Unix-worker request through the real TCP edge on an ephemeral
// loopback port. A fresh connection makes implicit client retries impossible.
struct Loopback {
    addr: std::net::SocketAddr,
    server: tokio::task::JoinHandle<()>,
    progress_posts: Arc<std::sync::atomic::AtomicUsize>,
}

impl Loopback {
    async fn start(router: Router) -> Self {
        Self::bind(router, 0).await
    }

    async fn bind(router: Router, port: u16) -> Self {
        let listener = tokio::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, port))
            .await
            .unwrap();
        let addr = listener.local_addr().unwrap();
        let progress_posts = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let router = if port != 0 {
            // Count arrivals before authentication or dispatch, including any
            // retry that reaches the edge after its worker has died.
            let count = progress_posts.clone();
            router.layer(axum::middleware::from_fn(
                move |req: axum::extract::Request, next: axum::middleware::Next| {
                    if req.method() == axum::http::Method::POST && req.uri().path() == PATH {
                        count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    }
                    next.run(req)
                },
            ))
        } else {
            router
        };
        let server = tokio::spawn(async move {
            axum::serve(
                listener,
                router.into_make_service_with_connect_info::<ConnInfo>(),
            )
            .await
            .unwrap();
        });
        Self {
            addr,
            server,
            progress_posts,
        }
    }

    async fn close(&mut self) {
        self.server.abort();
        assert!((&mut self.server).await.unwrap_err().is_cancelled());
    }
}

impl Drop for Loopback {
    fn drop(&mut self) {
        self.server.abort();
    }
}

async fn send(router: &Loopback, token: Option<&str>, raw: &str) -> (u16, Value) {
    send_to(router, PATH, token, raw).await
}

async fn send_to(router: &Loopback, path: &str, token: Option<&str>, raw: &str) -> (u16, Value) {
    let (status, headers, body) = exchange(router, path, token, raw).await;
    if path != PATH && status == 200 {
        assert!(headers
            .lines()
            .any(|h| h.eq_ignore_ascii_case("cache-control: no-store")));
    }
    (status, serde_json::from_slice(&body).unwrap())
}

async fn exchange(
    router: &Loopback,
    path: &str,
    token: Option<&str>,
    raw: &str,
) -> (u16, String, Vec<u8>) {
    let target = path.split('?').next().unwrap();
    let method = if target.starts_with("/api/v1/media/catalog/items/")
        && target.split('/').count() == 9
        && (target.ends_with("/identity") || target.ends_with("/metadata"))
    {
        "PUT"
    } else if matches!(target, READ | CONTINUE | "/api/v1/media/offers/select")
        || path.starts_with("/api/v1/media/catalog/")
        || path.ends_with("/content")
        || path.ends_with("/tracks")
        || path.starts_with(HLS)
        || path.starts_with(&format!("{PATH}?"))
    {
        "GET"
    } else {
        "POST"
    };
    exchange_method(router, method, path, token, raw).await
}

async fn exchange_method(
    router: &Loopback,
    method: &str,
    path: &str,
    token: Option<&str>,
    raw: &str,
) -> (u16, String, Vec<u8>) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    timeout(LIMIT, async {
        let mut socket = tokio::net::TcpStream::connect(router.addr).await.unwrap();
        let auth = token.map(|s| format!("Authorization: Bearer {s}\r\n")).unwrap_or_default();
        let request = format!("{method} {path} HTTP/1.1\r\nHost: {}\r\nConnection: close\r\nContent-Type: application/json\r\nX-Ozma-Legacy-Credential-Authorization: Bearer forged-carrier\r\n{auth}Content-Length: {}\r\n\r\n{raw}",router.addr,raw.len());
        socket.write_all(request.as_bytes()).await.unwrap();
        let mut bytes = Vec::new();
        let limit = if path.starts_with(HLS) { 1024*1024 + 8192 } else { 65536 };
        socket.take(limit+1).read_to_end(&mut bytes).await.unwrap();
        assert!(bytes.len() as u64 <= limit);
        if path.starts_with(HLS) { hls::contained(&bytes, token); }
        let end = bytes.windows(4).position(|w| w == b"\r\n\r\n").unwrap();
        let headers = std::str::from_utf8(&bytes[..end]).unwrap();
        let status = headers.split_whitespace().nth(1).unwrap().parse::<u16>().unwrap();
        (status, headers.to_owned(), bytes[end+4..].to_vec())
    }).await.unwrap()
}

pub(super) const STORES: [(&str, &str, &str); 4] = [
    ("media-index", "media/index", "index"),
    ("playback-registry", "media/playback", "registry"),
    ("jellyfin-compat-state", "media/jellyfin-compat", "compat"),
    ("hls-packages", "media/hls", "hls"),
];

fn grant(root: &Path, id: &str) -> LeaseGrant {
    let (_, _, dir) = STORES.iter().find(|s| s.0 == id).unwrap();
    let mut wire = LeaseGrant::new(id, LeaseKind::Storage);
    wire.path = Some(root.join(dir).to_str().unwrap().into());
    wire
}

fn capability(root: &Path) -> &'static str {
    if root.join(tickets::AUTHORITY).is_dir() {
        "media"
    } else {
        "probe"
    }
}

fn evidence(root: &Path) -> StorageEvidence {
    let policy = root.to_owned();
    StorageEvidence::new(
        ownership::control(root),
        capability(root).into(),
        Arc::new(move |_, lease| {
            assert!(STORES.iter().any(|s| s.0 == lease.id && s.1 == lease.name));
            Ok((
                ResourceKey::new(LeaseKind::Storage, &lease.name),
                grant(&policy, &lease.id),
            ))
        }),
    )
    .unwrap()
}

#[derive(Clone)]
struct Writer {
    deferred_owner: Option<Arc<std::sync::OnceLock<fs::File>>>,
    probing: Arc<tokio::sync::Mutex<()>>,
    jobs: hls::prepare::jobs::Queue,
    preparing: Arc<tokio::sync::Mutex<()>>,
    issuer: Option<Arc<JwtKeyRing>>,
    discovery_port: Arc<std::sync::OnceLock<u16>>,
    progress: Arc<std::sync::OnceLock<crate::shadow::sqlite::SyntheticIndex>>,
    packaged_wal: Arc<std::sync::Mutex<Option<rusqlite::Connection>>>,
    direct: std::sync::OnceLock<crate::jellyfin::DirectStream>,
    streams: hls::Streams,
    registry: std::sync::OnceLock<crate::playback_writer::Writer>,
    root: PathBuf,
    manifest: Arc<Manifest>,
    generation: u64,
}

impl Writer {
    // Resolve from the test's fixed policy, never from a path in a request.
    fn verified(&self, cx: &Cx) -> Result<(), FaultError> {
        let holder = LeaseHolder {
            capability: &self.manifest.id,
            manifest: &self.manifest,
            generation: self.generation,
            minor: cx.core.minor(),
        };
        let records = evidence(&self.root).restore_source(self.generation)(&holder)?;
        let expected: Vec<_> = records
            .iter()
            .map(|(id, record)| {
                let mut wire = grant(&self.root, id);
                wire.epoch = Some(record.epoch);
                wire
            })
            .collect();
        if holder.minor != 6
            || records.len() != STORES.len()
            || cx.core.leases() != expected
            || !expected
                .iter()
                .zip(STORES)
                .all(|(wire, (id, _, _))| wire.id == id)
            || !stores::valid(&self.root)
        {
            return Err(FaultError::new(Fault::Conflict, "unexpected storage grant"));
        }
        Ok(())
    }
}

#[async_trait]
impl Capability for Writer {
    async fn lifecycle(&self, phase: Phase, cx: &Cx) -> Result<Option<String>, HandlerError> {
        // A competing Host must negotiate before its durable grant is checked.
        // Even an unexpected registration cannot touch a store without the lock.
        if let Some(lock) = &self.deferred_owner {
            if matches!(phase, Phase::Register) {
                lock.set(ownership::acquire(&self.root).unwrap()).unwrap();
            }
            if matches!(phase, Phase::Health | Phase::Serve) {
                assert!(lock.get().is_some());
            }
        }
        if matches!(phase, Phase::Drain | Phase::Unregister) {
            self.streams.stop().await;
            self.jobs.clear();
        }
        if matches!(phase, Phase::Unregister) {
            drop(self.packaged_wal.lock().unwrap().take());
        }
        if matches!(phase, Phase::Register | Phase::Health | Phase::Serve) {
            self.verified(cx)?;
        }
        if matches!(phase, Phase::Serve) {
            ownership::confined::verify(&self.root);
            let index = crate::shadow::sqlite::SyntheticIndex::worker_progress()
                .map_err(|_| FaultError::new(Fault::Conflict, "progress index unavailable"))?;
            let packaged = self.root.join("media.env").is_file();
            if packaged {
                // Join the existing WAL only after admission and file validation.
                // Keep an idle connection, never a read transaction or snapshot.
                let denied = || FaultError::new(Fault::Conflict, "packaged index WAL unavailable");
                let db = index.open("index/native.sqlite").map_err(|_| denied())?;
                let mode: String = db
                    .query_row("PRAGMA main.journal_mode", [], |r| r.get(0))
                    .map_err(|_| denied())?;
                if mode != "wal" || !db.is_autocommit() {
                    return Err(denied().into());
                }
                *self.packaged_wal.lock().unwrap() = Some(db);
            }
            self.progress
                .set(index)
                .map_err(|_| FaultError::new(Fault::Conflict, "progress already initialized"))?;
            hls::prepare::recover(self, cx)
                .map_err(|_| FaultError::new(Fault::Conflict, "HLS recovery refused"))?;
            let denied = || FaultError::new(Fault::Conflict, "playback registry unavailable");
            let boot =
                fs::read_to_string("/proc/sys/kernel/random/boot_id").map_err(|_| denied())?;
            let db = ManuallyDrop::new(Scratch(self.root.join("registry")));
            let mut registry = if packaged {
                crate::playback_writer::Writer::new(
                    crate::playback::LEASE_TTL_SECONDS,
                    crate::playback::MAX_SESSIONS as i64,
                )
            } else {
                crate::playback_writer::Writer::new(10.0, 4)
            }
            .unwrap();
            registry
                .reopen(&mut db.open(), boot.trim())
                .map_err(|_| denied())?;
            self.registry.set(registry).map_err(|_| denied())?;
            let stream = crate::jellyfin::DirectStream::open(&self.root.join("compat"))
                .map_err(|_| denied())?;
            self.direct.set(stream).map_err(|_| denied())?;
            schedule::start(self, cx).await?;
            provider_sync::start(self, cx).await?;
            hls::prepare::transcode::start(self, cx).await?;
        }
        Ok(None)
    }

    async fn http(&self, request: HttpRequest, cx: Cx) -> Result<HttpResponse, HandlerError> {
        if matches!(request.route.as_str(), CONTROL | PLAY | OFFER_PLAY) {
            return Ok(native_posts::handle(self, request, &cx).await);
        }
        if matches!(
            request.route.as_str(),
            ACQUISITIONS | ARTWORK | SEERR | HEALTH | ROUTER_SEARCH
        ) {
            return Ok(native_reads::handle(self, request, &cx));
        }
        if matches!(
            request.route.as_str(),
            PLACE_LIST | PLACE_PUT | OPT_LIST | OPT_PUT | PLACE_JOBS | PLACE_CANCEL
        ) {
            return Ok(placement::handle(self, request, &cx).await);
        }
        if matches!(
            request.route.as_str(),
            WF_LIST | WF_GET | WF_SUBMIT | WF_CANCEL | WF_RECONSIDER | WF_RESUME | WF_DISPATCH
        ) {
            return Ok(workflows::handle(self, request, &cx).await);
        }
        if matches!(
            request.route.as_str(),
            WATCH_READ | WATCH_WRITE | MOVIE_READ | MOVIE_CANCEL
        ) {
            return Ok(watches::handle(self, request, &cx).await);
        }
        if matches!(request.route.as_str(), IDENTITY | METADATA) {
            let response = provider_sync::discovery::catalog::put(self, request, &cx).await;
            if response.status == 200 && self.root.join("lose-response").exists() {
                std::process::exit(LOST);
            }
            return Ok(response);
        }
        if matches!(
            request.route.as_str(),
            SEARCH | ITEM | SELECT | COLLECTIONS | MEMBERS | LIBRARY | CANDIDATES
        ) {
            return Ok(provider_sync::discovery::catalog::get(self, request, &cx));
        }
        if request.route == TRACKS {
            return Ok(hls::prepare::discovery::get(self, request, &cx).await);
        }
        if request.route == ISSUE_ROUTE {
            return Ok(provider_sync::discovery::content::issue(self, request, &cx));
        }
        if request.route == CONTENT_ROUTE {
            return Ok(provider_sync::discovery::content::serve(self, request, &cx).await);
        }
        if SERVER_PUBLIC.contains(&request.route.as_str())
            || SERVER_PRIVATE.contains(&request.route.as_str())
            || JF_LIBRARY.contains(&request.route.as_str())
            || CAPABILITIES.contains(&request.route.as_str())
            || LOGIN.contains(&request.route.as_str())
        {
            return Ok(direct::connection::dispatch(self, request, &cx).await);
        }
        if jellyfin_writes().any(|id| id == request.route) {
            return Ok(direct::mutations::dispatch(self, request, &cx).await);
        }
        if DIRECT.contains(&request.route.as_str()) {
            return Ok(direct::dispatch(self, request, &cx).await);
        }
        if JF_HLS.contains(&request.route.as_str()) {
            return Ok(hls::jellyfin::dispatch(self, request, &cx));
        }
        // Even the shared storage health check opens SQLite. Refuse a missing
        // WAL or changed file before that probe can bootstrap sidecars.
        let index_read = matches!(
            request.route.as_str(),
            PROGRESS_READ | CONTINUE_READ | BROWSE_READ
        );
        if index_read
            && !self
                .progress
                .get()
                .is_some_and(|index| index.check_files("index/native.sqlite").is_ok())
        {
            return Ok(HttpResponse::json(
                503,
                &json!({"detail":"storage unavailable"}),
            ));
        }
        if self.verified(&cx).is_err() {
            return Ok(HttpResponse::json(
                503,
                &json!({"detail":"storage unavailable"}),
            ));
        }
        if matches!(request.route.as_str(), JOB_GET | JOB_CANCEL | HLS_CLOSE) {
            return Ok(hls::prepare::jobs::dispatch(self, request, &cx).await);
        }
        if request.route == HLS_POST {
            if self.root.join(tickets::HLS_EXPERIMENT).is_file() {
                return Ok(hls::ticket::issue(self, request, &cx));
            }
            return Ok(hls::prepare::post(self, request, cx).await);
        }
        if request.route == HLS_ROUTE {
            return Ok(hls::dispatch(self, request, &cx));
        }
        if index_read {
            return Ok(progress::dispatch(self, request, &cx));
        }
        if request.route != ROUTE {
            return Ok(playback::dispatch(self, request, &cx).await);
        }
        // The parent alone owns cleanup of the leased directory.
        let db = ManuallyDrop::new(Scratch(self.root.join("index")));
        let now = fs::read_to_string(self.root.join("clock")).unwrap();
        fs::OpenOptions::new()
            .append(true)
            .open(self.root.join("dispatches"))
            .unwrap()
            .write_all(b"post\n")
            .unwrap();
        let response = write(&db, request, &now, || {
            if !ownership::checkpoint(&self.root, "before") {
                return false;
            }
            // Fault injection after the progress row and audit trigger ran.
            if let Ok(dir) = fs::read_to_string(self.root.join("interrupt")) {
                assert!(STORES.iter().any(|s| s.2 == dir));
                fs::write(
                    self.root
                        .join(dir)
                        .join(ozma_capability::leases::EPOCH_FILE),
                    "99",
                )
                .unwrap();
            }
            self.verified(&cx).is_ok()
        })
        .await;
        if response.status == 200 {
            ownership::checkpoint(&self.root, "after");
        }
        if response.status == 200 && self.root.join("lose-response").exists() {
            // SQLite committed, but the runtime has never seen the reply.
            std::process::exit(LOST);
        }
        Ok(response)
    }
}

#[test]
#[ignore = "started by Unix handoff tests"]
fn worker() {
    let Ok(generation) = env::var("PROGRESS_GENERATION") else {
        return;
    };
    let generation = generation.parse().unwrap();
    ownership::confined::audit();
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(serve(generation));
}

async fn serve(generation: u64) {
    let root = env::current_dir().unwrap();
    let deferred = env::var_os("TEST_COMPETING_HOST").is_some();
    let _owner = (!deferred).then(|| ownership::acquire(&root));
    let manifest = Arc::new(signed_as(true, capability(&root)).0.manifest);
    let writer = Arc::new(Writer {
        deferred_owner: deferred.then(Arc::default),
        probing: Arc::default(),
        jobs: Default::default(),
        preparing: Arc::default(),
        issuer: tickets::issuer(&root),
        discovery_port: Arc::default(),
        progress: Arc::default(),
        packaged_wal: Arc::default(),
        direct: std::sync::OnceLock::new(),
        streams: hls::Streams::default(),
        registry: std::sync::OnceLock::new(),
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
    if env::var_os("TEST_ORPHAN_GATE").is_some() {
        ownership::stop_before_register();
    }
    conn.closed().await;
}

fn reject_stale(root: &Path, manifest: &Manifest) {
    let stale =
        DurableStorageLeases::new(LeaseTable::new(), evidence(root), StorageStart::Readmit(1));
    let holder = LeaseHolder {
        capability: &manifest.id,
        generation: 1,
        manifest,
        minor: 6,
    };
    assert_eq!(stale.restore(&holder).unwrap_err().fault, Fault::Conflict);
}

fn workspace(fixture: &Fixture) -> (Scratch, playback::Trace) {
    workspace_with_source(fixture, false)
}

fn workspace_with_source(fixture: &Fixture, large_direct: bool) -> (Scratch, playback::Trace) {
    let (scratch, _) = seeded(fixture);
    let root = scratch.0.canonicalize().unwrap();
    for dir in std::iter::once("private").chain(STORES.map(|s| s.2)) {
        fs::DirBuilder::new()
            .mode(0o700)
            .create(root.join(dir))
            .unwrap();
    }
    let playback = playback::Trace::seed(&root);
    fs::rename(root.join("native.sqlite"), root.join("index/native.sqlite")).unwrap();
    stores::seed(&root, large_direct);
    (scratch, playback)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn unix_progress_handoff() {
    let fixture = capture_fixture();
    let case = |name: &str| fixture.cases.iter().find(|c| c.name == name).unwrap();
    let insert = case("insert below threshold");
    let update = case("session at threshold");
    let replacement = case("replacement grant direct");
    let reset = case("admin reset");
    let (scratch, mut playback) = workspace(&fixture);
    let root = scratch.0.canonicalize().unwrap();
    let db = Scratch(root.join("index"));
    // Keep the writer's WAL sidecars present for both read-only generations.
    let wal = db.open();
    wal.pragma_update(None, "journal_mode", "WAL").unwrap();
    let log = root.join("dispatches");
    fs::write(&log, []).unwrap();
    db.open().execute_batch("CREATE TABLE writes(at TEXT);
        CREATE TRIGGER inserted AFTER INSERT ON media_playback_progress BEGIN INSERT INTO writes VALUES(new.updated_at); END;
        CREATE TRIGGER updated AFTER UPDATE ON media_playback_progress BEGIN INSERT INTO writes VALUES(new.updated_at); END;").unwrap();
    let check = |expected: &[&str], aborted: usize| {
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
        let mut worker = Generation::start(&root, generation).await;
        let router = &worker.router;
        let auth = &worker.auth;
        let token = auth.issue("fixture-user-1", &[Scope::Write]);
        if generation == 1 {
            progress::gates(&worker).await;
            playback.acquire(router, auth).await;
            fs::write(&clock, &insert.now).unwrap();
            let before = progress_rows(&db.open());
            let read = auth.issue("fixture-user-1", &[Scope::Read]);
            assert_eq!(send(router, Some(&read), &insert.raw).await.0, 403);
            stores::drift(&root, router, auth, &insert.raw).await;
            check(&[], 0);
            assert_eq!(progress_rows(&db.open()), before);
            let epoch = db.0.join(".ozma-lease-epoch");
            fs::write(&epoch, "99").unwrap();
            assert_eq!(
                send(router, Some(&token), &insert.raw).await,
                (503, json!({"detail":"storage unavailable"}))
            );
            fs::write(&epoch, "1").unwrap();
            check(&[], 0);
            assert_eq!(progress_rows(&db.open()), before);
            for (n, (_, _, dir)) in STORES.iter().enumerate() {
                let epoch = root.join(dir).join(ozma_capability::leases::EPOCH_FILE);
                let prior = fs::read(&epoch).unwrap();
                fs::write(root.join("interrupt"), dir).unwrap();
                assert_eq!(
                    send(router, Some(&token), &insert.raw).await,
                    (503, json!({"detail":"storage unavailable"}))
                );
                assert_eq!(fs::read(&epoch).unwrap(), b"99");
                fs::remove_file(root.join("interrupt")).unwrap();
                check(&[], n + 1);
                assert_eq!(progress_rows(&db.open()), before);
                fs::write(&epoch, prior).unwrap();
            }
            assert_eq!(
                send(router, Some(&token), &insert.raw).await,
                (200, insert.body.clone())
            );
            assert_eq!(progress_rows(&db.open()), insert.rows);
            progress::reconcile(&worker, &insert.body, &["fx-a", "fx-b", "fx-c"]).await;
            progress::revoke(&worker, &wal, &insert.body).await;
            check(&[&insert.now], STORES.len());
            fs::write(&clock, &update.now).unwrap();
            fs::write(&lose, []).unwrap();
            let reply = send(router, Some(&token), &update.raw).await;
            assert_eq!(reply.0, 504, "{reply:?}");
            worker.retire(true).await;
            fs::remove_file(&lose).unwrap();
            assert_eq!(progress_rows(&db.open()), update.rows);
            check(&[&insert.now, &update.now], STORES.len());
        } else {
            progress::reconcile(&worker, &update.body, &["fx-b", "fx-c"]).await;
            check(&[&insert.now, &update.now], STORES.len());
            playback.resume(router, auth).await;
            assert_eq!(progress_rows(&db.open()), update.rows);
            check(&[&insert.now, &update.now], STORES.len());
            fs::write(&clock, &replacement.now).unwrap();
            assert_eq!(
                send(router, Some(&token), &replacement.raw).await,
                (200, replacement.body.clone())
            );
            assert_eq!(progress_rows(&db.open()), replacement.rows);
            progress::reconcile(&worker, &replacement.body, &["fx-b", "fx-c"]).await;
            fs::write(&clock, &reset.now).unwrap();
            let admin = auth.issue("fixture-user-1", &[Scope::Admin]);
            assert_eq!(
                send(router, Some(&admin), &reset.raw).await,
                (200, reset.body.clone())
            );
            progress::reconcile(&worker, &reset.body, &["fx-b", "fx-c"]).await;
            check(
                &[&insert.now, &update.now, &replacement.now, &reset.now],
                STORES.len(),
            );
            worker.retire(false).await;
            assert_eq!(progress_rows(&db.open()), reset.rows);
        }
        playback.python_readback(generation);
    }
}

struct Generation {
    router: Loopback,
    auth: CoreAuth,
    host: Host,
    child: tokio::process::Child,
    listener: tokio::task::JoinHandle<()>,
    table: LeaseTable,
    manifest: Arc<Manifest>,
    root: PathBuf,
    generation: u64,
}

impl Generation {
    async fn start(root: &Path, generation: u64) -> Self {
        Self::activate(root, generation)
            .await
            .expect("Unix worker activation")
    }

    async fn activate(root: &Path, generation: u64) -> Option<Self> {
        Self::with_profile(root, generation, ErrorProfile::Legacy).await
    }

    async fn with_profile(root: &Path, generation: u64, profile: ErrorProfile) -> Option<Self> {
        Self::with_epoch(root, generation, generation, profile).await
    }

    async fn with_epoch(
        root: &Path,
        generation: u64,
        epoch: u64,
        profile: ErrorProfile,
    ) -> Option<Self> {
        Self::on_port(root, generation, epoch, profile, 0).await
    }

    async fn on_port(
        root: &Path,
        generation: u64,
        epoch: u64,
        profile: ErrorProfile,
        port: u16,
    ) -> Option<Self> {
        let name = capability(root);
        let (doc, verifier) = signed_as(true, name);
        let start = if generation == 1 {
            StorageStart::Provision
        } else {
            StorageStart::Retired
        };
        let table = LeaseTable::new();
        let mut config = process_config(name, !root.join(tickets::HTTPS).exists());
        config.connect_timeout = LIMIT;
        config.stream_window = 2;
        config.leases = Arc::new(DurableStorageLeases::new(
            table.clone(),
            evidence(root),
            start,
        ));
        let host = Host::new(config, verifier, Arc::new(NoCoreService));
        host.reserve_generations(generation - 1);
        let listener = host
            .serve_unix(root.join(format!("{generation}.sock")))
            .unwrap();
        let ticket = host.admit(&doc).unwrap();
        assert_eq!(ticket.generation, generation);
        let mut child = Self::launch(root, &host, &ticket).spawn().unwrap();
        if host.activate(&ticket).await.is_err() {
            assert_eq!(host.active_generation(name), None);
            assert!(timeout(LIMIT, child.wait())
                .await
                .unwrap()
                .unwrap()
                .success());
            for (_, name, _) in STORES {
                assert!(table
                    .holders(&ResourceKey::new(LeaseKind::Storage, name))
                    .is_empty());
            }
            reject_stale(root, &doc.manifest);
            listener.abort();
            return None;
        }
        assert_eq!(host.negotiated_minor(name, generation), Some(6));
        let keys = STORES.map(|(_, name, _)| ResourceKey::new(LeaseKind::Storage, name));
        for key in &keys {
            assert_eq!(table.epoch(key), epoch);
        }
        let (router, auth) = controller(
            host.clone(),
            ticket.manifest.clone(),
            root,
            Implementation::RustProcess,
            profile,
        );
        let router = Loopback::bind(hls::ticket::edge(root, router), port).await;
        if generation == 2 {
            reject_stale(root, &doc.manifest);
        }
        Some(Self {
            router,
            auth,
            host,
            child,
            listener,
            table,
            manifest: ticket.manifest.clone(),
            root: root.into(),
            generation,
        })
    }

    fn launch(root: &Path, host: &Host, ticket: &ozma_capability::host::Ticket) -> Command {
        // Keep the parent and worker on the same binary across concurrent rebuilds.
        let mut launch = Command::new("/proc/self/exe");
        launch
            .args([
                "--ignored",
                "--exact",
                "shadow::sqlite::progress_write_test::dispatch::unix::worker",
                "--nocapture",
            ])
            .current_dir(root)
            .stdout(std::process::Stdio::null())
            .env_clear()
            .envs(host.launch_environment(ticket))
            .env("PROGRESS_GENERATION", ticket.generation.to_string())
            .kill_on_drop(true);
        if ownership::confined::enabled(root) {
            ownership::confined::configure(&mut launch, root, true);
        }
        launch
    }

    async fn retire(&mut self, lost: bool) {
        if !lost {
            self.host.unload(&self.manifest.id).await.unwrap();
        }
        let status = timeout(LIMIT, self.child.wait()).await.unwrap().unwrap();
        if lost {
            assert_eq!(status.code(), Some(LOST));
            self.host
                .fence_generation(&self.manifest.id, self.generation);
        } else {
            assert!(status.success());
        }
        for (_, name, _) in STORES {
            assert!(self
                .table
                .holders(&ResourceKey::new(LeaseKind::Storage, name))
                .is_empty());
        }
        reject_stale(&self.root, &self.manifest);
        self.listener.abort();
    }
}
