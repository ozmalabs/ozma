// SPDX-License-Identifier: AGPL-3.0-only
//! Bounded worker log capture.
//!
//! A worker's stdout and stderr go straight to `<state>/logs/<capability>.log`
//! (opened `O_APPEND`), not through a pipe, so a worker keeps logging across
//! a controller restart instead of failing on a broken pipe. The supervisor
//! rotates by copy-and-truncate on every poll: the last `max_bytes` of the
//! live file move to `.1`, older files shift up to `.keep`, and the live file
//! is truncated (the worker's append offset follows). The bound is
//! `keep * max_bytes` for rotated files plus `max_bytes` and whatever the
//! worker writes between two polls for the live file. Lines written between
//! the copy and the truncate can be lost.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LogPolicy {
    pub max_bytes: u64,
    /// Rotated files kept (`.1` .. `.keep`). 0 truncates without keeping.
    pub keep: u32,
}

impl Default for LogPolicy {
    fn default() -> Self {
        Self {
            max_bytes: 1024 * 1024,
            keep: 3,
        }
    }
}

pub fn log_path(dir: &Path, capability: &str) -> PathBuf {
    dir.join(format!("{capability}.log"))
}

/// Open the live log for appending (created 0600).
pub fn open(dir: &Path, capability: &str) -> io::Result<File> {
    let mut o = OpenOptions::new();
    o.create(true).append(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        o.mode(0o600).custom_flags(libc::O_NOFOLLOW);
    }
    o.open(log_path(dir, capability))
}

/// Rotate when the live file exceeds the bound. Returns whether it did.
pub fn rotate_if_needed(dir: &Path, capability: &str, policy: LogPolicy) -> io::Result<bool> {
    let live = log_path(dir, capability);
    let len = match fs::metadata(&live) {
        Ok(m) => m.len(),
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(e),
    };
    if len <= policy.max_bytes {
        return Ok(false);
    }
    let rotated = |n: u32| dir.join(format!("{capability}.log.{n}"));
    if policy.keep > 0 {
        let _ = fs::remove_file(rotated(policy.keep));
        for n in (1..policy.keep).rev() {
            if rotated(n).exists() {
                fs::rename(rotated(n), rotated(n + 1))?;
            }
        }
        let mut src = File::open(&live)?;
        let take = len.min(policy.max_bytes);
        src.seek(SeekFrom::Start(len - take))?;
        let mut o = OpenOptions::new();
        o.create(true).write(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            o.mode(0o600);
        }
        let mut dst = o.open(rotated(1))?;
        io::copy(&mut src.take(take), &mut dst)?;
        dst.flush()?;
    }
    OpenOptions::new().write(true).open(&live)?.set_len(0)?;
    Ok(true)
}

/// Total bytes of the live and rotated files.
pub fn total_bytes(dir: &Path, capability: &str, policy: LogPolicy) -> u64 {
    let mut total = fs::metadata(log_path(dir, capability)).map(|m| m.len()).unwrap_or(0);
    for n in 1..=policy.keep {
        total += fs::metadata(dir.join(format!("{capability}.log.{n}")))
            .map(|m| m.len())
            .unwrap_or(0);
    }
    total
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rotation_is_bounded() {
        let dir = tempfile::tempdir().unwrap();
        let policy = LogPolicy { max_bytes: 100, keep: 2 };
        let mut f = open(dir.path(), "c").unwrap();
        for _ in 0..10 {
            f.write_all(&[b'x'; 250]).unwrap();
            rotate_if_needed(dir.path(), "c", policy).unwrap();
        }
        assert!(total_bytes(dir.path(), "c", policy) <= 300);
        assert!(dir.path().join("c.log.2").exists());
        assert!(!dir.path().join("c.log.3").exists());
        // The appending writer continues at the new end after truncation.
        f.write_all(b"tail").unwrap();
        assert_eq!(fs::read(log_path(dir.path(), "c")).unwrap(), b"tail");
    }
}
