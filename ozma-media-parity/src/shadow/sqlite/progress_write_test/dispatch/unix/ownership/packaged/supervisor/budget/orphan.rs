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
    let child = service(root).stderr(log).spawn().unwrap();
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

pub(super) async fn recover(
    root: &Path,
    listener: &UnixListener,
    session: &mut Session,
    front: &mut http::Front,
) -> Value {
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
    let state = session.request(json!({"turn":"first"})).await;
    denied(root, addr, listener, b'B').await;
    claim.child.start_kill().unwrap();
    assert_eq!(
        claim.child.wait().await.unwrap().signal(),
        Some(libc::SIGKILL)
    );
    // The frontend watches the supervisor pidfd independently. This command
    // only awaits notification; the driver never asks it to drain here.
    assert_eq!(front.control("lost").await, 0);
    assert_eq!(front.control("open").await, false);
    backend.check_parent(std::process::id());
    assert_eq!(Ledger::lock(root).unwrap().count().unwrap(), 1);
    assert!(matches!(
        File::open(root).unwrap().try_lock(),
        Err(std::fs::TryLockError::WouldBlock)
    ));
    locked(root).await;
    denied(root, addr, listener, b'X').await;
    let files = confined::Files::new(competing::data_files(root));
    timeout(
        Duration::from_secs(3),
        session.request(json!({"turn":"gap"})),
    )
    .await
    .unwrap();
    files.check();
    client(root, "readback", &state).await;
    assert_eq!(front.control("snapshot").await["writes"], json!([899]));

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
    assert!(fs::read_to_string(log)
        .unwrap()
        .contains("Application shutdown complete"));
    session.closed().await;
    drop(acquire(root).unwrap());
    denied(root, addr, listener, b'X').await;
    assert_eq!(front.control("open").await, false);
    let ledger = Ledger::lock(root).unwrap();
    let _owner = acquire(root).unwrap();
    assert_eq!(ledger.count().unwrap(), 1);
    assert!(!control(root).join("storage-leases.json").exists());
    assert!(fs::read(root.join("dispatches")).unwrap().is_empty());
    ledger.publish(2, || {}).unwrap();
    state
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn packaged_python_orphan_recovery() {
    if env::var_os("TEST_PACKAGED_SUBREAPER").is_none() {
        let name = std::thread::current().name().unwrap().to_owned();
        assert!(name.ends_with("::packaged_python_orphan_recovery"));
        let output = timeout(
            Duration::from_secs(120),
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
    timeout(
        Duration::from_secs(100),
        run_case(&capture_fixture(), Case::Orphan),
    )
    .await
    .unwrap();
}
