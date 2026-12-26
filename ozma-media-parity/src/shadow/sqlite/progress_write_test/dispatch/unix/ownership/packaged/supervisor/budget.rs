// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Each process owns one reservation, backend lifetime and retirement.
use super::*;
mod orphan;
use std::{
    io,
    os::unix::fs::{MetadataExt, OpenOptionsExt},
};
use tokio::{
    io::AsyncReadExt,
    net::{UnixListener, UnixStream},
    process::Child,
};

const HELPER: &str = "shadow::sqlite::progress_write_test::dispatch::unix::ownership::packaged::supervisor::budget::claim_process";
const LIMIT_RECORDS: usize = 2 * (BUDGET + 1);

struct Ledger {
    dir: PathBuf,
    lock: File,
    identity: String,
}

fn create(path: &Path, data: &str) -> io::Result<()> {
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)?;
    file.write_all(data.as_bytes())?;
    file.sync_all()
}

impl Ledger {
    fn lock(root: &Path) -> io::Result<Self> {
        let dir = control(root);
        let lock = File::open(&dir)?;
        lock.try_lock().map_err(io::Error::from)?;
        let meta = lock.metadata()?;
        let identity = format!("v1:{}:{}:{BUDGET}", meta.dev(), meta.ino());
        Ok(Self {
            dir,
            lock,
            identity,
        })
    }

    // Provisioning is only available to the driver on a brand-new root.
    fn provision(root: &Path) {
        let ledger = Self::lock(root).unwrap();
        create(&ledger.dir.join("budget"), &ledger.record(0)).unwrap();
        ledger.lock.sync_all().unwrap();
        // Parallel test launches can inherit the open file description until
        // exec. End provisioning explicitly before the first nonblocking claim.
        ledger.lock.unlock().unwrap();
    }

    fn record(&self, n: usize) -> String {
        format!("{}:{n}\n", self.identity)
    }

    fn read(&self, name: &str) -> io::Result<String> {
        let path = self.dir.join(name);
        let meta = path.symlink_metadata()?;
        if !meta.is_file() || meta.nlink() != 1 || meta.mode() & 0o077 != 0 || meta.len() > 128 {
            return Err(io::ErrorKind::InvalidData.into());
        }
        fs::read_to_string(path)
    }

    // Every odd record consumes a launch. An even record proves that its
    // supervisor completed retirement. Never infer retirement from lock release.
    fn count(&self) -> io::Result<usize> {
        let head = self.read("budget")?;
        let n = (0..=LIMIT_RECORDS)
            .find(|&n| head == self.record(n))
            .ok_or(io::ErrorKind::InvalidData)?;
        let mut records = 0;
        for entry in fs::read_dir(&self.dir)? {
            let name = entry?.file_name();
            if name.as_encoded_bytes().starts_with(b"budget.") {
                records += 1;
            }
        }
        if records != n {
            return Err(io::ErrorKind::InvalidData.into());
        }
        for i in 1..=n {
            if self.read(&format!("budget.{i}"))? != self.record(i) {
                return Err(io::ErrorKind::InvalidData.into());
            }
        }
        Ok(n)
    }

    fn publish(&self, next: usize, between: impl FnOnce()) -> io::Result<()> {
        if next > LIMIT_RECORDS || self.count()? + 1 != next {
            return Err(io::ErrorKind::InvalidData.into());
        }
        let data = self.record(next);
        create(&self.dir.join(format!("budget.{next}")), &data)?;
        self.lock.sync_all()?;
        between();
        let temp = self.dir.join("budget.tmp");
        create(&temp, &data)?;
        fs::rename(temp, self.dir.join("budget"))?;
        self.lock.sync_all()?;
        if self.count()? != next {
            return Err(io::ErrorKind::InvalidData.into());
        }
        Ok(())
    }
}

async fn byte(channel: &mut UnixStream) -> u8 {
    timeout(LIMIT, channel.read_u8()).await.unwrap().unwrap()
}

