// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Two independent Host processes rendezvous inside grant, after signed admission
//! and worker hello. Only the supervised case may register a writer.
use super::*;
pub(super) mod death;
use ozma_capability::{
    host::HostError,
    leases::{Holder, StorageMarker, EPOCH_FILE, MARKER_FILE},
};
use std::{
    io::Write,
    os::unix::{fs::MetadataExt, net::UnixStream},
    sync::{Mutex, OnceLock},
};
use tokio::{
    io::AsyncReadExt,
    net::{UnixListener, UnixStream as Channel},
    process::Child,
};

const CHILD: &str =
    "shadow::sqlite::progress_write_test::dispatch::unix::ownership::simultaneous::host_process";
const BUSY: &str = "fixture supervisor busy";
const STOP: &str = "diagnostic stopped before register";

struct Supervisor {
    leases: DurableStorageLeases,
    channel: Mutex<UnixStream>,
    lock: OnceLock<File>,
    diagnostic: bool,
    crash: Option<String>,
}

impl LeaseProvider for Supervisor {
    fn grant(&self, h: &LeaseHolder<'_>, overlap: bool) -> Result<Vec<LeaseGrant>, FaultError> {
        assert_eq!(h.minor, 6);
        assert!(!overlap);
        let mut gate = self.channel.lock().unwrap();
        gate.write_all(b"R").unwrap();
        expect(&mut gate, b'G');
        if self.diagnostic {
            // Deliberately omit the external manager lock on a separate root.
            // Freeze both outcomes before Host cleanup can change the evidence.
            let result = self.leases.grant(h, false);
            if let Err(e) = &result {
                assert_eq!(e.fault, Fault::Conflict);
            }
            gate.write_all(if result.is_ok() { b"Y" } else { b"N" })
                .unwrap();
            expect(&mut gate, b'X');
            return Err(FaultError::new(Fault::Conflict, STOP));
        }
        let lock = File::open("private").unwrap();
        match lock.try_lock() {
            Ok(()) => self.lock.set(lock).unwrap(),
            Err(std::fs::TryLockError::WouldBlock) => {
                return Err(FaultError::new(Fault::Conflict, BUSY))
            }
            Err(e) => panic!("supervisor lock: {e}"),
        }
        if let Some(point) = &self.crash {
            death::arm(point, &gate);
            let grants = self.leases.grant(h, false).unwrap();
            assert_eq!(point, "published");
            assert_eq!(grants.len(), 4);
            gate.write_all(b"P").unwrap();
            expect(&mut gate, b'!');
            panic!("publication barrier released");
        }
        self.leases.grant(h, false)
    }
    fn before_serve(&self, h: &LeaseHolder<'_>) -> Result<(), FaultError> {
        assert!(self.lock.get().is_some());
        self.leases.before_serve(h)
    }
    fn finish(&self, id: &str, g: u64, answered: bool) -> Result<(), FaultError> {
        if self.lock.get().is_some() {
            self.leases.finish(id, g, answered)
        } else {
            Ok(())
        }
    }
    fn release(&self, id: &str, g: u64) {
        if self.lock.get().is_some() {
            self.leases.release(id, g);
        }
    }
}

fn expect(socket: &mut UnixStream, byte: u8) {
    let mut b = [0];
    socket.read_exact(&mut b).unwrap();
    assert_eq!(b, [byte]);
}

