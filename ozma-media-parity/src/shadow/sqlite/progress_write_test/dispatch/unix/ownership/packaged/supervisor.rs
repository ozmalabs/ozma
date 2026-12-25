// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! A trusted local supervisor observes direct children. Only the test driver
//! injects faults; it never sends a restart or admission command.
use super::*;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use tokio::sync::{mpsc, oneshot};
mod budget;

const BUDGET: usize = 2;

enum Owner {
    Python(
        Box<tokio::process::Child>,
        BufReader<tokio::process::ChildStderr>,
    ),
    Rust(Box<Generation>),
}

#[derive(Debug, PartialEq)]
enum Stop {
    Unproven,
    Exhausted,
}

enum Event {
    Ready(OwnedFd),
    // Test-only observation point after reap and admission closure. The
    // observer can withhold evidence but cannot choose the next owner.
    Closed(oneshot::Sender<()>),
}

async fn launch(root: &Path, addr: SocketAddr, attempt: usize) -> Owner {
    assert_eq!(
        tokio::net::TcpStream::connect(addr)
            .await
            .unwrap_err()
            .kind(),
        std::io::ErrorKind::ConnectionRefused
    );
    if attempt == 1 {
        // Python has exited between requests. Prepare sidecars under the
        // same exclusion lock, and release the connection before activation.
        {
            let _lock = acquire(root).unwrap();
            confined::persistent_wal(&root.join("index/native.sqlite"));
        }
        let w = Generation::on_port(root, 1, 1, ErrorProfile::A4, addr.port())
            .await
            .unwrap();
        simultaneous::intact(root, 1, 1, false);
        return Owner::Rust(Box::new(w));
    }
    if attempt > 0 {
        simultaneous::intact(root, 1, 1, true);
    }
    let mut child = service(root).stderr(Stdio::piped()).spawn().unwrap();
    let mut logs = BufReader::new(child.stderr.take().unwrap());
    let mut line = String::new();
    loop {
        line.clear();
        assert_ne!(logs.read_line(&mut line).await.unwrap(), 0);
        if line.contains(&format!("Uvicorn running on http://{addr} ")) {
            break;
        }
    }
    Owner::Python(Box::new(child), logs)
}

async fn retire(root: &Path, owner: &mut Owner) -> Result<(), Stop> {
    let lock = File::open(root).unwrap();
    lock.try_lock().map_err(|_| Stop::Unproven)?;
    if let Owner::Rust(w) = owner {
        w.host.fence_generation(&w.manifest.id, 1);
        w.listener.abort();
        w.router.close().await;
        assert_eq!(
            w.router
                .progress_posts
                .load(std::sync::atomic::Ordering::SeqCst),
            1
        );
        // Retired slots retain their epochs. Only their holders must be gone.
        if STORES.iter().any(|(_, name, _)| {
            !w.table
                .holders(&ResourceKey::new(LeaseKind::Storage, *name))
                .is_empty()
        }) || !control(root).join("storage-leases.json").is_file()
        {
            return Err(Stop::Unproven);
        }
        simultaneous::intact(root, 1, 1, true);
        reject_stale(root, &w.manifest);
    }
    Ok(())
}

async fn supervise(
    root: &Path,
    addr: SocketAddr,
    front: &mut http::Front,
    events: mpsc::Sender<Event>,
) -> Stop {
    let supervisor = File::open(control(root)).unwrap();
    supervisor.try_lock().unwrap();
    for attempt in 0..=BUDGET {
        let mut owner = timeout(Duration::from_secs(25), launch(root, addr, attempt))
            .await
            .unwrap();
        locked(root).await;
        let child = match &mut owner {
            Owner::Python(child, _logs) => child.as_mut(),
            Owner::Rust(w) => &mut w.child,
        };
        assert!(child.try_wait().unwrap().is_none());
        assert_eq!(front.control("open").await, true);
        // SAFETY: this direct child has not been reaped. Pin its identity
        // before exposing the fault-injection handle to the driver.
        let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, child.id().unwrap(), 0) };
        assert!(fd >= 0);
        // SAFETY: pidfd_open returned a fresh owned descriptor.
        let fd = unsafe { OwnedFd::from_raw_fd(fd as i32) };
        events.send(Event::Ready(fd)).await.unwrap();
        let exit = child.wait().await.unwrap();
        // First action on observed exit: deny new requests. Finish any
        // already-admitted response before fencing or rebinding the edge.
        let active = front.control("drain").await;
        assert_eq!(front.control("idle").await, 0);
        if attempt == 1 {
            assert_eq!(exit.code(), Some(LOST));
            assert!(active == 0 || active == 1);
            simultaneous::intact(root, 1, 1, false);
        } else {
            assert_eq!(exit.signal(), Some(libc::SIGKILL));
            assert_eq!(active, 0);
        }
        let (resume, observed) = oneshot::channel();
        events.send(Event::Closed(resume)).await.unwrap();
        timeout(LIMIT, observed).await.unwrap().unwrap();
        if let Err(stop) = retire(root, &mut owner).await {
            assert_eq!(front.control("seal").await, true);
            return stop;
        }
        drop(owner);
    }
    assert_eq!(front.control("seal").await, true);
    Stop::Exhausted
}

