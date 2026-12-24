// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Linux qualification only. Neither child accepts a path or inherits a queue.
use super::*;
use std::io::{Read, Write};
use std::os::fd::OwnedFd;
use std::os::unix::{fs::MetadataExt, net::UnixStream, process::ExitStatusExt};
use std::time::{SystemTime, UNIX_EPOCH};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::process::Child;
use tokio::time::timeout;

/// Only the supervisor owns cleanup. It keeps external authorization evidence,
/// never a Queue, Job, Grant, Source, database connection or Restart.
pub struct Supervisor {
    root: Tree,
    binding: u64,
    source: [u8; 32],
}

#[derive(Clone, Copy)]
pub enum Authorization {
    Current,
    Expired,
    Missing,
}

fn spawn(root: &Tree) -> Result<(Child, tokio::net::UnixStream)> {
    let (parent, child) = UnixStream::pair()?;
    parent.set_nonblocking(true)?;
    let channel = tokio::net::UnixStream::from_std(parent)?;
    let worker = Command::new(std::env::current_exe()?)
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .current_dir(&root.0)
        .args(["--exact", "queue_owner_worker", "--ignored", "--nocapture"])
        .stdin(Stdio::from(OwnedFd::from(child)))
        .stdout(Stdio::null())
        .kill_on_drop(true)
        .spawn()?;
    Ok((worker, channel))
}

fn now() -> Result<u64> {
    Ok(SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| Failure::Denied)?
        .as_secs())
}

impl Supervisor {
    /// Stop the entire owner after one publication and a second verified stage.
    pub async fn kill_owner() -> Result<Self> {
        let root = workspace()?;
        let binding = (1 << 60) | NEXT.fetch_add(1, Ordering::Relaxed);
        let (mut owner, mut channel) = spawn(&root)?;
        let mut source = [0; 32];
        let reached = timeout(Duration::from_secs(300), async {
            channel.write_u8(b'O').await?;
            channel.write_u64(binding).await?;
            channel.write_u64(now()? + 360).await?;
            channel.read_exact(&mut source).await?;
            if channel.read_u8().await? != b'S' {
                return Err(Failure::Io);
            }
            Ok(())
        })
        .await;
        owner.start_kill()?;
        let status = owner.wait().await?;
        reached.map_err(|_| Failure::Timeout)??;
        if status.signal() != Some(libc::SIGKILL) {
            return Err(Failure::Io);
        }
        Ok(Self {
            root,
            binding,
            source,
        })
    }

    pub fn directory(&self) -> &Path {
        &self.root.0
    }

    /// Start a new executable for each discovery. A successful lookup returns
    /// the inode of the segment opened by that process, never a path from IPC.
    pub async fn discover(&mut self, authorization: Authorization) -> Result<Option<u64>> {
        let (mut child, mut channel) = spawn(&self.root)?;
        timeout(Duration::from_secs(30), async {
            let (id, expiry) = match authorization {
                Authorization::Current => (self.binding, now()? + 60),
                Authorization::Missing => (0, 0),
                Authorization::Expired => (self.binding, now()? - 1),
            };
            channel.write_u8(b'R').await?;
            channel.write_u64(id).await?;
            channel.write_u64(expiry).await?;
            channel.write_all(&self.source).await?;
            let result = match channel.read_u8().await? {
                b'P' => Ok(Some(channel.read_u64().await?)),
                b'N' => Ok(None),
                b'I' => Err(Failure::InvalidMedia),
                _ => Err(Failure::Io),
            };
            if !child.wait().await?.success() {
                return Err(Failure::Io);
            }
            result
        })
        .await
        .map_err(|_| Failure::Timeout)?
    }
}

fn staged(point: Boundary) -> Result<()> {
    if point != Boundary::Staged {
        return Err(Failure::Io);
    }
    let mut channel = crash::channel()?;
    channel.set_read_timeout(Some(Duration::from_secs(30)))?;
    channel.write_all(b"S")?;
    // No FFmpeg children are left running. Publication cannot proceed while
    // the supervisor is scheduling SIGKILL, even on an overloaded builder.
    channel.read_exact(&mut [0])?;
    Err(Failure::Interrupted)
}

pub async fn worker() -> Result<()> {
    let (root, mut channel) = crash::child_context()?;
    let mut command = [0];
    channel.read_exact(&mut command)?;
    let mut number = [0; 8];
    channel.read_exact(&mut number)?;
    let id = u64::from_be_bytes(number);
    channel.read_exact(&mut number)?;
    let expiry = UNIX_EPOCH
        .checked_add(Duration::from_secs(u64::from_be_bytes(number)))
        .ok_or(Failure::Denied)?;
    let grant = (id != 0).then(|| Grant {
        id,
        revision: 1,
        current: Arc::new(Mutex::new(Some(1))),
        expires: Some(expiry),
    });
    let tree = Tree(root, false);
    match command[0] {
        b'O' => {
            let queue = Queue::generate(tree, 1, 1, MAX_BYTES).await?;
            let grant = grant.ok_or(Failure::Denied)?;
            queue.submit(&grant)?.wait().await?;
            // Pin the original source outside the SQLite database before loss.
            channel.write_all(&queue.source.digest)?;
            queue.submit_with(&Grant::issue(), staged)?.wait().await?;
            Err(Failure::Io)
        }
        b'R' => {
            let mut digest = [0; 32];
            channel.read_exact(&mut digest)?;
            let source = Arc::new(Source { root: tree, digest });
            let queue = match reservations::reconcile(source, 1, 1, MAX_BYTES, grant.as_slice()) {
                Err(Failure::InvalidMedia) => {
                    channel.write_all(b"I")?;
                    return Ok(());
                }
                result => result?,
            };
            match grant.as_ref().and_then(|g| queue.published(g).ok()) {
                Some(job) => {
                    let package = job.wait().await?;
                    let segment = package.join("720p/segment_00000.ts");
                    let bytes = fs::read(&segment)?;
                    if bytes.is_empty() || !bytes.chunks(188).all(|packet| packet[0] == 0x47) {
                        return Err(Failure::InvalidMedia);
                    }
                    channel.write_all(b"P")?;
                    channel.write_all(&fs::metadata(segment)?.ino().to_be_bytes())?;
                }
                None => channel.write_all(b"N")?,
            };
            Ok(())
        }
        _ => Err(Failure::Denied),
    }
}
