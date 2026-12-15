// SPDX-License-Identifier: AGPL-3.0-only
//! cgroup v2 placement and limits, when the controller has a delegated
//! subtree.
//!
//! Each worker gets a leaf `ozma-wl-<owner>-<workload-id>` under the base
//! cgroup; `owner` is derived from the state directory, so two controllers
//! sharing a base never use the same leaf.
//! The leaf is the process-tree boundary: stopping kills the whole leaf and
//! waits until it is empty, so descendants that left the process group are
//! still caught. Limits need the `cpu`, `memory` and `pids` controllers to be
//! enabled for the leaves, which cgroup v2 allows only when the base cgroup
//! holds no processes itself (the "no internal processes" rule): configure a
//! delegated, empty base with [`CgroupMode::Delegated`]. With
//! [`CgroupMode::Auto`] the base is the controller's own cgroup, which is
//! populated, so leaves contain workers but carry no limits.
//!
//! A worker running under the controller's own UID can write its PID into
//! an ancestor's `cgroup.procs` and leave its leaf. Containment and limits
//! are therefore reported as best-effort unless every worker runs as a
//! dedicated user.

use std::collections::BTreeSet;
use std::path::PathBuf;

/// How the backend uses cgroup v2.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum CgroupMode {
    /// Process groups only.
    Off,
    /// Use the controller's own cgroup as base when it is cgroup v2 and
    /// writable; otherwise fall back to process groups.
    #[default]
    Auto,
    /// Use this delegated cgroup directory as base (it should hold no
    /// processes, so controllers can be enabled for leaves). Falls back to
    /// process groups, with the reason reported, if unusable.
    Delegated(PathBuf),
}

/// A usable cgroup base.
#[derive(Debug, Clone)]
pub struct CgroupTree {
    pub base: PathBuf,
    /// Leaf name prefix that identifies the owning state directory.
    pub owner: String,
    /// Controllers enabled for leaves (`cpu`, `memory`, `pids`).
    pub controllers: BTreeSet<String>,
}

#[cfg(target_os = "linux")]
mod imp {
    use super::*;
    use crate::spec::Limits;
    use std::fs;
    use std::io;
    use std::path::Path;
    use std::time::{Duration, Instant};

    const ROOT: &str = "/sys/fs/cgroup";
    const CGROUP2_SUPER_MAGIC: i64 = 0x6367_7270;
    const WANTED: [&str; 3] = ["cpu", "memory", "pids"];

    /// Detect a usable base, or the reason there is none.
    pub fn detect(mode: &CgroupMode) -> Result<CgroupTree, String> {
        let base = match mode {
            CgroupMode::Off => return Err("cgroup use disabled by configuration".into()),
            CgroupMode::Auto => {
                let own = fs::read_to_string("/proc/self/cgroup").map_err(|e| format!("/proc/self/cgroup: {e}"))?;
                let rel = own
                    .lines()
                    .find_map(|l| l.strip_prefix("0::"))
                    .ok_or("no cgroup v2 membership (hybrid or v1 host)")?;
                PathBuf::from(ROOT).join(rel.trim_start_matches('/'))
            }
            CgroupMode::Delegated(p) => p.clone(),
        };
        if !base.starts_with(ROOT) {
            return Err(format!("{} is not under {ROOT}", base.display()));
        }
        if !is_cgroup2(&base) {
            return Err(format!("{} is not a cgroup v2 directory", base.display()));
        }
        // Moving a worker from the controller's cgroup into a leaf needs
        // write access to the common ancestor's cgroup.procs and the base.
        for p in [base.clone(), base.join("cgroup.procs")] {
            if !writable(&p) {
                return Err(format!("{} is not writable (no delegation)", p.display()));
            }
        }
        // Probe that we may create a child.
        let probe = base.join(format!("ozma-wl-probe-{}", std::process::id()));
        fs::create_dir(&probe).map_err(|e| format!("cannot create a cgroup under {}: {e}", base.display()))?;
        let _ = fs::remove_dir(&probe);
        let controllers = enable_controllers(&base);
        Ok(CgroupTree {
            base,
            owner: String::new(),
            controllers,
        })
    }

    fn is_cgroup2(p: &Path) -> bool {
        let Ok(c) = std::ffi::CString::new(p.as_os_str().as_encoded_bytes()) else {
            return false;
        };
        // SAFETY: zeroed statfs is a valid out buffer; path is NUL-terminated.
        let mut s: libc::statfs = unsafe { std::mem::zeroed() };
        if unsafe { libc::statfs(c.as_ptr(), &mut s) } != 0 {
            return false;
        }
        s.f_type as i64 == CGROUP2_SUPER_MAGIC
    }

    fn writable(p: &Path) -> bool {
        let Ok(c) = std::ffi::CString::new(p.as_os_str().as_encoded_bytes()) else {
            return false;
        };
        // SAFETY: NUL-terminated path.
        unsafe { libc::access(c.as_ptr(), libc::W_OK) == 0 }
    }

