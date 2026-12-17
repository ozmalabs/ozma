// SPDX-License-Identifier: AGPL-3.0-only
//! Durable desired/observed state: one small JSON file per workload
//! (`<state>/workloads/<workload-id>.json`), written atomically (temp file,
//! fsync, rename, fsync of the directory), mode 0600 in 0700 directories.
//!
//! The state directory is locked with an exclusive `flock` for the lifetime
//! of the backend, so exactly one process manager owns its workers.
//!
//! A record holds the launch handle of its generation so a restarted
//! controller can let the running worker bind again (re-adoption). The file
//! is private to the controller's account; the handle is cleared once the
//! generation has terminated.

use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use ozma_capability::workload::{DesiredPhase, FailureCode, WorkloadId};
use serde::{Deserialize, Serialize};

pub const FORMAT: u32 = 1;
const MAX_RECORD_BYTES: u64 = 64 * 1024;
static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

/// Journal state of one workload (one capability generation).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RecordState {
    /// About to spawn; no PID yet. A child spawned in this state is held at
    /// a start barrier and exits if the backend dies before releasing it.
    Launching,
    /// Spawned (PID and start time recorded) and released.
    Running,
    /// Termination requested.
    Stopping,
    /// Stopped on request; termination confirmed.
    Stopped,
    /// Exited on its own (or was fenced); termination confirmed.
    Exited,
    /// Never started.
    StartFailed,
    /// Termination could not be confirmed or ownership cannot be
    /// established: no replacement may start.
    Uncertain,
}

impl RecordState {
    pub fn is_terminal(self) -> bool {
        matches!(self, Self::Stopped | Self::Exited | Self::StartFailed)
    }
}

/// A secret string: transparent on disk, redacted in `Debug`.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Secret(pub String);

impl std::fmt::Debug for Secret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Secret(..)")
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Record {
    pub format: u32,
    pub workload_id: WorkloadId,
    pub capability: String,
    pub generation: u64,
    pub revision: u64,
    pub artifact_digest: String,
    pub desired: DesiredPhase,
    pub state: RecordState,
    pub pid: Option<u32>,
    /// `/proc/<pid>/stat` start time (clock ticks since boot).
    pub start_time: Option<u64>,
    /// `/proc/sys/kernel/random/boot_id` when the worker was spawned.
    pub boot_id: Option<String>,
    /// Leaf cgroup directory when the worker was placed in one.
    pub cgroup: Option<PathBuf>,
    pub launch_handle: Option<Secret>,
    /// Socket the worker was told to use (not secret).
    pub socket: Option<String>,
    pub exit_code: Option<i32>,
    pub failure: Option<FailureCode>,
    pub updated_ms: u64,
    /// Whether the generation reached `register` in the host: after a
    /// controller restart such a worker reconnects only with
    /// `hello.readmit` (ABI 1.1). Absent in records written before.
    #[serde(default)]
    pub registered: bool,
}

impl Record {
    /// A live record: the process may exist.
    pub fn may_be_live(&self) -> bool {
        !self.state.is_terminal()
    }
}

/// The locked state directory.
#[derive(Debug)]
pub struct StateDir {
    root: PathBuf,
    _lock: File,
}

impl StateDir {
    /// Create (0700) and lock the state directory. Fails if another process
    /// manager holds it.
    pub fn open(root: impl Into<PathBuf>) -> io::Result<Self> {
        let root = root.into();
        ensure_private_dir(&root)?;
        ensure_private_dir(&root.join("workloads"))?;
        ensure_private_dir(&root.join("logs"))?;
        ensure_private_dir(&root.join("run"))?;
        let lock = OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .mode_private()
            .open(root.join("lock"))?;
        lock_exclusive(&lock)?;
        Ok(Self { root, _lock: lock })
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn logs(&self) -> PathBuf {
        self.root.join("logs")
    }

    /// Per-instance working directory default.
    pub fn run_dir(&self, capability: &str) -> io::Result<PathBuf> {
        let d = self.root.join("run").join(capability);
        ensure_private_dir(&d)?;
        Ok(d)
    }

    fn record_path(&self, id: &WorkloadId) -> PathBuf {
        self.root.join("workloads").join(format!("{}.json", id.as_str()))
    }

    /// Load every record. A malformed record is an error: the backend must
    /// not guess what it owned.
    pub fn load(&self) -> io::Result<BTreeMap<WorkloadId, Record>> {
        let mut out = BTreeMap::new();
        for entry in fs::read_dir(self.root.join("workloads"))? {
            let entry = entry?;
            let name = entry.file_name();
            let Some(name) = name.to_str() else { continue };
            if name.starts_with('.') || !name.ends_with(".json") {
                continue;
            }
            let mut file = File::open(entry.path())?;
            if file.metadata()?.len() > MAX_RECORD_BYTES {
                return Err(io::Error::new(io::ErrorKind::InvalidData, format!("journal record {name} too large")));
            }
            let mut bytes = Vec::new();
            file.read_to_end(&mut bytes)?;
            let record: Record = serde_json::from_slice(&bytes)
                .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, format!("journal record {name}: {e}")))?;
            if record.format != FORMAT || format!("{}.json", record.workload_id.as_str()) != name {
                return Err(io::Error::new(io::ErrorKind::InvalidData, format!("journal record {name} mismatched")));
            }
            out.insert(record.workload_id.clone(), record);
        }
        Ok(out)
    }

    /// Persist one record durably.
    pub fn store(&self, record: &Record) -> io::Result<()> {
        let bytes = serde_json::to_vec_pretty(record).map_err(io::Error::other)?;
        atomic_write(&self.record_path(&record.workload_id), &bytes)
    }

    pub fn remove(&self, id: &WorkloadId) -> io::Result<()> {
        match fs::remove_file(self.record_path(id)) {
            Ok(()) => sync_dir(&self.root.join("workloads")),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(e),
        }
    }

    /// Highest generation ever recorded (survives pruning of records).
    pub fn generation_high_water(&self) -> io::Result<u64> {
        match fs::read_to_string(self.root.join("generation")) {
            Ok(s) => s
                .trim()
                .parse()
                .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "generation high-water mark")),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(0),
            Err(e) => Err(e),
        }
    }

    pub fn set_generation_high_water(&self, generation: u64) -> io::Result<()> {
        atomic_write(&self.root.join("generation"), generation.to_string().as_bytes())
    }
}

