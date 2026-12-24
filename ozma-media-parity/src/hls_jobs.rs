// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Offline HLS preparation. Each queue owns one synthetic source and fixed CPU profile.
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::fs::{self, DirBuilder, Permissions};
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;
use tokio::process::Command;
use tokio::sync::{watch, Semaphore};
use tokio::time::{interval, sleep};

const MAX_BYTES: u64 = 16 << 20;
static NEXT: AtomicU64 = AtomicU64::new(1);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Failure {
    InvalidLimits,
    Full,
    Cancelled,
    Denied,
    Timeout,
    TooLarge,
    Io,
    Encoder,
    InvalidMedia,
}

impl From<std::io::Error> for Failure {
    fn from(_: std::io::Error) -> Self {
        Self::Io
    }
}

type Result<T> = std::result::Result<T, Failure>;

/// Each issuance is a distinct viewer/offer binding. Clones share revocation.
#[derive(Clone)]
pub struct Grant(Arc<Mutex<bool>>);

impl Grant {
    pub fn issue() -> Self {
        Self(Arc::new(Mutex::new(true)))
    }

    pub fn revoke(&self) {
        *self.0.lock().unwrap() = false;
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    Pending,
    Encoding,
    Verifying,
    Cancelling,
    Failed(Failure),
    Ready,
}

struct Tree(PathBuf);

impl Drop for Tree {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn private_dir(path: &Path) -> std::io::Result<()> {
    DirBuilder::new().mode(0o700).create(path)
}

fn workspace() -> Result<Tree> {
    let base = std::env::temp_dir().canonicalize()?;
    for _ in 0..32 {
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        let path = base.join(format!("ozma-hls-{}-{id}", std::process::id()));
        match private_dir(&path) {
            Ok(()) => return Ok(Tree(path)),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e.into()),
        }
    }
    Err(Failure::Io)
}

struct Source {
    root: Tree,
    digest: [u8; 32],
}

fn digest(path: &Path) -> Result<[u8; 32]> {
    let info = path.symlink_metadata()?;
    if !info.is_file() || info.len() == 0 || info.len() > MAX_BYTES {
        return Err(Failure::InvalidMedia);
    }
    Ok(Sha256::digest(fs::read(path)?).into())
}

fn ffmpeg(dir: &Path) -> Command {
    let mut cmd = Command::new("ffmpeg");
    cmd.env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .current_dir(dir)
        .kill_on_drop(true)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .args(["-nostdin", "-v", "error", "-xerror"]);
    cmd
}

/// The number admitted includes jobs waiting for an encoder and jobs using one.
pub struct Queue {
    source: Arc<Source>,
    workers: Arc<Semaphore>,
    jobs: Mutex<HashMap<usize, Weak<Inner>>>,
    capacity: usize,
    max_bytes: u64,
}

impl Queue {
    pub async fn synthetic(workers: usize, capacity: usize, max_bytes: u64) -> Result<Self> {
        if !(1..=4).contains(&workers)
            || !(workers..=128).contains(&capacity)
            || !(1..=MAX_BYTES).contains(&max_bytes)
        {
            return Err(Failure::InvalidLimits);
        }
        let root = workspace()?;
        let mut child = ffmpeg(&root.0)
            .args([
                "-f",
                "lavfi",
                "-i",
                "testsrc2=size=1280x720:rate=24",
                "-f",
                "lavfi",
                "-i",
                "sine=frequency=440:sample_rate=48000",
                "-t",
                "4",
                "-c:v",
                "libx264",
                "-threads",
                "2",
                "-preset",
                "ultrafast",
                "-c:a",
                "aac",
                "synthetic.mp4",
            ])
            .spawn()?;
        match tokio::time::timeout(Duration::from_secs(30), child.wait()).await {
            Ok(result) if result.as_ref().is_ok_and(|status| status.success()) => (),
            Ok(_) => return Err(Failure::Encoder),
            Err(_) => {
                child.kill().await?;
                return Err(Failure::Timeout);
            }
        }
        let source = root.0.join("synthetic.mp4");
        fs::set_permissions(&source, Permissions::from_mode(0o600))?;
        let digest = tokio::task::spawn_blocking(move || digest(&source))
            .await
            .map_err(|_| Failure::Io)??;
        Ok(Self {
            source: Arc::new(Source { root, digest }),
            workers: Arc::new(Semaphore::new(workers)),
            jobs: Mutex::default(),
            capacity,
            max_bytes,
        })
    }

    pub fn directory(&self) -> &Path {
        &self.source.root.0
    }

