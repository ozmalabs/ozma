// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Disposable Linux rehearsal only. No path, SQL, or service configuration input.
#[cfg(not(target_os = "linux"))]
fn main() {
    std::process::exit(1);
}

#[cfg(target_os = "linux")]
fn main() {
    if fixture::run().is_err() {
        eprintln!("fixture refused");
        std::process::exit(1);
    }
}

#[cfg(target_os = "linux")]
mod fixture {
    use ozma_media_parity::shadow::{sqlite::handoff_binding_active, ShadowViewerBinding};
    use rusqlite::{params, Connection, OpenFlags, TransactionBehavior};
    use serde::Deserialize;
    use std::fs::{self, File, Metadata, TryLockError};
    use std::io::{self, Write};
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
    use std::os::unix::fs::MetadataExt;
    use std::path::{Path, PathBuf};
    use std::time::Duration;

    type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Marker {
        disposable_cross_owner_v1: String,
        device: u64,
        inode: u64,
        digest: String,
        item: String,
        viewer: String,
        grant_id: String,
        session_id: String,
        generation: i64,
        updated_at: String,
        hold_before_commit: bool,
        #[serde(default)]
        confined: bool,
    }

    fn require(ok: bool) -> Result<()> {
        if !ok {
            return Err("invalid fixture".into());
        }
        Ok(())
    }

    fn private(path: &Path, directory: bool) -> Result<Metadata> {
        let m = path.symlink_metadata()?;
        require(path.canonicalize()? == path && m.uid() == fs::metadata("/proc/self")?.uid())?;
        require(if directory {
            m.is_dir() && m.mode() & 0o7777 == 0o700
        } else {
            m.is_file() && m.nlink() == 1 && m.mode() & 0o7777 == 0o600
        })?;
        Ok(m)
    }

    fn hex(value: &str, size: usize) -> bool {
        value.len() == size
            && value
                .bytes()
                .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
    }

    // Landlock does not revoke inherited handles. Require the driver's null
    // input and two pipes, plus only read_dir's own transient descriptor.
    fn clean_stdio() -> io::Result<bool> {
        let fds = Path::new("/proc/self/fd");
        Ok(fs::read_link(fds.join("0"))? == Path::new("/dev/null")
            && fs::read_link(fds.join("1"))?
                .as_os_str()
                .as_encoded_bytes()
                .starts_with(b"pipe:[")
            && fs::read_link(fds.join("2"))?
                .as_os_str()
                .as_encoded_bytes()
                .starts_with(b"pipe:[")
            && fs::read_dir(fds)?.collect::<io::Result<Vec<_>>>()?.len() == 4)
    }

    fn protected_files(root: &Path) -> Result<Vec<PathBuf>> {
        let state = root.join("state");
        private(&state, true)?;
        let mut paths = vec![
            state.join("jellyfin-compat.sqlite"),
            state.join("controller-master.key"),
            state.join("controller-jwt.key"),
            state.join("media-ticket.key"),
            state.join("media-playback.sqlite"),
        ];
        for path in &paths {
            private(path, false)?;
        }
        // Exactly one real package, with variant directories one level down.
        let hls = root.join("hls");
        private(&hls, true)?;
        let packages = fs::read_dir(hls)?.collect::<io::Result<Vec<_>>>()?;
        require(packages.len() == 1)?;
        let package = packages[0].path();
        private(&package, true)?;
        let mut pending = vec![package.clone()];
        while let Some(dir) = pending.pop() {
            for entry in fs::read_dir(&dir)? {
                let entry = entry?;
                if entry.file_type()?.is_dir() {
                    require(dir == package)?;
                    private(&entry.path(), true)?;
                    pending.push(entry.path());
                } else {
                    private(&entry.path(), false)?;
                    paths.push(entry.path());
                }
            }
        }
        require(
            paths.contains(&package.join("master.m3u8"))
                && paths.iter().any(|p| p.ends_with("index.m3u8"))
                && paths
                    .iter()
                    .any(|p| p.extension().is_some_and(|ext| ext == "ts")),
        )?;
        Ok(paths)
    }

