// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! A surviving subreaper witnesses the original launch and manual shutdown.
use super::*;
use tokio::io::unix::AsyncFd;

pub(super) async fn launch_python(root: &Path, port: u16, ch: &mut UnixStream) {
    // Keep stderr usable after the supervisor's pipes disappear. The driver
    // checks Uvicorn's graceful shutdown acknowledgement after adoption.
    let log = fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(control(root).join("python.log"))
        .unwrap();
    let mut launch = if fs::read_to_string(control(root).join("orphan")).unwrap() == "python" {
        service(root)
    } else {
        command(root, "scripts/packaged_progress_barrier.py")
    };
    let child = launch.stderr(log).spawn().unwrap();
    ch.write_u32(child.id().unwrap()).await.unwrap();
    ch.write_u16(port).await.unwrap();
    // The parent pins this exact process before killing us.
    assert_eq!(byte(ch).await, b'!');
    drop(child);
    panic!("unexpected supervisor release");
}

struct Backend {
    pid: i32,
    fd: AsyncFd<OwnedFd>,
    reaped: bool,
}

impl Backend {
    fn pin(pid: i32, parent: u32) -> Self {
        assert!(pid > 1);
        // SAFETY: open a new process handle, never signal a numeric PID.
        let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, pid, 0) };
        assert!(fd >= 0);
        // SAFETY: the successful syscall returned a fresh owned descriptor.
        // AsyncFd exclusively owns this stable pidfd until it is dropped.
        let fd = unsafe { AsyncFd::register(OwnedFd::from_raw_fd(fd as i32)) }.unwrap();
        let backend = Self {
            pid,
            fd,
            reaped: false,
        };
        backend.check_parent(parent);
        backend
    }

    fn check_parent(&self, expected: u32) {
        let status = fs::read_to_string(format!("/proc/{}/status", self.pid)).unwrap();
        assert_eq!(
            status.lines().find_map(|line| line
                .strip_prefix("PPid:")
                .and_then(|s| s.trim().parse().ok())),
            Some(expected)
        );
        assert_eq!(self.signal(0), 0);
    }

    fn signal(&self, signal: i32) -> libc::c_long {
        // SAFETY: the pidfd stays live and no siginfo is supplied.
        unsafe {
            libc::syscall(
                libc::SYS_pidfd_send_signal,
                self.fd.as_raw_fd(),
                signal,
                std::ptr::null::<libc::siginfo_t>(),
                0,
            )
        }
    }

    fn wait(&mut self) -> i32 {
        let mut status = 0;
        // SAFETY: exact adopted PID, valid status pointer. No other job in
        // this isolated process waits on the orphan.
        let result = unsafe { libc::waitpid(self.pid, &mut status, 0) };
        assert_eq!(result, self.pid);
        self.reaped = true;
        status
    }
}

impl Drop for Backend {
    fn drop(&mut self) {
        if !self.reaped {
            self.signal(libc::SIGKILL);
            // SAFETY: best-effort cleanup of the exact child on test failure.
            unsafe { libc::waitpid(self.pid, std::ptr::null_mut(), 0) };
        }
    }
}

async fn staged(
    root: &Path,
    session: &mut Session,
    pid: i32,
    committed: bool,
    stall: bool,
) -> (UnixStream, String) {
    let listener = UnixListener::bind(control(root).join("python.sock")).unwrap();
    session.begin(json!({"turn":"save"})).await;
    let (mut gate, _) = timeout(LIMIT, listener.accept()).await.unwrap().unwrap();
    assert_eq!(gate.peer_cred().unwrap().pid(), Some(pid));
    let mut stamp = String::new();
    if stall {
        while stamp.len() < 64 {
            let b = byte(&mut gate).await;
            if b == b'\n' {
                break;
            }
            stamp.push(char::from(b));
        }
        chrono::DateTime::parse_from_rfc3339(&stamp).unwrap();
    }
    let mut signal = [0; 6];
    gate.read_exact(&mut signal).await.unwrap();
    assert_eq!(&signal, b"before");
    if committed {
        commit(&mut gate).await;
    }
    proxy::visible(root, true, committed);
    (gate, stamp)
}