async fn ready(events: &mut mpsc::Receiver<Event>) -> OwnedFd {
    let Some(Event::Ready(fd)) = events.recv().await else {
        panic!("owner unavailable")
    };
    fd
}

async fn closed(
    events: &mut mpsc::Receiver<Event>,
    addr: SocketAddr,
    state: &Value,
) -> oneshot::Sender<()> {
    let Some(Event::Closed(ack)) = events.recv().await else {
        panic!("expected admission closure")
    };
    timeout(
        Duration::from_secs(2),
        proxy::refuse_write(addr, state, true),
    )
    .await
    .unwrap();
    ack
}

fn crash(fd: OwnedFd) {
    // SAFETY: signal only the pinned child, without a siginfo payload.
    let rc = unsafe {
        libc::syscall(
            libc::SYS_pidfd_send_signal,
            fd.as_raw_fd(),
            libc::SIGKILL,
            std::ptr::null::<libc::siginfo_t>(),
            0,
        )
    };
    assert_eq!(rc, 0);
}

async fn run(fixture: &Fixture, unproven: bool) {
    let update = fixture
        .cases
        .iter()
        .find(|case| case.name == "session at threshold")
        .unwrap();
    let (scratch, _trace) = workspace(fixture);
    let root = &scratch.0.canonicalize().unwrap();
    fs::write(
        root.join("private/owner"),
        if unproven { "unproven" } else { "supervised" },
    )
    .unwrap();
    fs::write(root.join("clock"), &update.now).unwrap();
    fs::write(root.join("dispatches"), []).unwrap();
    let mut session = Session::start(root, Transport::Http).await;
    let mut front = session.http.take().unwrap();
    let addr = front.addr;
    let (tx, mut events) = mpsc::channel(1);
    let monitor = supervise(root, session.addr, &mut front, tx);
    let driver = async {
        let first = ready(&mut events).await;
        let state = session.request(json!({"turn":"first"})).await;
        crash(first);
        closed(&mut events, addr, &state).await.send(()).unwrap();
        ready(&mut events).await;
        session
            .request(json!({"turn":"worker", "expected":state["seed"]}))
            .await;
        session.request(json!({"turn":"paused"})).await;
        fs::write(root.join("lose-response"), []).unwrap();
        let response = session
            .request(
                json!({"turn":"progress", "raw":update.raw, "expected":update.body["progress"]}),
            )
            .await;
        assert_eq!(response["status"], 504);
        let ack = closed(&mut events, addr, &state).await;
        assert_eq!(fs::read(root.join("dispatches")).unwrap(), b"post\n");
        if unproven {
            fs::rename(
                control(root).join("storage-leases.json"),
                control(root).join("withheld"),
            )
            .unwrap();
        }
        ack.send(()).unwrap();
        if !unproven {
            let last = ready(&mut events).await;
            simultaneous::intact(root, 1, 1, true);
            session.request(json!({"turn":"last"})).await;
            crash(last);
            closed(&mut events, addr, &state).await.send(()).unwrap();
        }
        assert!(events.recv().await.is_none());
        state
    };
    let (stop, state) = tokio::join!(monitor, driver);
    assert_eq!(
        stop,
        if unproven {
            Stop::Unproven
        } else {
            Stop::Exhausted
        }
    );
    session.closed().await;
    assert_eq!(front.control("open").await, false);
    if unproven {
        assert!(!control(root).join("storage-leases.json").exists());
        competing::refused(root, "missing", 2).await;
    }
    let unchanged = confined::Files::new(competing::data_files(root));
    for _ in 0..2 {
        timeout(
            Duration::from_secs(3),
            session.request(json!({"turn":"gap"})),
        )
        .await
        .unwrap();
    }
    unchanged.check();
    let summary = session.request(json!({"turn":"summary"})).await;
    assert!(session.child.wait().await.unwrap().success());
    front
        .verify(summary, json!([899, 900]), if unproven { 6 } else { 7 })
        .await;
    assert_eq!(fs::read(root.join("dispatches")).unwrap(), b"post\n");
    client(root, "audit", &state).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn packaged_python_http_automatic_supervisor() {
    let fixture = capture_fixture();
    for unproven in [false, true] {
        timeout(Duration::from_secs(100), run(&fixture, unproven))
            .await
            .unwrap();
    }
}