    // Linux UAPI syscall numbers for these LP64 targets only. Fail closed
    // elsewhere. ABI 3 includes path-based truncate; also mediate REFER.
    fn confine(root: &Path, index_dir: &Path) -> Result<()> {
        require(cfg!(all(
            target_pointer_width = "64",
            any(
                target_arch = "x86_64",
                target_arch = "aarch64",
                target_arch = "riscv64"
            )
        )))?;
        use std::ffi::{c_long, CString};
        unsafe extern "C" {
            fn syscall(number: c_long, ...) -> c_long;
            fn prctl(option: i32, ...) -> i32;
            fn truncate(path: *const std::ffi::c_char, length: i64) -> i32;
        }
        const CREATE: c_long = 444;
        const ADD: c_long = 445;
        const RESTRICT: c_long = 446;
        const WRITE: u64 = 1 << 1;
        const REMOVE_FILE: u64 = 1 << 5;
        const MAKE_REG: u64 = 1 << 8;
        const TRUNCATE: u64 = 1 << 14;
        // All filesystem mutations through ABI 3; reads/exec remain unhandled.
        const HANDLED: u64 = 0x7ff0 | WRITE;
        #[repr(C, packed)]
        struct PathBeneath {
            allowed_access: u64,
            parent_fd: i32,
        }
        let protected = protected_files(root)?;
        // Establish ordinary write access and close each handle before restriction.
        // Neither probe creates, writes, nor truncates a protected file.
        for path in &protected {
            drop(File::options().write(true).open(path)?);
        }
        let directory = File::open(index_dir)?;
        let rule = PathBeneath {
            allowed_access: WRITE | REMOVE_FILE | MAKE_REG | TRUNCATE,
            parent_fd: directory.as_raw_fd(),
        };
        // SAFETY: VERSION takes NULL/0. The ruleset prefix and packed rule
        // reference live storage and a live directory; create returns a new fd.
        unsafe {
            require(syscall(CREATE, 0usize, 0usize, 1usize) >= 3)?;
            let fd = syscall(CREATE, &HANDLED as *const u64, size_of::<u64>(), 0usize);
            require(fd >= 0)?;
            let set = OwnedFd::from_raw_fd(fd as i32);
            require(
                syscall(
                    ADD,
                    set.as_raw_fd(),
                    1usize,
                    &rule as *const PathBeneath,
                    0usize,
                ) == 0,
            )?;
            require(prctl(38, 1usize, 0usize, 0usize, 0usize) == 0)?; // PR_SET_NO_NEW_PRIVS
            require(syscall(RESTRICT, set.as_raw_fd(), 0usize) == 0)?;
        }
        fn denied<T>(result: io::Result<T>) -> Result<()> {
            require(result.err().and_then(|e| e.raw_os_error()) == Some(13)) // EACCES
        }
        for path in protected {
            denied(File::options().write(true).open(path))?;
        }
        for suffix in ["-wal", "-shm", "-journal"] {
            let path = root.join(format!("state/media-playback.sqlite{suffix}"));
            match path.symlink_metadata() {
                Ok(_) => {
                    private(&path, false)?;
                    denied(File::options().write(true).open(path))?;
                }
                Err(e) if e.kind() == io::ErrorKind::NotFound => denied(File::create_new(path))?,
                Err(e) => return Err(e.into()),
            }
        }
        for dir in [root.to_owned(), root.join("foreign")] {
            private(&dir, true)?;
            let target = dir.join("sentinel");
            private(&target, false)?;
            denied(File::options().write(true).open(&target))?;
            denied(File::create_new(dir.join("forbidden")))?;
            let name = CString::new(target.as_os_str().as_encoded_bytes())?;
            // SAFETY: name is a live NUL-terminated path on LP64 Linux.
            require(
                unsafe { truncate(name.as_ptr(), 0) } == -1
                    && io::Error::last_os_error().raw_os_error() == Some(13),
            )?;
            denied(fs::remove_file(target))?;
        }
        Ok(())
    }

