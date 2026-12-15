// SPDX-License-Identifier: AGPL-3.0-only
//! Private files, as `key_at_rest.py` handles them: reads open with
//! `O_NOFOLLOW` and refuse non-regular files and group/other permission
//! bits; writes go to a 0600 temp file (`O_NOFOLLOW`), fsync, rename,
//! directory fsync; new directories are 0700.

use std::io::{Read, Write};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

use zeroize::Zeroizing;

use crate::error::KeyError;

/// `ensure_private_dir`: create `dir` 0700, refuse symlinks; tighten an
/// existing directory with group/other bits when asked.
pub fn ensure_private_dir(dir: &Path, tighten: bool) -> Result<(), KeyError> {
    if std::fs::symlink_metadata(dir).is_err() {
        std::fs::DirBuilder::new().recursive(true).mode(0o700).create(dir)?;
    }
    let md = std::fs::symlink_metadata(dir)?;
    if md.file_type().is_symlink() {
        return Err(KeyError::Unsafe(format!("{} is a symlink", dir.display())));
    }
    if !md.is_dir() {
        return Err(KeyError::Unsafe(format!("{} is not a directory", dir.display())));
    }
    if md.mode() & 0o077 != 0 && tighten {
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))
            .map_err(|e| KeyError::Unsafe(format!("cannot tighten {} to 0700: {e}", dir.display())))?;
    }
    Ok(())
}

/// `read_private_file`.
pub fn read_private(path: &Path, max_bytes: u64) -> Result<Zeroizing<Vec<u8>>, KeyError> {
    let mut f = match std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(path)
    {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Err(KeyError::Missing(format!("{} does not exist", path.display())))
        }
        Err(e) => return Err(KeyError::Unsafe(format!("cannot open {}: {e}", path.display()))),
    };
    let md = f.metadata()?;
    if !md.is_file() {
        return Err(KeyError::Unsafe(format!("{} is not a regular file", path.display())));
    }
    if md.mode() & 0o077 != 0 {
        return Err(KeyError::Unsafe(format!(
            "{} is accessible by group/other (mode {:04o}); require 0600",
            path.display(),
            md.mode() & 0o7777
        )));
    }
    if md.len() > max_bytes {
        return Err(KeyError::Unsafe(format!("{} exceeds {max_bytes} bytes", path.display())));
    }
    let mut data = Zeroizing::new(Vec::new());
    Read::by_ref(&mut f).take(max_bytes + 1).read_to_end(&mut data)?;
    if data.len() as u64 > max_bytes {
        return Err(KeyError::Unsafe(format!("{} exceeds {max_bytes} bytes", path.display())));
    }
    Ok(data)
}

/// `<path>.<suffix>` in the same directory.
pub fn sibling(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(suffix);
    path.with_file_name(name)
}

/// fsync a directory (best effort, as `_fsync_dir`).
pub fn fsync_dir(dir: &Path) {
    if let Ok(d) = std::fs::File::open(dir) {
        let _ = d.sync_all();
    }
}

/// `write_private_file`: 0600 temp file, fsync, rename, directory fsync.
pub fn write_private(path: &Path, data: &[u8]) -> Result<(), KeyError> {
    if std::fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_symlink()) {
        return Err(KeyError::Unsafe(format!("{} is a symlink; refusing to replace it", path.display())));
    }
    let dir = path.parent().unwrap_or(Path::new("."));
    ensure_private_dir(dir, false)?;
    let tmp = sibling(path, ".tmp");
    let result = (|| -> Result<(), KeyError> {
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
            .open(&tmp)
            .map_err(|e| KeyError::Unsafe(format!("cannot create {}: {e}", tmp.display())))?;
        f.write_all(data)?;
        f.sync_all()?;
        std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600))?;
        std::fs::rename(&tmp, path)?;
        fsync_dir(dir);
        Ok(())
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result
}

/// File identity for change detection (inode, size, mtime).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Stamp(u64, u64, i64, i64);

pub fn stamp(path: &Path) -> Option<Stamp> {
    let m = std::fs::symlink_metadata(path).ok()?;
    Some(Stamp(m.ino(), m.len(), m.mtime(), m.mtime_nsec()))
}

pub(crate) fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

pub(crate) fn unhex(s: &str) -> Option<Vec<u8>> {
    if !s.len().is_multiple_of(2) {
        return None;
    }
    (0..s.len()).step_by(2).map(|i| u8::from_str_radix(s.get(i..i + 2)?, 16).ok()).collect()
}
