// SPDX-License-Identifier: AGPL-3.0-only
//! `ozma-controller state import` and `state export` (plan node C5).
//!
//! The import copies the Python controller's core-owned state into the
//! core's own directory, `<state>/core`; the export writes it back in the
//! Python layout, so the cutover (G-core) and a rollback lose nothing.
//!
//! # The core state directory
//!
//! `<state>/core` (0700, every file 0600) is laid out as a controller
//! directory for the files whose format the core shares with Python, so
//! `KeyPaths::for_controller(<state>/core)` and `UserStore::open` find
//! them where they look, and the core's own files sit beside them:
//!
//! | Path | Format | From |
//! |---|---|---|
//! | `users.json` | `users.UserManager` (C1 reads and writes it unchanged) | `users.json`, byte for byte |
//! | `nodes.json` | C2 `PersistedState`, node tokens sealed (C4 node-token key) | `node_tokens.json` + `nodes_meta.json` (+ the export's sidecar) |
//! | `settings.json` | C7 settings store | the export's sidecar (Python has none) |
//! | `mesh_registry.json` | `pairing.MeshCA` | byte for byte |
//! | `key_data/{key.json,unlock_state.json,blob_auth.key}` | `key_store.py` | byte for byte |
//! | `state/controller-master.key`, `state/controller-jwt.key` | `key_at_rest.py` | byte for byte |
//! | `state/controller-jwt.key.{ring,revoked}.json`, `state/controller-keystore.{key,json}` | C4 (core only) | byte for byte when present |
//! | `state/mesh-ca-x509/` | C4.1 | the legacy `mesh_ca/` PEM directory, through C4.1's import |
//! | `import.json` | this module's manifest | — |
//!
//! The running binary still reads users and keys from `--controller-dir`
//! until G-core points it here (C6 makes main.py a client first); the
//! node registry (`nodes.json`) and the settings store already live here.
//!
//! # Import
//!
//! 1. Read every source file once and validate all of it in memory (no
//!    write before this passes): unknown fields, malformed or partial
//!    entries and inconsistent files fail closed with the file and field
//!    named, never a value.
//! 2. Refuse a non-empty `<state>/core` unless `--force`; an identical
//!    earlier import of the same source is a no-op (idempotent).
//! 3. Back up the bytes just validated to `<state>/backups/import-<ts>/`.
//! 4. Build the new state in `<state>/.import-<ts>/core`, open it with the
//!    core's own stores and compare with the source, then swap it in with
//!    one `rename` (`RENAME_EXCHANGE` over an existing state, which moves to
//!    the backup). A kill at any point leaves the old or the new state; the
//!    next run moves an interrupted staging directory into `backups/`.
//!
//! # Export
//!
//! `state export --state <dir> --to <dir>` writes a controller directory
//! main.py loads unchanged, plus `ozma-core-export.json` with what only the
//! core keeps (node records, focus, settings; Python ignores the file).
//! Importing an export restores the core state.
//!
//! Nothing here prints a secret: reports carry counts, IDs of public keys
//! and paths.

mod export;
mod import;
mod legacy;
mod pyformat;

use std::ffi::OsString;
use std::io::Write;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

use anyhow::Context;
use clap::{Parser, Subcommand};
use ozma_controller_keystore::KeyPaths;
use sha2::{Digest, Sha256};

pub use export::{export, ExportOptions};
pub use import::{import, ImportOptions};

/// The core's directory under `--state`.
pub const CORE_DIR: &str = "core";
/// Import manifest inside the core directory.
pub const MANIFEST: &str = "import.json";
/// What only the core keeps, in an export.
pub const SIDECAR: &str = "ozma-core-export.json";
pub const SIDECAR_FORMAT: &str = "ozma-core-export";
pub const BACKUPS_DIR: &str = "backups";
/// Test hook: the step at which to stop and wait (crash-safety tests kill
/// the process there). Nothing is written for it.
pub const PAUSE_ENV: &str = "OZMA_STATE_MIGRATION_PAUSE_AT";