trait PrivateMode {
    fn mode_private(&mut self) -> &mut Self;
}

impl PrivateMode for OpenOptions {
    fn mode_private(&mut self) -> &mut Self {
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            self.mode(0o600).custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC);
        }
        self
    }
}

fn ensure_private_dir(path: &Path) -> io::Result<()> {
    match fs::symlink_metadata(path) {
        Ok(m) if m.file_type().is_symlink() || !m.is_dir() => {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!("{} must be a real directory", path.display()),
            ))
        }
        Ok(_) => {}
        Err(e) if e.kind() == io::ErrorKind::NotFound => fs::create_dir_all(path)?,
        Err(e) => return Err(e),
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        let m = fs::metadata(path)?;
        // SAFETY: geteuid has no preconditions.
        if m.uid() != unsafe { libc::geteuid() } {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!("{} is not owned by the controller", path.display()),
            ));
        }
        if m.mode() & 0o077 != 0 {
            fs::set_permissions(path, fs::Permissions::from_mode(0o700))?;
        }
    }
    Ok(())
}

#[cfg(unix)]
fn lock_exclusive(file: &File) -> io::Result<()> {
    use std::os::fd::AsRawFd;
    // SAFETY: valid open descriptor.
    if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
        let e = io::Error::last_os_error();
        return Err(io::Error::new(
            io::ErrorKind::WouldBlock,
            format!("workload state dir is owned by another process manager ({e})"),
        ));
    }
    Ok(())
}

#[cfg(not(unix))]
fn lock_exclusive(_file: &File) -> io::Result<()> {
    Ok(())
}

fn atomic_write(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    let temp = parent.join(format!(
        ".tmp-{}-{}",
        std::process::id(),
        TEMP_SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    let result = (|| {
        let mut f = OpenOptions::new().write(true).create_new(true).mode_private().open(&temp)?;
        f.write_all(bytes)?;
        f.sync_all()?;
        drop(f);
        fs::rename(&temp, path)?;
        sync_dir(parent)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temp);
    }
    result
}

fn sync_dir(dir: &Path) -> io::Result<()> {
    #[cfg(unix)]
    File::open(dir)?.sync_all()?;
    #[cfg(not(unix))]
    let _ = dir;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(id: &str) -> Record {
        Record {
            format: FORMAT,
            workload_id: WorkloadId::parse(id).unwrap(),
            capability: "x".into(),
            generation: 3,
            revision: 1,
            artifact_digest: "a".repeat(64),
            desired: DesiredPhase::Running,
            state: RecordState::Running,
            pid: Some(1),
            start_time: Some(2),
            boot_id: Some("b".into()),
            cgroup: None,
            launch_handle: Some(Secret("lh-secret".into())),
            registered: false,
            socket: None,
            exit_code: None,
            failure: None,
            updated_ms: 0,
        }
    }

    #[test]
    fn round_trip_lock_and_redaction() {
        let dir = tempfile::tempdir().unwrap();
        let s = StateDir::open(dir.path().join("state")).unwrap();
        assert!(StateDir::open(dir.path().join("state")).is_err(), "second owner refused");
        let r = record("capability.x.3");
        s.store(&r).unwrap();
        assert_eq!(s.load().unwrap().get(&r.workload_id), Some(&r));
        assert!(!format!("{r:?}").contains("lh-secret"));
        s.set_generation_high_water(9).unwrap();
        assert_eq!(s.generation_high_water().unwrap(), 9);
        s.remove(&r.workload_id).unwrap();
        assert!(s.load().unwrap().is_empty());
        drop(s);
        StateDir::open(dir.path().join("state")).expect("lock released on drop");
    }

    #[test]
    fn malformed_record_fails_closed() {
        let dir = tempfile::tempdir().unwrap();
        let s = StateDir::open(dir.path()).unwrap();
        fs::write(dir.path().join("workloads/capability.x.1.json"), b"{\"format\":1}").unwrap();
        assert!(s.load().is_err());
    }
}
