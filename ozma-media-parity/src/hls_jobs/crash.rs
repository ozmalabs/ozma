// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Linux integration-test fault injection. The only child is this same test executable.
use super::*;
use std::io::{Read, Write};
use std::os::fd::{AsFd, OwnedFd};
use std::os::unix::fs::MetadataExt;
use std::os::unix::net::UnixStream;
use std::os::unix::process::ExitStatusExt;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

pub(super) fn channel() -> Result<UnixStream> {
    Ok(UnixStream::from(
        std::io::stdin().as_fd().try_clone_to_owned()?,
    ))
}

fn checkpoint(boundary: Boundary) -> Result<()> {
    if boundary == Boundary::Staged {
        return Ok(());
    }
    let mut socket = channel()?;
    socket.set_read_timeout(Some(Duration::from_secs(30)))?;
    socket.write_all(if boundary == Boundary::BeforeCommit {
        b"B"
    } else {
        b"A"
    })?;
    let mut command = [0];
    socket.read_exact(&mut command)?;
    if boundary == Boundary::BeforeCommit && command == *b"C" {
        Ok(())
    } else {
        Err(Failure::Denied)
    }
}

/// Entry point for the exact child test. No arguments, environment paths or
/// serialized grants: authenticate the inherited socket before opening any data.
#[doc(hidden)]
pub async fn publication_child() -> Result<()> {
    let (root, mut socket) = child_context()?;
    publish(root, &mut socket).await
}

pub(super) fn child_context() -> Result<(PathBuf, UnixStream)> {
    let socket = channel()?;
    socket.set_nonblocking(true)?;
    let peer = tokio::net::UnixStream::from_std(socket.try_clone()?)?;
    let parent = peer.peer_cred()?.pid().ok_or(Failure::Denied)?;
    drop(peer);
    socket.set_nonblocking(false)?;
    let root = std::env::current_dir()?;
    let info = root.symlink_metadata()?;
    let prefix = format!("ozma-hls-{parent}-");
    let suffix = root
        .file_name()
        .and_then(|s| s.to_str())
        .and_then(|s| s.strip_prefix(&prefix));
    if parent <= 1
        || fs::read_link(format!("/proc/{parent}/exe"))? != std::env::current_exe()?
        || !suffix.is_some_and(|s| s.parse::<u64>().is_ok())
        || info.mode() & 0o077 != 0
    {
        return Err(Failure::Denied);
    }
    socket.set_read_timeout(Some(Duration::from_secs(10)))?;
    Ok((root, socket))
}

async fn publish(root: PathBuf, socket: &mut UnixStream) -> Result<()> {
    let mut request = [0; 40];
    socket.read_exact(&mut request)?;
    let id = i64::from_be_bytes(request[..8].try_into().unwrap());
    let digest: [u8; 32] = request[8..].try_into().unwrap();
    let (grant_id, revision, budget): (u64, u64, u64) = reservations::open(&root)?.query_row(
        "SELECT grant_id,revision,budget FROM reservations WHERE id=? AND source=? AND seal IS NULL",
        rusqlite::params![id, digest], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?;
    if id <= 0 || !(1..=MAX_BYTES).contains(&budget) {
        return Err(Failure::Denied);
    }
    let child = Inner {
        id,
        online: Arc::new(AtomicBool::new(true)),
        package: root.join(format!("{id:032x}")),
        source: Arc::new(Source {
            root: Tree(root, false),
            digest,
        }),
        grant: Grant {
            id: grant_id,
            revision,
            current: Arc::new(Mutex::new(Some(revision))),
            expires: None,
        },
        state: watch::channel(State::Pending).0,
        max_bytes: budget,
    };
    child.prepare(checkpoint).await
}

impl Queue {
    /// Crash a child preparing one reservation on an otherwise idle fixture.
    /// The parent retains the original grant and source through recovery.
    #[doc(hidden)]
    pub async fn kill_publisher(self, grant: &Grant, after_commit: bool) -> Result<Restart> {
        if !grant.active() || !self.jobs.lock().unwrap().is_empty() {
            return Err(Failure::Denied);
        }
        let id = self.reserve(grant)?;
        let (parent, child) = UnixStream::pair()?;
        parent.set_nonblocking(true)?;
        let mut socket = tokio::net::UnixStream::from_std(parent)?;
        let mut process = Command::new(std::env::current_exe()?)
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .current_dir(self.directory())
            .args([
                "--exact",
                "publication_crash_worker",
                "--ignored",
                "--nocapture",
            ])
            .stdin(Stdio::from(OwnedFd::from(child)))
            .kill_on_drop(true)
            .spawn()?;
        let reached = tokio::time::timeout(Duration::from_secs(150), async {
            socket.write_i64(id).await?;
            socket.write_all(&self.source.digest).await?;
            if socket.read_u8().await? != b'B' || !grant.active() {
                return Err(Failure::Denied);
            }
            if after_commit {
                socket.write_u8(b'C').await?;
                if socket.read_u8().await? != b'A' {
                    return Err(Failure::Io);
                }
            }
            Ok(())
        })
        .await;
        process.start_kill()?;
        let status = process.wait().await?;
        reached.map_err(|_| Failure::Timeout)??;
        if status.signal() != Some(libc::SIGKILL) {
            return Err(Failure::Io);
        }
        Ok(self.interrupt().await)
    }
}