    /// Call from a Tokio runtime. Retaining a handle keeps a ready package reusable.
    pub fn submit(&self, grant: &Grant) -> Result<Job> {
        let mut jobs = self.jobs.lock().unwrap();
        if !*grant.0.lock().unwrap() {
            return Err(Failure::Denied);
        }
        // The job holds the allocation alive, so a new grant cannot alias a live key.
        let key = Arc::as_ptr(&grant.0) as usize;
        jobs.retain(|_, weak| {
            weak.upgrade()
                .is_some_and(|job| !matches!(*job.state.borrow(), State::Failed(_)))
        });
        if let Some(inner) = jobs.get(&key).and_then(Weak::upgrade) {
            return Ok(Job(inner));
        }
        let active = jobs
            .values()
            .filter_map(Weak::upgrade)
            .filter(|job| *job.state.borrow() != State::Ready)
            .count();
        if active >= self.capacity || jobs.len() >= 128 {
            return Err(Failure::Full);
        }
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        let inner = Arc::new(Inner {
            package: Tree(self.directory().join(format!("{id:032x}"))),
            source: self.source.clone(),
            grant: grant.clone(),
            state: watch::channel(State::Pending).0,
            max_bytes: self.max_bytes,
        });
        jobs.insert(key, Arc::downgrade(&inner));
        tokio::spawn(inner.clone().run(self.workers.clone()));
        Ok(Job(inner))
    }
}

struct Inner {
    package: Tree,
    source: Arc<Source>,
    grant: Grant,
    state: watch::Sender<State>,
    max_bytes: u64,
}

#[derive(Clone)]
pub struct Job(Arc<Inner>);

impl Job {
    pub fn subscribe(&self) -> watch::Receiver<State> {
        self.0.state.subscribe()
    }

    pub fn same_job(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }

    pub fn cancel(&self) -> bool {
        self.0.state.send_if_modified(|s| match s {
            State::Pending | State::Encoding | State::Verifying => {
                *s = State::Cancelling;
                true
            }
            _ => false,
        })
    }

    /// Keep the handle alive while consuming the path.
    pub async fn wait(&self) -> Result<&Path> {
        let mut rx = self.subscribe();
        let state = *rx
            .wait_for(|s| matches!(s, State::Failed(_) | State::Ready))
            .await
            .unwrap();
        match state {
            State::Failed(error) => Err(error),
            State::Ready if *self.0.grant.0.lock().unwrap() => Ok(&self.0.package.0),
            _ => Err(Failure::Denied),
        }
    }
}

impl Inner {
    async fn check_source(&self) -> Result<()> {
        let path = self.source.root.0.join("synthetic.mp4");
        let actual = tokio::task::spawn_blocking(move || digest(&path))
            .await
            .map_err(|_| Failure::Io)??;
        if actual != self.source.digest {
            return Err(Failure::InvalidMedia);
        }
        Ok(())
    }

    async fn run(self: Arc<Self>, workers: Arc<Semaphore>) {
        let mut rx = self.state.subscribe();
        let permit = tokio::select! {
            biased;
            _ = rx.wait_for(|s| *s == State::Cancelling) => None,
            permit = workers.acquire() => Some(permit.unwrap()),
        };
        let result = match permit {
            Some(_permit) => self.prepare().await,
            None => Err(Failure::Cancelled),
        };
        if let Err(error) = result {
            self.state.send_modify(|s| {
                *s = State::Failed(if *s == State::Cancelling {
                    Failure::Cancelled
                } else {
                    error
                });
            });
        }
    }