    /// Enable wanted controllers for children of an unpopulated base.
    fn enable_controllers(base: &Path) -> BTreeSet<String> {
        let populated = fs::read_to_string(base.join("cgroup.procs"))
            .map(|s| !s.trim().is_empty())
            .unwrap_or(true);
        let available: BTreeSet<String> = fs::read_to_string(base.join("cgroup.controllers"))
            .unwrap_or_default()
            .split_whitespace()
            .map(str::to_string)
            .collect();
        if !populated {
            for c in WANTED.iter().filter(|c| available.contains(**c)) {
                let _ = fs::write(base.join("cgroup.subtree_control"), format!("+{c}"));
            }
        }
        fs::read_to_string(base.join("cgroup.subtree_control"))
            .unwrap_or_default()
            .split_whitespace()
            .filter(|c| WANTED.contains(c))
            .map(str::to_string)
            .collect()
    }

    /// One worker's leaf.
    #[derive(Debug, Clone)]
    pub struct Leaf {
        pub path: PathBuf,
    }

    impl CgroupTree {
        pub fn leaf_path(&self, workload_id: &str) -> PathBuf {
            self.base.join(format!("ozma-wl-{}-{workload_id}", self.owner))
        }

        /// Create a fresh leaf. A leftover empty leaf is removed first; a
        /// populated one is an error (fence it first).
        pub fn create_leaf(&self, workload_id: &str) -> io::Result<Leaf> {
            let leaf = Leaf {
                path: self.leaf_path(workload_id),
            };
            if leaf.path.exists() {
                if leaf.populated()? {
                    return Err(io::Error::new(io::ErrorKind::AlreadyExists, "workload cgroup is populated"));
                }
                fs::remove_dir(&leaf.path)?;
            }
            fs::create_dir(&leaf.path)?;
            Ok(leaf)
        }

        /// Write limits the enabled controllers can express. Returns which
        /// limits were applied and read back.
        pub fn apply_limits(&self, leaf: &Leaf, limits: &Limits) -> io::Result<BTreeSet<&'static str>> {
            let mut applied = BTreeSet::new();
            if let Some(m) = limits.memory_max_bytes {
                if self.controllers.contains("memory") {
                    write_checked(&leaf.path.join("memory.max"), &m.to_string())?;
                    applied.insert("memory");
                }
            }
            if let Some((q, p)) = limits.cpu_max_us {
                if self.controllers.contains("cpu") {
                    write_checked(&leaf.path.join("cpu.max"), &format!("{q} {p}"))?;
                    applied.insert("cpu");
                }
            }
            if let Some(n) = limits.pids_max {
                if self.controllers.contains("pids") {
                    write_checked(&leaf.path.join("pids.max"), &n.to_string())?;
                    applied.insert("pids");
                }
            }
            Ok(applied)
        }
    }

    fn write_checked(path: &Path, value: &str) -> io::Result<()> {
        fs::write(path, value)?;
        let back = fs::read_to_string(path)?;
        // memory.max may be rounded down to a page.
        if back.trim() == value || path.ends_with("memory.max") {
            Ok(())
        } else {
            Err(io::Error::other(format!("{} read back {:?}, wanted {value:?}", path.display(), back.trim())))
        }
    }

    impl Leaf {
        pub fn at(path: PathBuf) -> Self {
            Self { path }
        }

        pub fn place(&self, pid: u32) -> io::Result<()> {
            fs::write(self.path.join("cgroup.procs"), pid.to_string())
        }

        pub fn exists(&self) -> bool {
            self.path.join("cgroup.procs").exists()
        }

        pub fn populated(&self) -> io::Result<bool> {
            match fs::read_to_string(self.path.join("cgroup.events")) {
                Ok(s) => Ok(s.lines().any(|l| l.trim() == "populated 1")),
                Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
                Err(e) => Err(e),
            }
        }

        pub fn pids(&self) -> Vec<u32> {
            fs::read_to_string(self.path.join("cgroup.procs"))
                .unwrap_or_default()
                .lines()
                .filter_map(|l| l.trim().parse().ok())
                .collect()
        }

        /// Whether `pid` is in this leaf.
        pub fn contains(&self, pid: u32) -> bool {
            self.pids().contains(&pid)
        }

        /// Signal every member.
        pub fn signal(&self, signal: i32) -> io::Result<()> {
            if signal == libc::SIGKILL && fs::write(self.path.join("cgroup.kill"), "1").is_ok() {
                return Ok(());
            }
            for pid in self.pids() {
                // SAFETY: plain syscall on a member of our own leaf.
                unsafe { libc::kill(pid as i32, signal) };
            }
            Ok(())
        }

        /// Kill every member and wait until the leaf is empty.
        pub fn kill_and_wait(&self, timeout: Duration) -> io::Result<bool> {
            self.signal(libc::SIGKILL)?;
            let deadline = Instant::now() + timeout;
            while self.populated()? {
                for pid in self.pids() {
                    crate::proc::reap(pid);
                }
                if Instant::now() > deadline {
                    return Ok(false);
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            Ok(true)
        }

        pub fn remove(&self) -> io::Result<()> {
            match fs::remove_dir(&self.path) {
                Ok(()) => Ok(()),
                Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
                Err(e) => Err(e),
            }
        }
    }
}

#[cfg(target_os = "linux")]
pub use imp::*;

#[cfg(not(target_os = "linux"))]
pub fn detect(_mode: &CgroupMode) -> Result<CgroupTree, String> {
    Err("cgroup v2 is Linux-only".into())
}