#[derive(Debug, Parser)]
#[command(name = "ozma-controller state", about = "Import the Python controller's core state, or export it back (C5)")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Import a Python controller directory into `<state>/core`.
    Import {
        /// The Python controller directory (stopped).
        #[arg(long)]
        from: PathBuf,
        /// The core's state directory (`--state-dir` of the controller).
        #[arg(long)]
        state: PathBuf,
        /// The Python node token store, when not `<from>/node_tokens.json`
        /// (`OZMA_NODE_TOKEN_STORE`).
        #[arg(long)]
        node_token_store: Option<PathBuf>,
        /// The legacy mesh CA directory, when not `<from>/mesh_ca`
        /// (`OZMA_MESH_CA_DIR`).
        #[arg(long)]
        mesh_ca_dir: Option<PathBuf>,
        /// Replace a non-empty core state (it moves to the backup).
        #[arg(long)]
        force: bool,
    },
    /// Export `<state>/core` as a Python controller directory.
    Export {
        #[arg(long)]
        state: PathBuf,
        /// A new or empty directory.
        #[arg(long)]
        to: PathBuf,
    },
}

/// `ozma-controller state …`; `args[0]` is `state`. Prints a JSON report
/// on stdout, errors on stderr. Exit 0 on success, 1 on failure.
pub fn main(args: &[OsString]) -> i32 {
    let mut argv = vec![OsString::from("ozma-controller state")];
    argv.extend(args.iter().skip(1).cloned());
    let cli = match Cli::try_parse_from(argv) {
        Ok(c) => c,
        Err(e) => {
            let _ = e.print();
            return if e.use_stderr() { 2 } else { 0 };
        }
    };
    let result = match cli.command {
        Command::Import {
            from,
            state,
            node_token_store,
            mesh_ca_dir,
            force,
        } => import(&ImportOptions {
            node_token_store: node_token_store.unwrap_or_else(|| from.join("node_tokens.json")),
            mesh_ca_dir: mesh_ca_dir.unwrap_or_else(|| from.join("mesh_ca")),
            from,
            state,
            force,
        }),
        Command::Export { state, to } => export(&ExportOptions { state, to }),
    };
    match result {
        Ok(report) => {
            println!("{}", serde_json::to_string_pretty(&report).unwrap_or_default());
            0
        }
        Err(e) => {
            eprintln!("error: {e:#}");
            1
        }
    }
}

/// The core directory's key paths: `KeyPaths::for_controller(core)` with
/// the master key source from the environment (as the core reads it), and
/// no `OZMA_JWT_KEY_FILE` override (the JWT key is part of the state).
pub fn core_key_paths(core: &Path) -> KeyPaths {
    let mut p = KeyPaths::for_controller(core);
    let env_path = |n: &str| std::env::var(n).ok().map(|v| v.trim().to_string()).filter(|v| !v.is_empty()).map(PathBuf::from);
    p.master_key_file = env_path(ozma_controller_keystore::at_rest::ENV_MASTER_KEY_FILE);
    p.passphrase_file = env_path(ozma_controller_keystore::at_rest::ENV_PASSPHRASE_FILE);
    p
}

/// Stop at `step` when the test hook names it.
pub(crate) fn pause(step: &str) {
    if std::env::var(PAUSE_ENV).ok().as_deref() == Some(step) {
        eprintln!("paused at {step}");
        loop {
            std::thread::sleep(std::time::Duration::from_secs(3600));
        }
    }
}

pub(crate) fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes).iter().map(|b| format!("{b:02x}")).collect()
}

/// `20261215T101500Z-<pid>-<random>`, for backup and staging names.
pub(crate) fn stamp() -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let t = ozma_controller_keystore::mesh_x509::format_timestamp(secs).replace(['-', ':'], "");
    let mut r = [0u8; 3];
    let _ = getrandom::getrandom(&mut r);
    format!("{t}-{}-{:02x}{:02x}{:02x}", std::process::id(), r[0], r[1], r[2])
}

/// Create `dir` (and parents) with mode 0700, tightening an existing one.
pub(crate) fn private_dir(dir: &Path) -> anyhow::Result<()> {
    if std::fs::symlink_metadata(dir).is_ok_and(|m| m.file_type().is_symlink()) {
        anyhow::bail!("{} is a symlink", dir.display());
    }
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)
        .with_context(|| format!("create {}", dir.display()))?;
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700)).with_context(|| format!("chmod {}", dir.display()))?;
    Ok(())
}

