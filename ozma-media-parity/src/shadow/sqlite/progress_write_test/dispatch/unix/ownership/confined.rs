// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Landlock applies in the fork child before exec, including libtest's threads.
use super::*;
use ozma_capability::leases::{EPOCH_FILE, MARKER_FILE};
use std::{
    io,
    os::{
        fd::{AsRawFd, FromRawFd, OwnedFd},
        unix::fs::{MetadataExt, OpenOptionsExt},
    },
    sync::atomic::{AtomicBool, Ordering},
};

const EXEC: u64 = 1;
const WRITE: u64 = 2;
const READ_FILE: u64 = 4;
const LIST: u64 = 8;
const TRUNCATE: u64 = 1 << 14;
const HANDLED: u64 = (1 << 15) - 1;
const FOREIGN: &str = "foreign/unrelated.sqlite";
const KEY: &str = "keys/controller-jwt.key";
const CONTROL: &str = "private/evidence/storage-leases.json";
const FLAG: &str = "OZMA_TEST_CONFINED";
static AUDITED: AtomicBool = AtomicBool::new(false);
static VERIFIED: AtomicBool = AtomicBool::new(false);
pub(super) const RECEIPT: &[u8] = b"fd-clean:keys+foreign+leases+compat+hls-denied\n";
pub(super) fn acknowledge(socket: &mut std::os::unix::net::UnixStream) {
    if VERIFIED.load(Ordering::Acquire) {
        socket.write_all(RECEIPT).unwrap();
    }
}
const DATABASES: [&str; 3] = [
    "index/native.sqlite",
    "registry/native.sqlite",
    "compat/compat.sqlite",
];

pub(in super::super) fn enabled(root: &Path) -> bool {
    root.join("private/evidence").is_dir()
}

fn checked(n: libc::c_long) -> io::Result<libc::c_long> {
    if n < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(n)
    }
}

#[repr(C, packed)]
struct Beneath {
    access: u64,
    fd: i32,
}

fn rules(root: &Path) -> OwnedFd {
    // SAFETY: query takes no buffer. ABI 1's u64 prefix is live during create;
    // the resulting descriptor belongs exclusively to this process.
    let set = unsafe {
        let version = libc::syscall(libc::SYS_landlock_create_ruleset, 0usize, 0usize, 1u32);
        assert!(
            version >= 3,
            "Landlock ABI 3+ required (reported {version})"
        );
        let fd = checked(libc::syscall(
            libc::SYS_landlock_create_ruleset,
            &HANDLED,
            size_of::<u64>(),
            0u32,
        ))
        .unwrap();
        OwnedFd::from_raw_fd(fd as i32)
    };
    let allow = |path: &Path, access| {
        let file = File::options()
            .read(true)
            .custom_flags(libc::O_PATH)
            .open(path)
            .unwrap();
        let rule = Beneath {
            access,
            fd: file.as_raw_fd(),
        };
        // SAFETY: packed Linux path-beneath rule and both fds live through add.
        unsafe {
            checked(libc::syscall(
                libc::SYS_landlock_add_rule,
                set.as_raw_fd(),
                1u32,
                &rule,
                0u32,
            ))
            .unwrap();
        }
    };
    allow(Path::new("/proc/self/exe"), READ_FILE | EXEC);
    for dir in ["/lib", "/lib64", "/usr/lib", "/usr/lib64"] {
        if Path::new(dir).is_dir() {
            allow(Path::new(dir), READ_FILE | EXEC);
        }
    }
    if Path::new("/etc/ld.so.cache").exists() {
        allow(Path::new("/etc/ld.so.cache"), READ_FILE);
    }
    allow(Path::new("/proc"), LIST);
    allow(Path::new("/proc/sys/kernel/random/boot_id"), READ_FILE);
    allow(root, LIST); // directory flock and descriptor-relative HLS traversal
    for (_, _, dir) in STORES {
        allow(&root.join(dir), READ_FILE);
    }
    for name in [
        "private/evidence",
        "private/owner",
        "private/hls-digests.json",
        "private/connection/users.json",
        "private/connection/library-scope",
        "clock",
        "playback-clock",
    ] {
        allow(&root.join(name), READ_FILE);
    }
    for db in &DATABASES[..2] {
        for suffix in ["", "-wal", "-shm"] {
            allow(&root.join(format!("{db}{suffix}")), WRITE | TRUNCATE);
        }
    }
    allow(&root.join("dispatches"), WRITE);
    set
}

