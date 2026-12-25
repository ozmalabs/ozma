// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Exercise the actual durable writer in a disposable supervisor. The outer
//! driver is a private subreaper, never the parallel Cargo test process.
use super::*;
use std::{
    os::fd::{AsRawFd, FromRawFd, OwnedFd},
    sync::atomic::{AtomicI32, Ordering},
};

pub(super) static WORKER: OnceLock<i32> = OnceLock::new();
static BARRIER: AtomicI32 = AtomicI32::new(-1);
const RECORD: &str = "storage-leases.json";

extern "C" fn interrupted(_: libc::c_int) {
    // SAFETY: only async-signal-safe calls. The grant thread owns the live
    // socket throughout the write. Never return into grant or run its cleanup.
    unsafe {
        libc::write(BARRIER.load(Ordering::Relaxed), b"I".as_ptr().cast(), 1);
        loop {
            libc::pause();
        }
    }
}

fn wait(pid: i32, flags: i32) -> i32 {
    let mut status = 0;
    // SAFETY: exact child PID and writable status for this call only.
    assert_eq!(unsafe { libc::waitpid(pid, &mut status, flags) }, pid);
    status
}

pub(super) fn arm(point: &str, gate: &UnixStream) {
    let stopped = wait(*WORKER.get().unwrap(), libc::WUNTRACED);
    assert!(libc::WIFSTOPPED(stopped));
    assert_eq!(libc::WSTOPSIG(stopped), libc::SIGSTOP);
    let size = match point {
        "marker" => fs::metadata(Path::new("index").join(MARKER_FILE))
            .unwrap()
            .len(),
        "snapshot" => {
            fs::metadata(Path::new("private").join(RECORD))
                .unwrap()
                .len()
                / 2
        }
        "published" => return,
        _ => panic!(),
    };
    BARRIER.store(gate.as_raw_fd(), Ordering::Relaxed);
    let limit = libc::rlimit {
        rlim_cur: size as _,
        rlim_max: size as _,
    };
    // SAFETY: install only in the isolated sacrificial Host after worker exec.
    // The first short write leaves the actual provider's temporary file;
    // write_all's next write raises SIGXFSZ before rename.
    unsafe {
        assert_ne!(
            libc::signal(
                libc::SIGXFSZ,
                interrupted as *const () as libc::sighandler_t
            ),
            libc::SIG_ERR
        );
        assert_eq!(libc::setrlimit(libc::RLIMIT_FSIZE, &limit), 0);
    }
}

struct Orphan {
    pid: i32,
    fd: OwnedFd,
}
impl Orphan {
    fn new(pid: i32, host: u32) -> Self {
        assert!(pid > 1);
        // SAFETY: on success pidfd_open returns a new descriptor.
        let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, pid, 0) };
        assert!(fd >= 0);
        let worker = Self {
            pid,
            fd: unsafe { OwnedFd::from_raw_fd(fd as i32) },
        };
        worker.parent(host);
        worker
    }
    fn parent(&self, parent: u32) {
        let status = fs::read_to_string(format!("/proc/{}/status", self.pid)).unwrap();
        assert_eq!(
            status.lines().find_map(|l| l
                .strip_prefix("PPid:")
                .and_then(|s| s.trim().parse::<u32>().ok())),
            Some(parent)
        );
        assert!(status.contains("State:\tT (stopped)"));
    }
    fn kill(&self) -> libc::c_long {
        // SAFETY: signal only the pinned child, no siginfo payload.
        unsafe {
            libc::syscall(
                libc::SYS_pidfd_send_signal,
                self.fd.as_raw_fd(),
                libc::SIGKILL,
                std::ptr::null::<libc::siginfo_t>(),
                0,
            )
        }
    }
    fn reap(mut self) {
        self.parent(std::process::id());
        assert_eq!(self.kill(), 0);
        let status = wait(self.pid, 0);
        self.pid = 0;
        assert!(libc::WIFSIGNALED(status));
        assert_eq!(libc::WTERMSIG(status), libc::SIGKILL);
    }
}
impl Drop for Orphan {
    fn drop(&mut self) {
        if self.pid > 0 {
            let _ = self.kill();
        }
    }
}

fn partial(root: &Path, point: &str) -> PathBuf {
    competing::snapshot(root, 1, true);
    let marker = point == "marker";
    for (i, (id, _, dir)) in STORES.iter().enumerate() {
        let path = root.join(dir);
        let m = StorageMarker::read(&path).unwrap();
        assert_eq!(m.resource, *id);
        let epoch = if marker && i > 0 { 1 } else { 2 };
        assert_eq!(m.epoch, epoch);
        assert_eq!(m.holder, format!("g{epoch}"));
        assert_eq!(
            StorageMarker::read_epoch(&path).unwrap(),
            if marker && i > 1 { 1 } else { 2 }
        );
    }
    let tmp = if marker {
        root.join("registry").join(format!("{MARKER_FILE}.tmp"))
    } else {
        control(root).join(format!("{RECORD}.tmp"))
    };
    let bytes = fs::read(&tmp).unwrap();
    assert!(!bytes.is_empty() && serde_json::from_slice::<Value>(&bytes).is_err());
    tmp
}