    pub fn run() -> Result<()> {
        let mut args = std::env::args_os().skip(1);
        let id = args
            .next()
            .ok_or("missing id")?
            .into_string()
            .map_err(|_| "id")?;
        let confined = match args.next() {
            None => false,
            Some(arg) if arg == "--confined" => true,
            _ => return Err("unexpected argument".into()),
        };
        if confined && !clean_stdio().unwrap_or(false) {
            std::process::exit(76); // Never write diagnostics to unverified stderr.
        }
        require(hex(&id, 32) && args.next().is_none())?;
        let root = PathBuf::from(format!("/tmp/ozma-cross-owner-{id}"));
        let before = private(&root, true)?;
        let marker = root.join(".disposable-cross-owner");
        require(private(&marker, false)?.len() <= 1024)?;
        let m: Marker = serde_json::from_slice(&fs::read(marker)?)?;
        require(m.confined == confined)?;
        require(m.disposable_cross_owner_v1 == id && hex(&m.digest, 64) && hex(&m.item, 64))?;
        let owner = File::open(&root)?;
        match owner.try_lock() {
            Err(TryLockError::WouldBlock) => std::process::exit(75),
            Err(e) => return Err(e.into()),
            Ok(()) => (),
        }
        let index_dir = root.join(if confined { "index" } else { "state" });
        let path = index_dir.join("media-index.sqlite");
        let verify = || -> Result<()> {
            for meta in [owner.metadata()?, private(&root, true)?] {
                require((meta.dev(), meta.ino()) == (before.dev(), before.ino()))?;
            }
            private(&index_dir, true)?;
            let db = private(&path, false)?;
            require((db.dev(), db.ino()) == (m.device, m.inode) && db.len() <= 16 << 20)
        };
        verify()?;
        private(&root.join("media"), true)?;
        let title = format!("Synthetic {id}");
        private(&root.join(format!("media/{title}.mp4")), false)?;
        for suffix in ["-wal", "-shm", "-journal"] {
            require(
                matches!(path.with_file_name(format!("media-index.sqlite{suffix}")).symlink_metadata(),
                             Err(e) if e.kind() == io::ErrorKind::NotFound),
            )?;
        }
        let proof = if confined {
            require(
                fs::read_dir(&index_dir)?
                    .collect::<io::Result<Vec<_>>>()?
                    .len()
                    == 1,
            )?;
            confine(&root, &index_dir)?;
            "landlock-denied:control+foreign+compat+keys+ticket+hls+registry "
        } else {
            ""
        };
        // The packaged owner has exited. Refuse uncheckpointed state before
        // opening the stopped registry immutably (no sidecars under Landlock).
        let registry_path = root.join("state/media-playback.sqlite");
        private(&registry_path, false)?;
        for suffix in ["-wal", "-shm", "-journal"] {
            require(
                matches!(registry_path.with_file_name(format!("media-playback.sqlite{suffix}")).symlink_metadata(),
                Err(e) if e.kind() == io::ErrorKind::NotFound),
            )?;
        }
        let registry = Connection::open_with_flags(
            format!("file:{}?immutable=1", registry_path.display()),
            OpenFlags::SQLITE_OPEN_READ_ONLY
                | OpenFlags::SQLITE_OPEN_URI
                | OpenFlags::SQLITE_OPEN_NOFOLLOW,
        )?;
        registry.execute_batch("PRAGMA trusted_schema=OFF;")?;
        let boot = fs::read_to_string("/proc/sys/kernel/random/boot_id")?;
        let deadline: f64 = registry.query_row(
            "SELECT expires_at FROM playback_owner_sessions WHERE principal_scope='local/media'
             AND principal_user_id=? AND offer_id=? AND grant_id=? AND session_id=? AND generation=?
             AND owner_id='survivor' AND active=1 AND expired=0 AND invalidated=0 AND state='playing'
             AND boot_epoch=? AND boot_epoch=(SELECT boot_epoch FROM playback_owner_meta WHERE singleton=1)",
            params![m.viewer, format!("ozma-local:{}", m.item), m.grant_id, m.session_id, m.generation, boot.trim()],
            |row| row.get(0),
        )?;
        let live = || -> Result<()> {
            // Python's registry uses time.monotonic() on this same Linux boot.
            let mut ts = libc::timespec {
                tv_sec: 0,
                tv_nsec: 0,
            };
            // SAFETY: ts is a valid, exclusively borrowed output buffer.
            require(unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut ts) } == 0)?;
            let now = ts.tv_sec as f64 + ts.tv_nsec as f64 / 1e9;
            require(deadline.is_finite() && now < deadline)
        };
        live()?;
        let mut db = Connection::open_with_flags(
            &path,
            OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NOFOLLOW,
        )?;
        db.busy_timeout(Duration::ZERO)?;
        db.execute_batch("PRAGMA trusted_schema=OFF; PRAGMA foreign_keys=ON;")?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let reference = format!(r#"{{"relative_path": "{title}.mp4", "root_index": 0}}"#);
        let edition = format!("ozma-local:{}", m.item);
        let work = format!("asset:{edition}");
        let viewer = ShadowViewerBinding {
            principal_scope: "local/media".into(),
            principal_user_id: m.viewer.clone(),
        };
        require(handoff_binding_active(
            &tx,
            &viewer,
            &edition,
            &m.digest,
            &m.grant_id,
        )?)?;
        require(tx.query_row(
            "SELECT count(*)=1 FROM media_hls_sessions WHERE principal_scope=?1
             AND offer_id=?2 AND grant_id=?3 AND state='ready'",
            params![viewer.principal_scope, edition, m.grant_id],
            |row| row.get(0),
        )?)?;
        require(tx.query_row(
            "SELECT NOT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='trigger')
             AND (SELECT count(*) FROM provider_media_items)=1
             AND EXISTS(SELECT 1 FROM provider_media_items WHERE provider='ozma-local'
                AND principal_scope='local/media' AND title=? AND raw_reference=?
                AND source_revision=? AND provider_item_id=?)
             AND (SELECT count(*) FROM media_playback_progress)=1",
            params![title, reference, m.digest, m.item],
            |r| r.get(0),
        )?)?;
        verify()?;
        require(tx.execute(
            "UPDATE media_playback_progress SET position_ms=1750, updated_at='2030-01-02T03:04:05+00:00'
             WHERE principal_scope='local/media' AND work_id=? AND edition_id=? AND updated_at=?
             AND position_ms=500 AND duration_ms=3000 AND watched=0",
            params![work, edition, m.updated_at])? == 1)?;
        verify()?;
        if m.hold_before_commit {
            require(!tx.is_autocommit())?;
            println!("{proof}updated-uncommitted");
            io::stdout().flush()?;
            std::thread::sleep(Duration::from_secs(15));
            // A missed SIGKILL is a failure. Never fall through to commit.
            tx.rollback()?;
            return Err("kill deadline expired".into());
        }
        live()?;
        tx.commit()?;
        db.close().map_err(|(_, err)| err)?;
        println!("{proof}committed");
        io::stdout().flush()?;
        std::thread::sleep(Duration::from_secs(15));
        drop(owner);
        Ok(())
    }
}