pub(in super::super) fn configure(cmd: &mut Command, root: &Path, sweep: bool) {
    let set = rules(root);
    let canary = File::options()
        .write(true)
        .open(root.join(FOREIGN))
        .unwrap();
    cmd.env(FLAG, "1")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    // SAFETY: only async-signal-safe operations in the single fork child.
    // Keep the exec-error pipe until exec, never change parent fd flags.
    unsafe {
        cmd.pre_exec(move || {
            checked(libc::fcntl(canary.as_raw_fd(), libc::F_SETFD, 0) as _)?;
            if sweep {
                checked(libc::syscall(
                    libc::SYS_close_range,
                    3u32,
                    u32::MAX,
                    libc::CLOSE_RANGE_CLOEXEC,
                ))?;
                if checked(libc::fcntl(canary.as_raw_fd(), libc::F_GETFD) as _)?
                    & libc::FD_CLOEXEC as libc::c_long
                    == 0
                {
                    return Err(io::Error::from_raw_os_error(libc::EBADF));
                }
            }
            checked(libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) as _)?;
            checked(libc::syscall(
                libc::SYS_landlock_restrict_self,
                set.as_raw_fd(),
                0u32,
            ))?;
            Ok(())
        });
    }
}

pub(in super::super) fn audit() {
    if env::var_os(FLAG).is_none() {
        return;
    }
    // Before constructing Tokio: only null stdio and read_dir's transient fd.
    let dir = Path::new("/proc/self/fd");
    for fd in ["0", "1", "2"] {
        assert_eq!(fs::read_link(dir.join(fd)).unwrap(), Path::new("/dev/null"));
    }
    if fs::read_dir(dir)
        .unwrap()
        .collect::<io::Result<Vec<_>>>()
        .unwrap()
        .len()
        != 4
    {
        std::process::exit(76);
    }
    AUDITED.store(true, Ordering::Release);
}

fn evidence_paths(root: &Path) -> Vec<PathBuf> {
    let mut paths = vec![root.join(CONTROL)];
    for (_, _, dir) in STORES {
        for file in [MARKER_FILE, EPOCH_FILE] {
            paths.push(root.join(dir).join(file));
        }
    }
    paths
}

fn protected(root: &Path) -> Vec<PathBuf> {
    let mut paths = [
        KEY,
        FOREIGN,
        "compat/compat.sqlite",
        "compat/compat.sqlite-wal",
        "compat/compat.sqlite-shm",
        "private/owner",
        "private/hls-digests.json",
        "private/connection/users.json",
    ]
    .map(|p| root.join(p))
    .to_vec();
    paths.extend(stores::ASSETS.map(|p| root.join("hls").join(stores::SESSION).join(p)));
    paths
}