async fn crash(root: &Path, point: &str) -> File {
    intact(root, 1, 1, true);
    let paths = competing::data_files(root);
    let data = confined::Files::new(paths.clone());
    let lock = File::open(control(root)).unwrap();
    let gate = UnixListener::bind(root.join("private/2.gate")).unwrap();
    let mut host = Command::new("/proc/self/exe")
        .current_dir(root)
        .env_clear()
        .env("TEST_HOST_SLOT", "2")
        .env("TEST_GRANT_CRASH", point)
        .args(["--ignored", "--exact", CHILD, "--nocapture"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let (mut channel, _) = gate.accept().await.unwrap();
    let host_pid = host.id().unwrap();
    assert_eq!(channel.peer_cred().unwrap().pid().unwrap() as u32, host_pid);
    let worker = channel.read_u32().await.unwrap();
    assert_eq!(channel.read_u8().await.unwrap(), b'R');
    channel.write_all(b"G").await.unwrap();
    let complete = point == "published";
    assert_eq!(
        channel.read_u8().await.unwrap(),
        if complete { b'P' } else { b'I' }
    );
    let orphan = Orphan::new(worker as i32, host_pid);
    assert!(matches!(
        lock.try_lock(),
        Err(std::fs::TryLockError::WouldBlock)
    ));
    let mut files = confined::evidence_paths(root);
    if complete {
        intact(root, 2, 2, false);
    } else {
        files.push(partial(root, point));
    }
    let pins = confined::Files::new(files);
    host.start_kill().unwrap();
    assert_eq!(host.wait().await.unwrap().signal(), Some(libc::SIGKILL));
    lock.try_lock().unwrap();
    // The workload lock is now free even though a stopped worker survives.
    orphan.reap();
    competing::refused(root, "unproven", 3).await;
    pins.check();
    data.check();
    assert_eq!(competing::data_files(root), paths);
    if !complete {
        let manifest = signed_as(true, "probe").0.manifest;
        reject_stale(root, &manifest);
        let holder = LeaseHolder {
            capability: "probe",
            generation: 2,
            manifest: &manifest,
            minor: 6,
        };
        assert!(evidence(root).restore_source(2)(&holder).is_err());
        partial(root, point);
    }
    lock
}

pub(in super::super) async fn published(root: &Path, state: &mut Value) {
    let _lock = crash(root, "published").await;
    intact(root, 2, 2, false);
    let manifest = signed_as(true, "probe").0.manifest;
    let holder = LeaseHolder {
        capability: "probe",
        generation: 2,
        manifest: &manifest,
        minor: 6,
    };
    let store = evidence(root);
    assert_eq!(store.restore_source(2)(&holder).unwrap().len(), 4);
    // The driver witnessed grant return before Register and reaped both
    // processes. Only this coherent generation can be explicitly retired.
    store.retire(2).unwrap();
    intact(root, 2, 2, true);
    let mut next = Generation::with_profile(root, 3, ErrorProfile::A4)
        .await
        .unwrap();
    held(&next.table, 3, 3);
    intact(root, 3, 3, false);
    competing::resume(&next, state).await;
    next.retire(false).await;
    intact(root, 3, 3, true);
    state["successor"] = json!(true);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn supervisor_death_during_grant() {
    if env::var_os("TEST_GRANT_DRIVER").is_none() {
        let driver = std::thread::current().name().unwrap().to_owned();
        assert!(driver.ends_with("::supervisor_death_during_grant"));
        let output = timeout(
            Duration::from_secs(150),
            Command::new("/proc/self/exe")
                .env_clear()
                .env("PATH", env::var_os("PATH").unwrap())
                .env("TEST_GRANT_DRIVER", "1")
                .args(["--exact", &driver, "--nocapture"])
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
    // SAFETY: this process runs only the exact driver test. Adoption does
    // not affect other libtest jobs. The exact orphan is waited by PID.
    assert_eq!(
        unsafe { libc::prctl(libc::PR_SET_CHILD_SUBREAPER, 1, 0, 0, 0) },
        0
    );
    let fixture = capture_fixture();
    for point in ["marker", "snapshot"] {
        let (scratch, _) = workspace(&fixture);
        let root = scratch.0.canonicalize().unwrap();
        fs::write(root.join("private/owner"), "before").unwrap();
        fs::write(root.join("dispatches"), []).unwrap();
        let mut first = Generation::start(&root, 1).await;
        first.retire(false).await;
        let _lock = timeout(Duration::from_secs(35), crash(&root, point))
            .await
            .unwrap();
        assert!(fs::read(root.join("dispatches")).unwrap().is_empty());
    }
    run(&fixture, "after", Mode::Published).await;
}