/// Write a new file with `mode` and fsync it (staging directories only:
/// the directory is renamed into place as a whole).
pub(crate) fn write_new(path: &Path, bytes: &[u8], mode: u32) -> anyhow::Result<()> {
    if let Some(parent) = path.parent() {
        private_dir(parent)?;
    }
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(mode)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(path)
        .with_context(|| format!("create {}", path.display()))?;
    f.set_permissions(std::fs::Permissions::from_mode(mode))?;
    f.write_all(bytes).with_context(|| format!("write {}", path.display()))?;
    f.sync_all()?;
    Ok(())
}

/// fsync every directory under `root` (and `root`).
pub(crate) fn fsync_tree(root: &Path) -> anyhow::Result<()> {
    for entry in walk(root)? {
        if entry.1 {
            std::fs::File::open(&entry.0)?.sync_all()?;
        }
    }
    std::fs::File::open(root)?.sync_all()?;
    Ok(())
}

/// Every path under `root` (not `root`), with "is a directory", sorted.
pub(crate) fn walk(root: &Path) -> anyhow::Result<Vec<(PathBuf, bool)>> {
    let mut out = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(d) = stack.pop() {
        for e in std::fs::read_dir(&d).with_context(|| format!("read {}", d.display()))? {
            let e = e?;
            let ft = e.file_type()?;
            if ft.is_dir() {
                stack.push(e.path());
            }
            out.push((e.path(), ft.is_dir()));
        }
    }
    out.sort();
    Ok(out)
}

/// SHA-256 over every file under `root` except `skip` (relative path and
/// bytes, sorted), and the sorted relative paths.
pub(crate) fn tree_digest(root: &Path, skip: &[&str]) -> anyhow::Result<(String, Vec<String>)> {
    let mut h = Sha256::new();
    let mut names = Vec::new();
    for (p, is_dir) in walk(root)? {
        if is_dir {
            continue;
        }
        let rel = p.strip_prefix(root).unwrap_or(&p).to_string_lossy().to_string();
        if skip.contains(&rel.as_str()) {
            continue;
        }
        let bytes = std::fs::read(&p).with_context(|| format!("read {}", p.display()))?;
        h.update((rel.len() as u64).to_be_bytes());
        h.update(rel.as_bytes());
        h.update((bytes.len() as u64).to_be_bytes());
        h.update(&bytes);
        names.push(rel);
    }
    Ok((h.finalize().iter().map(|b| format!("{b:02x}")).collect(), names))
}

/// Atomically exchange two existing paths (Linux `renameat2`
/// `RENAME_EXCHANGE`).
pub(crate) fn exchange(a: &Path, b: &Path) -> anyhow::Result<()> {
    rename2(a, b, libc::RENAME_EXCHANGE)
}

/// Rename `a` to `b`, failing if `b` exists (`RENAME_NOREPLACE`).
pub(crate) fn rename_noreplace(a: &Path, b: &Path) -> anyhow::Result<()> {
    rename2(a, b, libc::RENAME_NOREPLACE)
}

fn rename2(a: &Path, b: &Path, flags: libc::c_uint) -> anyhow::Result<()> {
    use std::os::unix::ffi::OsStrExt;
    let ca = std::ffi::CString::new(a.as_os_str().as_bytes())?;
    let cb = std::ffi::CString::new(b.as_os_str().as_bytes())?;
    // SAFETY: two NUL-terminated paths, AT_FDCWD.
    let r = unsafe { libc::renameat2(libc::AT_FDCWD, ca.as_ptr(), libc::AT_FDCWD, cb.as_ptr(), flags) };
    if r != 0 {
        return Err(std::io::Error::last_os_error()).with_context(|| format!("rename {} to {}", a.display(), b.display()));
    }
    Ok(())
}

/// Whether `dir` is missing or an empty directory.
pub(crate) fn absent_or_empty(dir: &Path) -> anyhow::Result<bool> {
    match std::fs::symlink_metadata(dir) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(true),
        Err(e) => Err(e).with_context(|| format!("stat {}", dir.display())),
        Ok(m) if !m.is_dir() => anyhow::bail!("{} is not a directory", dir.display()),
        Ok(_) => Ok(std::fs::read_dir(dir)?.next().is_none()),
    }
}