struct Stamp {
    dev: u64,
    ino: u64,
    ctime: (i64, i64),
    digest: [u8; 32],
}
impl Stamp {
    fn read(path: &Path) -> Self {
        let m = path.symlink_metadata().unwrap();
        assert!(m.is_file() && m.nlink() == 1);
        Self {
            dev: m.dev(),
            ino: m.ino(),
            ctime: (m.ctime(), m.ctime_nsec()),
            digest: Sha256::digest(fs::read(path).unwrap()).into(),
        }
    }
}
pub(super) struct Files(Vec<(PathBuf, Stamp)>);
impl Files {
    fn new(paths: Vec<PathBuf>) -> Self {
        Self(
            paths
                .into_iter()
                .map(|p| {
                    let stamp = Stamp::read(&p);
                    (p, stamp)
                })
                .collect(),
        )
    }
    pub(super) fn check(&self) {
        for (path, s) in &self.0 {
            let m = Stamp::read(path);
            assert!(
                s.dev == m.dev && s.ino == m.ino && s.ctime == m.ctime && s.digest == m.digest,
                "protected file changed: {path:?}"
            );
        }
    }
}
pub(super) fn evidence_files(root: &Path) -> Files {
    Files::new(evidence_paths(root))
}

fn denied<T>(result: io::Result<T>) {
    assert_eq!(
        result.err().and_then(|e| e.raw_os_error()),
        Some(libc::EACCES)
    );
}

pub(in super::super) fn verify(root: &Path) {
    if !enabled(root) {
        return;
    }
    assert!(AUDITED.load(Ordering::Acquire));
    for name in [KEY, FOREIGN] {
        denied(File::open(root.join(name)));
    }
    for path in protected(root).into_iter().chain(evidence_paths(root)) {
        denied(File::options().write(true).open(path));
    }
    for dir in [
        "",
        "keys",
        "foreign",
        "private/evidence",
        "index",
        "registry",
        "hls",
        "compat",
    ] {
        denied(File::create_new(root.join(dir).join("forbidden")));
    }
    let target = root.join(FOREIGN);
    let name = std::ffi::CString::new(target.as_os_str().as_encoded_bytes()).unwrap();
    // SAFETY: live NUL-terminated path of the disposable foreign sentinel.
    denied(checked(unsafe { libc::truncate(name.as_ptr(), 0) } as _));
    denied(fs::remove_file(target));
    VERIFIED.store(true, Ordering::Release);
}

// Pin the SQLite sidecar inodes before exec. No directory needs CREATE or
// REMOVE rights, even for the two DBs that share directories with markers.
fn persistent_wal(path: &Path) {
    use rusqlite::{ffi, Connection};
    let db = Connection::open(path).unwrap();
    let mut on = 1i32;
    // SAFETY: the connection and integer remain live; SQLite copies the flag.
    let rc = unsafe {
        ffi::sqlite3_file_control(
            db.handle(),
            c"main".as_ptr(),
            ffi::SQLITE_FCNTL_PERSIST_WAL,
            (&mut on as *mut i32).cast(),
        )
    };
    assert_eq!(rc, ffi::SQLITE_OK);
    assert_eq!(
        db.query_row("PRAGMA journal_mode", [], |r| r.get::<_, String>(0))
            .unwrap(),
        "wal"
    );
    db.execute_batch("BEGIN IMMEDIATE; ROLLBACK;").unwrap();
}

pub(super) async fn prepare(root: &Path) -> Files {
    for dir in ["foreign", "private/evidence"] {
        fs::DirBuilder::new()
            .mode(0o700)
            .create(root.join(dir))
            .unwrap();
    }
    rusqlite::Connection::open(root.join(FOREIGN))
        .unwrap()
        .execute_batch("CREATE TABLE unrelated(id INTEGER PRIMARY KEY);")
        .unwrap();
    for db in DATABASES {
        persistent_wal(&root.join(db));
    }
    let paths = protected(root);
    for path in &paths {
        drop(File::options().write(true).open(path).unwrap());
    }
    let files = Files::new(paths);
    let mut dirty = Command::new("/proc/self/exe");
    dirty
        .current_dir(root)
        .env_clear()
        .env("PROGRESS_GENERATION", "1")
        .args([
            "--ignored",
            "--exact",
            "shadow::sqlite::progress_write_test::dispatch::unix::worker",
        ])
        .kill_on_drop(true);
    configure(&mut dirty, root, false);
    assert_eq!(dirty.status().await.unwrap().code(), Some(76));
    files.check();
    files
}