async fn commit(gate: &mut UnixStream) {
    gate.write_all(b"C").await.unwrap();
    let mut signal = [0; 5];
    gate.read_exact(&mut signal).await.unwrap();
    assert_eq!(&signal, b"after");
}

async fn refused(front: &mut http::Front, state: &Value) {
    let before = front.control("snapshot").await;
    timeout(
        Duration::from_secs(2),
        proxy::refuse_write(front.addr, state, true),
    )
    .await
    .unwrap();
    let after = front.control("snapshot").await;
    assert_eq!(before["forwarded"], after["forwarded"]);
    assert_eq!(after["writes"], json!([899, 875]));
}

pub(super) async fn recover(
    root: &Path,
    listener: &UnixListener,
    session: &mut Session,
    front: &mut http::Front,
) -> (Value, bool) {
    let point = fs::read_to_string(control(root).join("orphan")).unwrap();
    let inflight = point != "python";
    let stall = point.starts_with("stall-");
    let committed = !point.ends_with("before");
    let addr = session.addr;
    let mut claim = Claim::start(root, addr, listener).await;
    let supervisor = claim.child.id().unwrap();
    claim.ch.write_all(b"O").await.unwrap();
    assert_eq!(byte(&mut claim.ch).await, 0);
    claim.ch.write_all(b"L").await.unwrap();
    let mut backend = Backend::pin(claim.ch.read_i32().await.unwrap(), supervisor);
    assert_eq!(claim.ch.read_u16().await.unwrap(), addr.port());
    let log = control(root).join("python.log");
    let ready = format!("Uvicorn running on http://{addr} ");
    timeout(LIMIT, async {
        while !fs::read_to_string(&log).unwrap().contains(&ready) {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    locked(root).await;
    assert_eq!(front.control("open").await, true);
    assert_eq!(front.control(&format!("watch {supervisor}")).await, true);
    let mut state = session.request(json!({"turn":"first"})).await;
    denied(root, addr, listener, b'B').await;
    let gate = if inflight {
        Some(staged(root, session, backend.pid, committed, stall).await)
    } else {
        None
    };
    let started = tokio::time::Instant::now();
    claim.child.start_kill().unwrap();
    assert_eq!(
        claim.child.wait().await.unwrap().signal(),
        Some(libc::SIGKILL)
    );
    // The frontend watches the supervisor pidfd independently. This command
    // only awaits notification; the driver never asks it to drain here.
    let notification = if inflight { "lost-active" } else { "lost" };
    assert_eq!(front.control(notification).await, usize::from(inflight));
    assert_eq!(front.control("open").await, false);
    backend.check_parent(std::process::id());
    if stall {
        let (gate, stamp) = gate.unwrap();
        refused(front, &state).await;
        assert_eq!(front.control("pending").await, 1);
        let reply = tokio::time::timeout_at(started + Duration::from_secs(3), session.reply())
            .await
            .unwrap();
        assert_eq!(reply, "uncertain");
        assert!(started.elapsed() >= Duration::from_secs(1));
        assert_eq!(front.control("idle").await, 0);
        assert_eq!(front.control("snapshot").await["expired"], true);
        assert_eq!(front.control("confirmed").await, false);
        assert_eq!(front.control("open").await, false);
        // A local timeout completes the frontend request, never the owner's transaction.
        backend.check_parent(std::process::id());
        locked(root).await;
        denied(root, addr, listener, b'X').await;
        refused(front, &state).await;
        proxy::visible(root, true, committed);
        assert_eq!(Ledger::lock(root).unwrap().count().unwrap(), 1);
        timeout(
            Duration::from_secs(3),
            session.request(json!({"turn":"gap"})),
        )
        .await
        .unwrap();
        // Manual intervention by the launch witness. Keep the barrier connected
        // until the exact adopted child has been killed and reaped.
        assert_eq!(backend.signal(libc::SIGKILL), 0);
        drop(
            timeout(LIMIT, backend.fd.readable())
                .await
                .unwrap()
                .unwrap(),
        );
        let status = backend.wait();
        assert!(libc::WIFSIGNALED(status) && libc::WTERMSIG(status) == libc::SIGKILL);
        drop(gate);
        session.closed().await;
        denied(root, addr, listener, b'X').await;
        refused(front, &state).await;
        assert_eq!(front.control("confirmed").await, false);
        let ledger = Ledger::lock(root).unwrap();
        let _owner = acquire(root).unwrap();
        assert_eq!(ledger.count().unwrap(), 1);
        assert!(!control(root).join("storage-leases.json").exists());
        assert!(fs::read(root.join("dispatches")).unwrap().is_empty());
        if point == "stall-missing" {
            fs::rename(
                control(root).join("python-attempts"),
                control(root).join("withheld-attempts"),
            )
            .unwrap();
        }
        let reconciled = reconcile(root, &mut state, &stamp).unwrap_or(false);
        if point == "stall-missing" {
            assert!(!reconciled);
            // Restore for the independent final audit only. Never retry retirement.
            fs::rename(
                control(root).join("withheld-attempts"),
                control(root).join("python-attempts"),
            )
            .unwrap();
        }
        if !reconciled {
            assert_eq!(front.control("seal").await, true);
            return (state, false);
        }
        assert_eq!(
            state["expected"]["position_ms"],
            if committed { 875 } else { 899 }
        );
        ledger.publish(2, || {}).unwrap();
        assert_eq!(front.control("reconciled").await, true);
        return (state, true);
    }
    assert_eq!(Ledger::lock(root).unwrap().count().unwrap(), 1);
    assert!(matches!(
        File::open(root).unwrap().try_lock(),
        Err(std::fs::TryLockError::WouldBlock)
    ));
    locked(root).await;
    denied(root, addr, listener, b'X').await;
    if let Some((mut gate, _)) = gate {
        proxy::visible(root, true, point != "before");
        refused(front, &state).await;
        if point == "before" {
            commit(&mut gate).await;
        }
        proxy::visible(root, true, true);
        assert_eq!(front.control("pending").await, 1);
        assert_eq!(Ledger::lock(root).unwrap().count().unwrap(), 1);
        denied(root, addr, listener, b'X').await;
        assert_eq!(front.control("open").await, false);
        gate.write_all(b"R").await.unwrap();
        let saved = timeout(LIMIT, session.reply()).await.unwrap();
        assert_eq!(saved["position_ms"], 875);
        state["expected"] = saved;
    }
    assert_eq!(front.control("idle").await, 0);
    let files = confined::Files::new(competing::data_files(root));
    timeout(
        Duration::from_secs(3),
        session.request(json!({"turn":"gap"})),
    )
    .await
    .unwrap();
    files.check();
    client(root, "readback", &state).await;
    assert_eq!(
        front.control("snapshot").await["writes"],
        if inflight {
            json!([899, 875])
        } else {
            json!([899])
        }
    );

    // Manual recovery: use the surviving handle, observe exit and reap before
    // acknowledging retirement. Neither process death nor free locks suffice.
    assert_eq!(backend.signal(libc::SIGTERM), 0);
    drop(
        timeout(LIMIT, backend.fd.readable())
            .await
            .unwrap()
            .unwrap(),
    );
    let status = backend.wait();
    assert!(
        (libc::WIFEXITED(status) && libc::WEXITSTATUS(status) == 0)
            || (libc::WIFSIGNALED(status) && libc::WTERMSIG(status) == libc::SIGTERM)
    );
    if point == "missing" {
        fs::rename(&log, control(root).join("withheld-shutdown")).unwrap();
    }
    session.closed().await;
    drop(acquire(root).unwrap());
    denied(root, addr, listener, b'X').await;
    assert_eq!(front.control("open").await, false);
    if inflight {
        refused(front, &state).await;
    }
    let ledger = Ledger::lock(root).unwrap();
    let _owner = acquire(root).unwrap();
    assert_eq!(ledger.count().unwrap(), 1);
    assert!(!control(root).join("storage-leases.json").exists());
    assert!(fs::read(root.join("dispatches")).unwrap().is_empty());
    if !fs::read_to_string(log).is_ok_and(|text| text.contains("Application shutdown complete")) {
        assert_eq!(front.control("seal").await, true);
        return (state, false);
    }
    ledger.publish(2, || {}).unwrap();
    (state, true)
}

fn reconcile(root: &Path, state: &mut Value, stamp: &str) -> rusqlite::Result<bool> {
    if fs::read(control(root).join("python-attempts"))
        .as_deref()
        .ok()
        != Some(b"899\n875\n")
    {
        return Ok(false);
    }
    let db = stores::read(&root.join("index/native.sqlite"))?;
    let seed = &state["seed"];
    let (position, duration, watched, at): (i64, i64, bool, String) = db.query_row(
        "SELECT position_ms,duration_ms,watched,updated_at FROM media_playback_progress
         WHERE principal_scope=? AND work_id=? AND edition_id=?",
        [
            seed["principal_scope"].as_str().unwrap(),
            seed["work_id"].as_str().unwrap(),
            seed["edition_id"].as_str().unwrap(),
        ],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
    )?;
    if duration != 1000 || watched {
        return Ok(false);
    }
    let committed = match position {
        875 if at == stamp => true,
        899 if seed["updated_at"] == at => false,
        _ => return Ok(false),
    };
    let audit = db
        .prepare("SELECT operation, position FROM owner_audit ORDER BY rowid")?
        .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let expected = [("INSERT".to_owned(), 899), ("UPDATE".to_owned(), 875)];
    if audit != expected[..1 + usize::from(committed)] {
        return Ok(false);
    }
    state["expected"]["position_ms"] = json!(position);
    state["expected"]["updated_at"] = json!(at);
    Ok(true)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn packaged_python_orphan_recovery() {
    isolated(&["python"]).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn packaged_python_orphan_inflight_recovery() {
    isolated(&["before", "after", "missing"]).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn packaged_python_orphan_drain_deadline() {
    isolated(&["stall-before", "stall-after", "stall-missing"]).await;
}

async fn isolated(points: &[&'static str]) {
    if env::var_os("TEST_PACKAGED_SUBREAPER").is_none() {
        let name = std::thread::current().name().unwrap().to_owned();
        assert!(name.contains("::packaged_python_orphan_"));
        let output = timeout(
            Duration::from_secs(120 * points.len() as u64),
            Command::new("/proc/self/exe")
                .env_clear()
                .env("PATH", env::var_os("PATH").unwrap())
                .env("TEST_PACKAGED_SUBREAPER", "1")
                .args(["--exact", &name, "--nocapture"])
                .stderr(Stdio::inherit())
                .kill_on_drop(true)
                .output(),
        )
        .await
        .unwrap()
        .unwrap();
        assert!(output.status.success());
        assert!(String::from_utf8_lossy(&output.stdout).contains("test result: ok. 1 passed;"));
        return;
    }
    // SAFETY: only the isolated test process adopts this backend.
    assert_eq!(
        unsafe { libc::prctl(libc::PR_SET_CHILD_SUBREAPER, 1, 0, 0, 0) },
        0
    );
    let fixture = capture_fixture();
    for point in points {
        timeout(
            Duration::from_secs(100),
            run_case(&fixture, Case::Orphan(point)),
        )
        .await
        .unwrap();
    }
}