fn held(table: &LeaseTable, g: u64, epoch: u64) {
    assert_eq!(table.snapshot().len(), 4);
    for (_, name, _) in STORES {
        let key = ResourceKey::new(LeaseKind::Storage, name);
        assert_eq!(table.holders(&key), [Holder::new("probe", format!("g{g}"))]);
        assert_eq!(table.epoch(&key), epoch);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "private successor Host subprocess"]
async fn host_process() {
    let Ok(slot) = env::var("TEST_HOST_SLOT") else {
        return;
    };
    let g = match slot.as_str() {
        "2" => 2,
        "3" => 3,
        _ => panic!(),
    };
    let root = env::current_dir().unwrap();
    assert!(enabled(&root));
    let mut socket = UnixStream::connect(format!("private/{g}.gate")).unwrap();
    socket
        .set_read_timeout(Some(Duration::from_secs(45)))
        .unwrap();
    let diagnostic = env::var_os("TEST_DIAGNOSTIC").is_some();
    let crash = env::var("TEST_GRANT_CRASH").ok();
    let table = LeaseTable::new();
    let provider = Arc::new(Supervisor {
        leases: DurableStorageLeases::new(table.clone(), evidence(&root), StorageStart::Retired),
        channel: Mutex::new(socket.try_clone().unwrap()),
        lock: OnceLock::new(),
        diagnostic,
        crash: crash.clone(),
    });
    let (doc, verifier) = signed_as(true, "probe");
    let mut config = process_config("probe", true);
    config.connect_timeout = LIMIT;
    config.leases = provider.clone();
    let host = Host::new(config, verifier, Arc::new(NoCoreService));
    host.reserve_generations(g - 1);
    let listener = host.serve_unix(root.join(format!("host{g}.sock"))).unwrap();
    let ticket = host.admit(&doc).unwrap();
    assert_eq!(ticket.generation, g);
    let mut launch = Generation::launch(&root, &host, &ticket);
    launch.env("TEST_COMPETING_HOST", "1");
    if crash.is_some() {
        launch.env("TEST_ORPHAN_GATE", "1");
    }
    let mut child = launch.spawn().unwrap();
    if crash.is_some() {
        let pid = child.id().unwrap();
        death::WORKER.set(pid as i32).unwrap();
        socket.write_all(&pid.to_be_bytes()).unwrap();
    }
    match host.activate(&ticket).await {
        Err(HostError::Fault(e)) => {
            assert_eq!(e.fault, Fault::Conflict);
            assert_eq!(e.detail, if diagnostic { STOP } else { BUSY });
            assert!(child.wait().await.unwrap().success());
            assert!(!host.handle_valid(&ticket.launch_handle));
            assert!(host.active_generation("probe").is_none());
            assert!(provider.lock.get().is_none());
            if !diagnostic {
                assert!(table.snapshot().is_empty());
            }
            listener.abort();
            socket.write_all(b"L").unwrap();
            if !diagnostic {
                // Retry stale cleanup only once the winner is actively serving.
                expect(&mut socket, b'F');
                host.fence_generation("probe", g);
                assert!(table.snapshot().is_empty());
                socket.write_all(b"C").unwrap();
            }
        }
        Ok(_) => {
            assert!(!diagnostic);
            held(&table, g, 2);
            assert_eq!(host.active_generation("probe"), Some(g));
            let (router, auth) = controller(
                host.clone(),
                ticket.manifest.clone(),
                &root,
                Implementation::RustProcess,
                ErrorProfile::A4,
            );
            let router = Loopback::start(router).await;
            let mut w = Generation {
                router,
                auth,
                host,
                child,
                listener,
                table,
                manifest: ticket.manifest,
                root,
                generation: g,
            };
            socket.write_all(b"W").unwrap();
            let mut line = String::new();
            std::io::BufRead::read_line(
                &mut std::io::BufReader::new(socket.try_clone().unwrap()),
                &mut line,
            )
            .unwrap();
            let state: Value = serde_json::from_str(&line).unwrap();
            competing::resume(&w, &state).await;
            held(&w.table, g, 2);
            socket.write_all(b"S").unwrap();
            expect(&mut socket, b'T');
            w.retire(false).await;
            assert!(!w.host.handle_valid(&ticket.launch_handle));
            assert!(w.host.active_generation("probe").is_none());
            socket.write_all(b"D").unwrap();
        }
        Err(_) => panic!("unexpected activation failure"),
    }
}

struct Peer {
    g: u64,
    child: Child,
    channel: Channel,
}
impl Peer {
    async fn start(root: &Path, g: u64, diagnostic: bool) -> Self {
        let gate = UnixListener::bind(root.join(format!("private/{g}.gate"))).unwrap();
        let mut cmd = Command::new("/proc/self/exe");
        cmd.current_dir(root)
            .env_clear()
            .env("TEST_HOST_SLOT", g.to_string())
            .args(["--ignored", "--exact", CHILD, "--nocapture"])
            .stdout(Stdio::null())
            .stdin(Stdio::null())
            .kill_on_drop(true);
        if diagnostic {
            cmd.env("TEST_DIAGNOSTIC", "1");
        }
        let child = cmd.spawn().unwrap();
        let (mut channel, _) = gate.accept().await.unwrap();
        assert_eq!(
            channel.peer_cred().unwrap().pid().unwrap() as u32,
            child.id().unwrap()
        );
        assert_eq!(channel.read_u8().await.unwrap(), b'R');
        Self { g, child, channel }
    }
    async fn reap(&mut self) {
        assert!(self.child.wait().await.unwrap().success());
    }
}

async fn race(root: &Path, diagnostic: bool) -> (Peer, Peer, u8, u8) {
    let (mut a, mut b) = tokio::join!(
        Peer::start(root, 2, diagnostic),
        Peer::start(root, 3, diagnostic)
    );
    assert_ne!(a.child.id(), b.child.id());
    intact(root, 1, 1, true);
    let (x, y) = tokio::join!(a.channel.write_all(b"G"), b.channel.write_all(b"G"));
    x.unwrap();
    y.unwrap();
    let (x, y) = tokio::join!(a.channel.read_u8(), b.channel.read_u8());
    (a, b, x.unwrap(), y.unwrap())
}

pub(super) fn intact(root: &Path, g: u64, epoch: u64, retired: bool) {
    competing::snapshot(root, g, retired);
    let doc: Value =
        serde_json::from_slice(&fs::read(control(root).join("storage-leases.json")).unwrap())
            .unwrap();
    assert_eq!(doc["capability"], "probe");
    for (id, name, dir) in STORES {
        let path = root.join(dir);
        let marker = StorageMarker::read(&path).unwrap();
        assert_eq!(marker.capability, "probe");
        assert_eq!(marker.resource, id);
        assert_eq!(marker.holder, format!("g{g}"));
        assert_eq!(marker.epoch, epoch);
        assert_eq!(StorageMarker::read_epoch(&path).unwrap(), epoch);
        let entry = doc["entries"]
            .as_array()
            .unwrap()
            .iter()
            .find(|e| e["request"]["id"] == id)
            .unwrap();
        assert_eq!(entry["key_name"], name);
        assert_eq!(entry["directory"], path.to_str().unwrap());
        let meta = path.metadata().unwrap();
        assert_eq!(entry["device"], meta.dev());
        assert_eq!(entry["inode"], meta.ino());
        assert_eq!(entry["marker"], json!(marker));
        for f in [EPOCH_FILE, MARKER_FILE] {
            assert!(!path.join(format!("{f}.tmp")).exists());
        }
    }
    assert!(!control(root).join("storage-leases.json.tmp").exists());
}

pub(super) async fn successors(old: &Generation, state: &mut Value) {
    let root = &old.root;
    let (a, b, x, y) = race(root, false).await;
    let (mut winner, mut loser) = match (x, y) {
        (b'W', b'L') => (a, b),
        (b'L', b'W') => (b, a),
        _ => panic!("expected one writer"),
    };
    let supervisor = File::open(control(root)).unwrap();
    assert!(matches!(
        supervisor.try_lock(),
        Err(std::fs::TryLockError::WouldBlock)
    ));
    intact(root, winner.g, 2, false);
    let pins = confined::evidence_files(root);
    loser.channel.write_all(b"F").await.unwrap();
    assert_eq!(loser.channel.read_u8().await.unwrap(), b'C');
    loser.reap().await;
    pins.check();
    excluded(root).await;
    winner
        .channel
        .write_all(format!("{state}\n").as_bytes())
        .await
        .unwrap();
    assert_eq!(winner.channel.read_u8().await.unwrap(), b'S');
    pins.check();
    winner.channel.write_all(b"T").await.unwrap();
    assert_eq!(winner.channel.read_u8().await.unwrap(), b'D');
    winner.reap().await;
    supervisor.try_lock().unwrap();
    intact(root, winner.g, 2, true);
    let mut last = Generation::with_epoch(root, 4, 3, ErrorProfile::A4)
        .await
        .unwrap();
    held(&last.table, 4, 3);
    intact(root, 4, 3, false);
    let jwt = state["jwt"].as_str();
    let read = format!(
        "{READ}?session_id={}",
        state["lease"]["session_id"].as_str().unwrap()
    );
    let (status, observed) = send_to(&last.router, &read, jwt, "").await;
    assert_eq!(status, 200);
    assert_eq!(observed["sequence"], 3);
    assert_eq!(observed["position_ms"], 800);
    compatibility(&last, state).await;
    last.retire(false).await;
    intact(root, 4, 3, true);
    state["successor"] = json!(true);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn simultaneous_supervised_successors() {
    let fixture = capture_fixture();
    for phase in ["before", "after"] {
        timeout(
            Duration::from_secs(100),
            run(&fixture, phase, Mode::Simultaneous),
        )
        .await
        .unwrap();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "diagnostic: deliberately omits the required external state lock on disposable stores"]
async fn unsupervised_grant_diagnostic() {
    let fixture = capture_fixture();
    for _ in 0..12 {
        let (scratch, _) = workspace(&fixture);
        let root = scratch.0.canonicalize().unwrap();
        fs::write(root.join("private/owner"), "before").unwrap();
        let mut first = Generation::start(&root, 1).await;
        first.retire(false).await;
        let (mut a, mut b, x, y) = timeout(Duration::from_secs(30), race(&root, true))
            .await
            .unwrap();
        assert!(b"YN".contains(&x) && b"YN".contains(&y));
        let doc: Value = fs::read(control(&root).join("storage-leases.json"))
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or(Value::Null);
        let markers = STORES.map(|(_, _, d)| {
            StorageMarker::read(&root.join(d)).ok().map(|m| {
                (
                    m.holder,
                    m.epoch,
                    StorageMarker::read_epoch(&root.join(d)).ok(),
                )
            })
        });
        let winner = match (x, y) {
            (b'Y', b'N') => Some(2),
            (b'N', b'Y') => Some(3),
            _ => None,
        };
        let consistent = winner.is_some_and(|g| {
            doc["generation"] == g
                && doc["retired"] == false
                && markers
                    .iter()
                    .all(|m| m.as_ref() == Some(&(format!("g{g}"), 2, Some(2))))
        });
        eprintln!("unlocked grants: g2={}, g3={}, snapshot generation={}, retired={}, consistent={consistent}, markers={markers:?}",x==b'Y',y==b'Y',doc["generation"],doc["retired"]);
        for peer in [&mut a, &mut b] {
            peer.channel.write_all(b"X").await.unwrap();
            assert_eq!(peer.channel.read_u8().await.unwrap(), b'L');
            peer.reap().await;
        }
        assert!(
            consistent,
            "unserialized successor grants require reconciliation; disposable evidence discarded"
        );
        intact(&root, winner.unwrap(), 2, false);
    }
}
