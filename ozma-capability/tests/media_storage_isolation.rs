// SPDX-License-Identifier: AGPL-3.0-only
//! Opt-in Linux qualification. See docs/media-migration/storage-isolation.md.
#![cfg(target_os = "linux")]

use ozma_capability::leases::StorageMarker;
use std::ffi::CString;
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::fs::OpenOptionsExt;
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::Path;
use std::process::{Child, Command, Stdio};

// linux/landlock.h: ABI 3 adds TRUNCATE. Handle all filesystem rights through
// bit 14 except EXECUTE, READ_FILE and READ_DIR (needed by the test binary).
const WRITE_FILE: u64 = 1 << 1;
const MAKE_REG: u64 = 1 << 8;
const TRUNCATE: u64 = 1 << 14;
const HANDLED: u64 = 0x7ff0 | WRITE_FILE;

#[repr(C, packed)]
struct PathBeneath {
    allowed_access: u64,
    parent_fd: libc::c_int,
}

fn checked(ret: libc::c_long) -> io::Result<libc::c_long> {
    if ret == -1 {
        Err(io::Error::last_os_error())
    } else {
        Ok(ret)
    }
}

fn ruleset(root: &Path) -> io::Result<OwnedFd> {
    let dir = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_PATH | libc::O_DIRECTORY | libc::O_NOFOLLOW)
        .open(root)?;
    let rule = PathBeneath {
        allowed_access: WRITE_FILE | MAKE_REG | TRUNCATE,
        parent_fd: dir.as_raw_fd(),
    };
    // SAFETY: pass the ABI 1 ruleset prefix (one u64), then a packed path
    // rule referencing the live directory. create returns a new owned fd.
    unsafe {
        let fd = checked(libc::syscall(
            libc::SYS_landlock_create_ruleset,
            &HANDLED as *const u64,
            size_of::<u64>(),
            0u32,
        ))?;
        let set = OwnedFd::from_raw_fd(fd as i32);
        checked(libc::syscall(
            libc::SYS_landlock_add_rule,
            set.as_raw_fd(),
            1u32, // LANDLOCK_RULE_PATH_BENEATH
            &rule as *const PathBeneath,
            0u32,
        ))?;
        Ok(set)
    }
}

struct Worker(Child);