#[tokio::test]
#[ignore = "private durable supervisor subprocess"]
async fn claim_process() {
    let root = env::current_dir().unwrap();
    assert!(root
        .file_name()
        .unwrap()
        .as_encoded_bytes()
        .starts_with(b"ozma-post-"));
    assert_eq!(root.metadata().unwrap().mode() & 0o077, 0);
    let port: u16 = env::var("BUDGET_BACKEND").unwrap().parse().unwrap();
    let mut ch = UnixStream::connect(root.join("private/claim.sock"))
        .await
        .unwrap();
    let action = byte(&mut ch).await;
    let ledger = match Ledger::lock(&root) {
        Ok(l) => l,
        Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
            ch.write_all(b"B").await.unwrap();
            return;
        }
        Err(e) => panic!("{e}"),
    };
    let n = match ledger.count() {
        Ok(LIMIT_RECORDS) => {
            ch.write_all(b"E").await.unwrap();
            return;
        }
        Ok(n) if n % 2 == 0 => n,
        _ => {
            ch.write_all(b"X").await.unwrap();
            return;
        }
    };
    let attempt = n / 2;
    if attempt == 2 {
        simultaneous::intact(&root, 1, 1, true);
    }
    let owner_lock = File::open(&root).unwrap();
    owner_lock.try_lock().unwrap();
    ledger
        .publish(n + 1, || {
            if action == b'P' {
                assert_eq!(ch.try_write(b"P").unwrap(), 1);
                loop {
                    std::thread::park();
                }
            }
        })
        .unwrap();
    ch.write_u8(attempt as u8).await.unwrap();
    assert_eq!(byte(&mut ch).await, b'L');
    drop(owner_lock);
    if action == b'O' {
        assert_eq!(attempt, 0);
        orphan::launch_python(&root, port, &mut ch).await;
        unreachable!();
    }
    let mut owner = launch(
        &root,
        SocketAddr::from((Ipv4Addr::LOCALHOST, port)),
        attempt,
    )
    .await;
    locked(&root).await;
    ch.write_all(b"A").await.unwrap();
    match &mut owner {
        Owner::Python(child, _) => {
            assert_eq!(byte(&mut ch).await, b'K');
            child.start_kill().unwrap();
            assert_eq!(child.wait().await.unwrap().signal(), Some(libc::SIGKILL));
        }
        Owner::Rust(w) => assert_eq!(w.child.wait().await.unwrap().code(), Some(LOST)),
    }
    ch.write_all(b"D").await.unwrap();
    assert_eq!(byte(&mut ch).await, b'F');
    retire(&root, &mut owner).await.unwrap();
    drop(owner);
    ledger.publish(n + 2, || {}).unwrap();
    ch.write_all(b"R").await.unwrap();
}

struct Claim {
    child: Child,
    ch: UnixStream,
}