    async fn prepare(&self) -> Result<()> {
        if !*self.grant.0.lock().unwrap() {
            return Err(Failure::Denied);
        }
        self.check_source().await?;
        let stage = self.package.0.with_extension("building");
        private_dir(&stage)?;
        let stage = Tree(stage);
        let source = self.source.root.0.join("synthetic.mp4");
        let mut encode = ffmpeg(&stage.0);
        encode.args(["-protocol_whitelist", "file", "-f", "mov", "-i"]).arg(&source).args([
            "-filter_complex", "[0:v:0]split=1[vsrc0];[vsrc0]scale=-2:720:force_original_aspect_ratio=decrease:force_divisible_by=2,setsar=1[vout0]",
            "-map", "[vout0]", "-map", "0:1", "-c:v", "libx264", "-preset", "veryfast",
            "-sc_threshold", "0", "-pix_fmt", "yuv420p", "-force_key_frames", "expr:gte(t,n_forced*2)",
            "-b:v:0", "2800000", "-maxrate:v:0", "3024000", "-bufsize:v:0", "5600000",
            "-b:a:0", "128000", "-c:a", "aac", "-ar", "48000", "-ac", "2",
            "-f", "hls", "-hls_time", "2", "-hls_playlist_type", "vod", "-hls_flags", "independent_segments",
            "-master_pl_name", "master.m3u8", "-var_stream_map", "v:0,a:0,name:720p",
            "-hls_segment_filename", "%v/segment_%05d.ts", "%v/index.m3u8",
        ]);
        self.process(encode, State::Encoding, &stage.0).await?;
        verify(&stage.0, self.max_bytes)?;
        let mut decode = ffmpeg(&stage.0);
        decode.args([
            "-protocol_whitelist",
            "file",
            "-i",
            "master.m3u8",
            "-map",
            "0:v:0",
            "-map",
            "0:a:0",
            "-f",
            "null",
            "-",
        ]);
        self.process(decode, State::Verifying, &stage.0).await?;
        self.check_source().await?;
        // Serialize revocation and cancellation with the rename, with no await between.
        let active = self.grant.0.lock().unwrap();
        if !*active {
            return Err(Failure::Denied);
        }
        let mut result = Err(Failure::Cancelled);
        self.state.send_if_modified(|s| {
            if *s == State::Cancelling {
                return false;
            }
            result = fs::rename(&stage.0, &self.package.0).map_err(Failure::from);
            if result.is_ok() {
                *s = State::Ready;
            }
            result.is_ok()
        });
        result
    }

    async fn process(&self, mut cmd: Command, state: State, stage: &Path) -> Result<()> {
        if *self.state.borrow() == State::Cancelling {
            return Err(Failure::Cancelled);
        }
        let mut child = cmd.spawn()?;
        self.state.send_if_modified(|s| {
            if *s == State::Cancelling {
                return false;
            }
            *s = state;
            true
        });
        let mut rx = self.state.subscribe();
        let mut tick = interval(Duration::from_millis(50));
        let deadline = sleep(Duration::from_secs(60));
        tokio::pin!(deadline);
        let error = loop {
            tokio::select! {
                _ = rx.wait_for(|s| *s == State::Cancelling) => break Failure::Cancelled,
                _ = &mut deadline => break Failure::Timeout,
                _ = tick.tick() => if let Err(e) = check_size(stage, self.max_bytes) { break e; },
                status = child.wait() => return if status?.success() { Ok(()) } else { Err(Failure::Encoder) },
            }
        };
        child.kill().await?;
        Err(error)
    }
}

fn check_size(stage: &Path, max: u64) -> Result<()> {
    let mut total = 0;
    for dir in [stage.to_owned(), stage.join("720p")] {
        if !dir.exists() {
            continue;
        }
        for entry in fs::read_dir(dir)? {
            let entry = entry?;
            let info = match entry.metadata() {
                Ok(info) => info,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue, // muxer rename
                Err(e) => return Err(e.into()),
            };
            if info.is_file() {
                total += info.len();
                if total > max {
                    return Err(Failure::TooLarge);
                }
            }
        }
    }
    Ok(())
}

fn verify(stage: &Path, max: u64) -> Result<()> {
    check_size(stage, max)?;
    let variant = stage.join("720p");
    fs::set_permissions(&variant, Permissions::from_mode(0o700))?;
    for (dir, files) in [(stage, 2), (variant.as_path(), 3)] {
        if fs::read_dir(dir)?.count() != files {
            return Err(Failure::InvalidMedia);
        }
    }
    for name in [
        "master.m3u8",
        "720p/index.m3u8",
        "720p/segment_00000.ts",
        "720p/segment_00001.ts",
    ] {
        let path = stage.join(name);
        let info = path.symlink_metadata()?;
        if !info.is_file() || info.len() == 0 || (name.ends_with(".ts") && info.len() % 188 != 0) {
            return Err(Failure::InvalidMedia);
        }
        fs::set_permissions(path, Permissions::from_mode(0o600))?;
    }
    let master = fs::read_to_string(stage.join("master.m3u8"))?;
    let index = fs::read_to_string(variant.join("index.m3u8"))?;
    fn uris(text: &str) -> Vec<&str> {
        text.lines()
            .filter(|s| !s.starts_with('#') && !s.is_empty())
            .collect()
    }
    if !master.starts_with("#EXTM3U")
        || !master.contains("RESOLUTION=1280x720")
        || uris(&master) != ["720p/index.m3u8"]
        || !index.starts_with("#EXTM3U")
        || !index.contains("#EXT-X-INDEPENDENT-SEGMENTS")
        || !index.trim_end().ends_with("#EXT-X-ENDLIST")
        || index.matches("#EXTINF:2.000000,").count() != 2
        || uris(&index) != ["segment_00000.ts", "segment_00001.ts"]
    {
        return Err(Failure::InvalidMedia);
    }
    Ok(())
}