impl Drop for Worker {
    fn drop(&mut self) {
        // Also clean up on a parent assertion failure.
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

impl Worker {
    fn launch(base: &Path, own: &str, other: &str) -> Self {
        let set = ruleset(&base.join(own)).expect("Landlock write policy");
        let canary = File::options()
            .write(true)
            .open(base.join(other).join("state"))
            .unwrap();
        let mut cmd = Command::new(std::env::current_exe().unwrap());
        cmd.args([
            "--ignored",
            "--exact",
            "private_root_handoff",
            "--nocapture",
        ])
        .current_dir(base)
        .env_clear()
        .env("OZMA_ISOLATION_TEST_CHILD", own)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
        // SAFETY: child-only, async-signal-safe operations, no allocation.
        // CLOEXEC keeps Command's exec-error pipe usable until exec. Exercise
        // the sweep with an intentionally inheritable foreign writable fd.
        unsafe {
            cmd.pre_exec(move || {
                checked(libc::fcntl(canary.as_raw_fd(), libc::F_SETFD, 0) as _)?;
                checked(libc::syscall(
                    libc::SYS_close_range,
                    3u32,
                    u32::MAX,
                    libc::CLOSE_RANGE_CLOEXEC,
                ))?;
                checked(libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) as _)?;
                checked(libc::syscall(
                    libc::SYS_landlock_restrict_self,
                    set.as_raw_fd(),
                    0u32,
                ))?;
                Ok(())
            });
        }
        let mut worker = Self(cmd.spawn().expect("confined exec required"));
        worker.resume();
        worker
    }

    fn resume(&mut self) {
        self.0.stdin.as_mut().unwrap().write_all(b"!").unwrap();
    }

    fn expect(&mut self, message: &str) {
        let stdout = self.0.stdout.as_mut().unwrap();
        // The test harness also prints to stdout. Each acknowledgement is
        // followed by a blocking read, so no subsequent reply can be buffered.
        for line in BufReader::new(stdout).lines() {
            let line = line.unwrap();
            if line == message {
                return;
            }
            eprintln!("child: {line}");
        }
        panic!("child exited before {message}");
    }

    fn fence(mut self) {
        self.0.kill().unwrap();
        assert_eq!(self.0.wait().unwrap().signal(), Some(libc::SIGKILL));
    }
}

fn pause(message: &str) {
    println!("\n{message}");
    io::stdout().flush().unwrap();
    wait_for_parent();
}

fn wait_for_parent() {
    let mut byte = [0];
    io::stdin().read_exact(&mut byte).unwrap();
    assert_eq!(byte, *b"!");
}

fn denied<T>(result: io::Result<T>) {
    assert_eq!(result.err().unwrap().raw_os_error(), Some(libc::EACCES));
}

fn worker(own: &str) {
    // Only stdio and the transient read_dir fd may be present after exec.
    assert_eq!(fs::read_dir("/proc/self/fd").unwrap().count(), 4);
    wait_for_parent();
    let other = match own {
        "g1" => "g2",
        "g2" => "g1",
        _ => unreachable!(),
    };
    let root = Path::new(own);
    let mut held = File::create(root.join("writer")).unwrap();
    held.write_all(own.as_bytes()).unwrap();
    held.sync_all().unwrap();
    let state = root.join("state");
    if own == "g2" {
        assert_eq!(fs::read(&state).unwrap(), b"g1");
    }
    fs::write(&state, own).unwrap();
    if own == "g1" {
        pause("g1 ready");
    }

    // No marker or lease API calls. The old domain still permits both the
    // retained fd and a fresh open inside its original root after retirement.
    for foreign in [Path::new(other), Path::new("control")] {
        let target = foreign.join("state");
        denied(File::options().write(true).open(&target));
        denied(fs::write(foreign.join("new"), b"bad"));
        let path = CString::new(target.as_os_str().as_encoded_bytes()).unwrap();
        // SAFETY: valid NUL-terminated path; test path-based truncate(2).
        denied(checked(unsafe { libc::truncate(path.as_ptr(), 0) } as _));
        denied(fs::remove_file(target));
    }
    if own == "g1" {
        held.write_all(b" stale").unwrap();
        held.sync_all().unwrap();
        fs::write(root.join("late"), b"still allowed").unwrap();
    }
    pause("probes complete");
    unreachable!();
}

#[test]
#[ignore = "requires Linux Landlock ABI >= 3, close_range CLOEXEC and procfs"]
fn private_root_handoff() {
    if let Ok(own) = std::env::var("OZMA_ISOLATION_TEST_CHILD") {
        std::panic::set_hook(Box::new(|info| println!("child panic: {info}")));
        return worker(&own);
    }
    // SAFETY: LANDLOCK_CREATE_RULESET_VERSION takes NULL and size zero.
    let abi = unsafe {
        checked(libc::syscall(
            libc::SYS_landlock_create_ruleset,
            0usize,
            0usize,
            1u32,
        ))
    }
    .expect("Landlock unavailable; isolation qualification requires a supported runner");
    assert!(abi >= 3, "Landlock ABI {abi} lacks TRUNCATE");
    let tmp = tempfile::tempdir().unwrap();
    let base = tmp.path().canonicalize().unwrap();
    for name in ["g1", "g2", "control"] {
        fs::create_dir(base.join(name)).unwrap();
        fs::write(base.join(name).join("state"), b"seed").unwrap();
    }
    let old = base.join("g1");
    let next = base.join("g2");
    let control = base.join("control");
    let marker = |epoch| StorageMarker {
        capability: "synthetic-media".into(),
        resource: "media-index".into(),
        holder: format!("g{epoch}"),
        epoch,
    };
    marker(1).write(&old).unwrap();
    let mut first = Worker::launch(&base, "g1", "g2");
    first.expect("g1 ready");
    assert_eq!(fs::read(old.join("state")).unwrap(), b"g1");
    marker(1).check(&old).unwrap();
    fs::remove_file(old.join(".ozma-lease.json")).unwrap();
    assert!(marker(1).check(&old).is_err());
    first.resume();
    first.expect("probes complete");
    first.fence();

    assert_eq!(fs::read(old.join("writer")).unwrap(), b"g1 stale");
    assert_eq!(fs::read(old.join("late")).unwrap(), b"still allowed");
    assert_eq!(fs::read(next.join("state")).unwrap(), b"seed");
    // Copy only after confirmed death. No shared inode or successor grant
    // while the old worker could still write through its retained handle.
    fs::copy(old.join("state"), next.join("state")).unwrap();
    marker(2).write(&next).unwrap();
    let mut second = Worker::launch(&base, "g2", "g1");
    second.expect("probes complete");
    second.fence();

    marker(2).check(&next).unwrap();
    assert_eq!(StorageMarker::read_epoch(&next).unwrap(), 2);
    assert_eq!(fs::read(next.join("state")).unwrap(), b"g2");
    assert_eq!(fs::read(next.join("writer")).unwrap(), b"g2");
    assert_eq!(fs::read(old.join("state")).unwrap(), b"g1");
    assert_eq!(fs::read(control.join("state")).unwrap(), b"seed");
    for root in [old, next, control] {
        assert!(!root.join("new").try_exists().unwrap());
    }
    tmp.close().unwrap();
    assert!(!base.try_exists().unwrap());
}