impl Claim {
    async fn start(root: &Path, addr: SocketAddr, listener: &UnixListener) -> Self {
        let child = Command::new("/proc/self/exe")
            .current_dir(root)
            .env_clear()
            .env("PATH", env::var_os("PATH").unwrap())
            .env("BUDGET_BACKEND", addr.port().to_string())
            .args(["--ignored", "--exact", HELPER, "--nocapture"])
            .stdout(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let (ch, _) = timeout(LIMIT, listener.accept()).await.unwrap().unwrap();
        assert_eq!(
            ch.peer_cred().unwrap().pid().unwrap() as u32,
            child.id().unwrap()
        );
        Self { child, ch }
    }

    async fn end(mut self) {
        assert!(timeout(LIMIT, self.child.wait())
            .await
            .unwrap()
            .unwrap()
            .success());
    }
}

async fn denied(root: &Path, addr: SocketAddr, listener: &UnixListener, expected: u8) {
    let files = || {
        let mut paths: Vec<_> = fs::read_dir(control(root))
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .filter(|p| {
                p.file_name()
                    .unwrap()
                    .as_encoded_bytes()
                    .starts_with(b"budget")
            })
            .collect();
        paths.sort();
        paths
    };
    let before = files();
    let unchanged = confined::Files::new(before.clone());
    let mut rival = Claim::start(root, addr, listener).await;
    rival.ch.write_all(b"G").await.unwrap();
    assert_eq!(byte(&mut rival.ch).await, expected);
    rival.end().await;
    assert_eq!(files(), before);
    unchanged.check();
}

async fn race(root: &Path, addr: SocketAddr, listener: &UnixListener) -> Claim {
    let mut a = Claim::start(root, addr, listener).await;
    let mut b = Claim::start(root, addr, listener).await;
    let (x, y) = tokio::join!(a.ch.write_all(b"G"), b.ch.write_all(b"G"));
    x.unwrap();
    y.unwrap();
    match tokio::join!(byte(&mut a.ch), byte(&mut b.ch)) {
        (2, b'B') => {
            b.end().await;
            a
        }
        (b'B', 2) => {
            a.end().await;
            b
        }
        _ => panic!("expected one final reservation"),
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Case {
    Race,
    Partial,
    Reserved,
    Orphan(&'static str),
}

async fn run_case(fixture: &Fixture, case: Case) {
    let update = fixture
        .cases
        .iter()
        .find(|c| c.name == "session at threshold")
        .unwrap();
    let (scratch, _trace) = workspace(fixture);
    let orphan = matches!(case, Case::Orphan(_));
    let inflight = orphan && case != Case::Orphan("python");
    let unresolved = matches!(case, Case::Orphan("missing" | "stall-missing"));
    let root = &scratch.0.canonicalize().unwrap();
    fs::write(
        root.join("private/owner"),
        if case == Case::Race || orphan {
            "supervised"
        } else {
            "unproven"
        },
    )
    .unwrap();
    fs::write(root.join("clock"), &update.now).unwrap();
    fs::write(root.join("dispatches"), []).unwrap();
    if let Case::Orphan(point) = case {
        create(&control(root).join("orphan"), point).unwrap();
    }
    let mut session = Session::start(root, Transport::Http).await;
    let addr = session.addr;
    let mut front = session.http.take().unwrap();
    let listener = UnixListener::bind(control(root).join("claim.sock")).unwrap();
    denied(root, addr, &listener, b'X').await;
    Ledger::provision(root);
    let mut state = Value::Null;
    for attempt in 0..=BUDGET {
        session.closed().await;
        if orphan && attempt == 0 {
            let (observed, retired) =
                orphan::recover(root, &listener, &mut session, &mut front).await;
            state = observed;
            assert_eq!(retired, !unresolved);
            if !retired {
                break;
            }
            continue;
        }
        let mut claim = if attempt == 2 && case == Case::Race {
            race(root, addr, &listener).await
        } else {
            let mut claim = Claim::start(root, addr, &listener).await;
            let partial = attempt == 2 && case == Case::Partial;
            claim
                .ch
                .write_u8(if partial { b'P' } else { b'G' })
                .await
                .unwrap();
            assert_eq!(
                byte(&mut claim.ch).await,
                if partial { b'P' } else { attempt as u8 }
            );
            claim
        };
        assert!(matches!(Ledger::lock(root), Err(e) if e.kind() == io::ErrorKind::WouldBlock));
        if attempt == 2 && matches!(case, Case::Partial | Case::Reserved) {
            claim.child.start_kill().unwrap();
            assert_eq!(
                claim.child.wait().await.unwrap().signal(),
                Some(libc::SIGKILL)
            );
            let ledger = Ledger::lock(root).unwrap();
            if case == Case::Partial {
                assert!(ledger.count().is_err());
                assert_eq!(ledger.read("budget").unwrap(), ledger.record(4));
            } else {
                assert_eq!(ledger.count().unwrap(), 5);
            }
            assert_eq!(ledger.read("budget.5").unwrap(), ledger.record(5));
            break;
        }
        claim.ch.write_all(b"L").await.unwrap();
        assert_eq!(byte(&mut claim.ch).await, b'A');
        denied(root, addr, &listener, b'B').await;
        if orphan && attempt == 1 {
            assert_eq!(front.control("open").await, false);
            assert_eq!(front.control("confirmed").await, true);
        }
        assert_eq!(front.control("open").await, true);
        match attempt {
            0 => state = session.request(json!({"turn":"first"})).await,
            1 => {
                session
                    .request(json!({"turn":"worker", "expected":state["expected"]}))
                    .await;
                session.request(json!({"turn":"paused"})).await;
                fs::write(root.join("lose-response"), []).unwrap();
                let reply = session.request(json!({"turn":"progress", "raw":update.raw, "expected":update.body["progress"]})).await;
                assert_eq!(reply["status"], 504);
            }
            2 => {
                session.request(json!({"turn":"last"})).await;
            }
            _ => unreachable!(),
        }
        if attempt != 1 {
            claim.ch.write_all(b"K").await.unwrap();
        }
        assert_eq!(byte(&mut claim.ch).await, b'D');
        front.control("drain").await;
        assert_eq!(front.control("idle").await, 0);
        denied(root, addr, &listener, b'B').await;
        claim.ch.write_all(b"F").await.unwrap();
        assert_eq!(byte(&mut claim.ch).await, b'R');
        claim.end().await;
        assert_eq!(
            Ledger::lock(root).unwrap().count().unwrap(),
            2 * (attempt + 1)
        );
    }
    session.closed().await;
    if unresolved {
        assert_eq!(Ledger::lock(root).unwrap().count().unwrap(), 1);
        assert!(!control(root).join("storage-leases.json").exists());
    } else {
        simultaneous::intact(root, 1, 1, true);
    }
    let unchanged = confined::Files::new(competing::data_files(root));
    let expected = if case == Case::Race || (orphan && !unresolved) {
        b'E'
    } else {
        b'X'
    };
    for _ in 0..2 {
        denied(root, addr, &listener, expected).await;
        timeout(
            Duration::from_secs(3),
            session.request(json!({"turn":"gap"})),
        )
        .await
        .unwrap();
    }
    if case == Case::Race {
        // Withhold the counter, then substitute a well-formed older head.
        // Neither can authorize the last launch a second time.
        let dir = control(root);
        let head = dir.join("budget");
        fs::rename(&head, dir.join("withheld-head")).unwrap();
        denied(root, addr, &listener, b'X').await;
        assert!(!head.exists());
        fs::copy(dir.join("budget.4"), &head).unwrap();
        denied(root, addr, &listener, b'X').await;
        fs::rename(dir.join("withheld-head"), &head).unwrap();
        fs::rename(dir.join("budget.3"), dir.join("missing-record")).unwrap();
        denied(root, addr, &listener, b'X').await;
        fs::rename(dir.join("missing-record"), dir.join("budget.3")).unwrap();
        denied(root, addr, &listener, b'E').await;
    }
    unchanged.check();
    assert_eq!(front.control("seal").await, true);
    assert_eq!(front.control("open").await, false);
    let summary = session.request(json!({"turn":"summary"})).await;
    assert!(session.child.wait().await.unwrap().success());
    let mut writes = vec![899];
    if inflight {
        writes.push(875);
        assert_eq!(
            fs::read(control(root).join("python-attempts")).unwrap(),
            b"899\n875\n"
        );
    }
    if !unresolved {
        writes.push(900);
    }
    let refusals = if matches!(case, Case::Orphan(point) if point.starts_with("stall-")) {
        9
    } else if inflight {
        8
    } else if orphan {
        6
    } else {
        4
    };
    front.verify(summary, json!(writes), refusals).await;
    assert_eq!(
        fs::read(root.join("dispatches")).unwrap(),
        b"post\n".repeat(usize::from(!unresolved))
    );
    client(root, "audit", &state).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn packaged_python_durable_restart_budget() {
    let fixture = capture_fixture();
    for case in [Case::Race, Case::Partial, Case::Reserved] {
        timeout(Duration::from_secs(100), run_case(&fixture, case))
            .await
            .unwrap();
    }
}
