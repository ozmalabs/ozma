// SPDX-License-Identifier: AGPL-3.0-only
//! X11 screen capture through ffmpeg's `x11grab` input.
//!
//! This is the fallback for a desktop session that has a real X11 display but
//! no XDG Desktop Portal ScreenCast flow (or whose compositor exposes the
//! screen only through X11, not PipeWire):
//!
//! ```text
//! X11 display -> ffmpeg -f x11grab -> rawvideo rgb24 -> CaptureSource
//! ```
//!
//! ffmpeg grabs the configured X11 display, optionally offset by `+x,y`, and
//! writes packed RGB24 frames to stdout. The provider reads exactly
//! `width * height * 3` bytes per frame at FFmpeg's configured input rate,
//! and returns typed errors for a missing display, a spawn failure, a
//! truncated frame, or a clean end of stream.
//!
//! ## Configuration, not probing
//!
//! An X11 display is profile configuration, never something a hardware/VM node
//! should discover implicitly. [`X11CaptureProvider::enumerate`] validates the
//! configured display string and advertises one capability; it does not open an
//! X connection, run `xdpyinfo`, or spawn ffmpeg. An empty display is invalid
//! configuration, and a display that does not exist surfaces at open/first-frame
//! time as a typed capture error instead of silently selecting some other
//! screen.
//!
//! ## Testability
//!
//! Process/read I/O goes through [`X11Spawner`]/[`X11Child`]. The default suite
//! injects a cursor-backed fake child, so it needs neither ffmpeg nor an X
//! server. The real test is `#[ignore]`d and gated by `OZMA_X11_TEST=1`.

use std::io;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use ozma_media::{CaptureSource, Frame, FrameFormat, MediaError, PixelFormat};
use ozma_protocol::{codes, ApiError, CaptureCapability, CaptureKind};
use tokio::io::AsyncReadExt;
use tokio::process::Command;

use crate::provider::{monotonic_pts, next_sequence, CaptureProvider};

/// Default source id (`x11`).
pub const X11_DEFAULT_ID: &str = "x11";

/// Default human-readable source name.
pub const X11_DEFAULT_NAME: &str = "X11 display";

/// Default ffmpeg executable (resolved through `PATH`).
pub const X11_DEFAULT_FFMPEG_BIN: &str = "ffmpeg";

/// Default advertised width.
pub const X11_DEFAULT_WIDTH: u32 = 1920;

/// Default advertised height.
pub const X11_DEFAULT_HEIGHT: u32 = 1080;

/// Default frame rate.
pub const X11_DEFAULT_FPS: u32 = 30;

/// Default bound on spawning ffmpeg and receiving the first frame.
pub const X11_DEFAULT_CONNECT_TIMEOUT: Duration = Duration::from_secs(5);

/// Largest width or height this provider accepts.
///
/// This is an allocation sanity bound, not a product limit.
pub const MAX_X11_DIMENSION: u32 = 16_384;

/// Largest frame rate this provider accepts.
pub const MAX_X11_FPS: u32 = 240;

/// Upper bound on the retained ffmpeg stderr tail.
pub const X11_MAX_STDERR_BYTES: usize = 4_096;

/// Configuration for [`X11CaptureProvider`] and [`X11CaptureSource`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct X11CaptureConfig {
    /// Stable capture source id.
    pub id: String,
    /// Human-readable display name.
    pub name: String,
    /// X11 display (`:0`, `:0.0`, or `host:10.0`). Required.
    pub display: String,
    /// X offset inside the display.
    pub x: u32,
    /// Y offset inside the display.
    pub y: u32,
    /// Output width requested from ffmpeg.
    pub width: u32,
    /// Output height requested from ffmpeg.
    pub height: u32,
    /// Output frame rate (non-zero).
    pub fps: u32,
    /// Try continuous native Linux capture and limit probing on x11grab fallback.
    pub fast_start: bool,
    /// Experimental: rebase late 60 Hz reads on dispatch instead of completion.
    pub resume_on_dispatch: bool,
    /// Reuse identical adjacent BGRX rows within a single native read only.
    pub reuse_rgb_rows: bool,
    /// Opt in to Linux MIT-SHM 1.2 reads and count successful transfers.
    pub shm_reads: Option<ShmReads>,
    /// ffmpeg executable (a bare `ffmpeg` uses `PATH`).
    pub ffmpeg_bin: PathBuf,
    /// Bound on spawning ffmpeg and receiving the first frame.
    pub connect_timeout: Duration,
}

/// Shared counter for a single configured MIT-SHM source.
#[derive(Debug, Clone, Default)]
pub struct ShmReads(std::sync::Arc<std::sync::atomic::AtomicU64>);
impl PartialEq for ShmReads {
    fn eq(&self, other: &Self) -> bool {
        std::sync::Arc::ptr_eq(&self.0, &other.0)
    }
}
impl Eq for ShmReads {}
impl ShmReads {
    /// Count completed server transfers, including any later discarded by capture.
    pub fn count(&self) -> u64 {
        self.0.load(std::sync::atomic::Ordering::Relaxed)
    }
}

impl Default for X11CaptureConfig {
    fn default() -> Self {
        Self::new(String::new())
    }
}

impl X11CaptureConfig {
    /// Configuration for one X11 display, with the desktop defaults.
    ///
    /// An empty display is deliberately invalid: callers must name the display
    /// they intend to capture instead of inheriting whatever `DISPLAY` happens
    /// to be set in the node's environment.
    pub fn new(display: impl Into<String>) -> Self {
        Self {
            id: X11_DEFAULT_ID.to_owned(),
            name: X11_DEFAULT_NAME.to_owned(),
            display: display.into(),
            x: 0,
            y: 0,
            width: X11_DEFAULT_WIDTH,
            height: X11_DEFAULT_HEIGHT,
            fps: X11_DEFAULT_FPS,
            fast_start: false,
            resume_on_dispatch: false,
            reuse_rgb_rows: false,
            shm_reads: None,
            ffmpeg_bin: PathBuf::from(X11_DEFAULT_FFMPEG_BIN),
            connect_timeout: X11_DEFAULT_CONNECT_TIMEOUT,
        }
    }

    /// Override the advertised id and name.
    pub fn with_identity(mut self, id: impl Into<String>, name: impl Into<String>) -> Self {
        self.id = id.into();
        self.name = name.into();
        self
    }

    /// Offset the grab inside the display.
    pub fn with_offset(mut self, x: u32, y: u32) -> Self {
        self.x = x;
        self.y = y;
        self
    }

    /// Override the requested geometry.
    pub fn with_dimensions(mut self, width: u32, height: u32) -> Self {
        self.width = width;
        self.height = height;
        self
    }

    /// Override the frame rate.
    pub fn with_fps(mut self, fps: u32) -> Self {
        self.fps = fps;
        self
    }

    /// Override the ffmpeg executable.
    pub fn with_ffmpeg_bin(mut self, bin: impl Into<PathBuf>) -> Self {
        self.ffmpeg_bin = bin.into();
        self
    }

    /// Override the startup/first-frame timeout.
    pub fn with_connect_timeout(mut self, timeout: Duration) -> Self {
        self.connect_timeout = timeout;
        self
    }

    /// ffmpeg's x11grab input argument: `<display>+x,y`.
    pub fn input(&self) -> String {
        format!("{}+{},{}", self.display, self.x, self.y)
    }

    /// Bytes in one packed RGB24 frame, or `None` when the geometry overflows.
    pub fn frame_len(&self) -> Option<usize> {
        u64::from(self.width)
            .checked_mul(u64::from(self.height))
            .and_then(|pixels| pixels.checked_mul(3))
            .and_then(|bytes| usize::try_from(bytes).ok())
    }

    /// Reject configuration that ffmpeg or the frame reader cannot honour.
    pub fn validate(&self) -> Result<(), ApiError> {
        if self.display.is_empty() {
            return Err(ApiError::new(
                codes::INVALID_REQUEST,
                "The X11 capture source requires an explicit display such as `:0`.",
            )
            .with_remediation(
                "Pass the X display (`:0`, `:0.0`, or `host:10.0`) in the node configuration.",
            ));
        }
        if self.display.trim() != self.display
            || self
                .display
                .chars()
                .any(|character| character.is_whitespace() || character.is_control())
        {
            return Err(ApiError::invalid(
                "The X11 display must not contain whitespace or control characters.",
            ));
        }
        if self.display.starts_with('-') {
            return Err(ApiError::invalid(
                "The X11 display must not start with `-` (it would be parsed as an ffmpeg option).",
            ));
        }
        if self.display.contains('+') {
            return Err(ApiError::invalid(
                "The X11 display must not include the `+x,y` region offset; use with_offset().",
            ));
        }
        if self.id.trim().is_empty() {
            return Err(ApiError::invalid(
                "The X11 capture source requires a non-empty id.",
            ));
        }
        if self.name.trim().is_empty() {
            return Err(ApiError::invalid(
                "The X11 capture source requires a non-empty name.",
            ));
        }
        if self.width == 0 || self.height == 0 {
            return Err(ApiError::invalid(
                "X11 capture dimensions must be non-zero.",
            ));
        }
        if self.width > MAX_X11_DIMENSION || self.height > MAX_X11_DIMENSION {
            return Err(ApiError::invalid(format!(
                "X11 capture dimensions {}x{} exceed the {MAX_X11_DIMENSION}-pixel bound.",
                self.width, self.height
            )));
        }
        if self.frame_len().is_none() {
            return Err(ApiError::invalid(
                "X11 capture dimensions overflow the RGB24 frame size.",
            ));
        }
        if self.fps == 0 {
            return Err(ApiError::invalid(
                "The X11 capture source requires a non-zero frame rate.",
            ));
        }
        if self.fps > MAX_X11_FPS {
            return Err(ApiError::invalid(format!(
                "The X11 capture source accepts at most {MAX_X11_FPS} fps (requested {}).",
                self.fps
            )));
        }
        if self.ffmpeg_bin.as_os_str().is_empty()
            || self.ffmpeg_bin.to_string_lossy().trim().is_empty()
        {
            return Err(ApiError::invalid(
                "The X11 capture source requires a non-empty ffmpeg path.",
            ));
        }
        if self.connect_timeout.is_zero() {
            return Err(ApiError::invalid(
                "The X11 capture connect timeout must be greater than zero.",
            ));
        }
        Ok(())
    }
}

/// Build the exact ffmpeg argument vector for one X11 capture.
///
/// ```text
/// ffmpeg -hide_banner -loglevel error -fflags nobuffer -f x11grab
///        -framerate fps -i <display>+x,y
///        -pix_fmt rgb24 -f rawvideo -s WxH -fps_mode passthrough -threads:v 1 -
/// ```
///
/// The `+x,y` suffix is part of x11grab's input grammar. `-s WxH` scales to
/// the geometry the provider reads, and `-` writes raw frames to stdout.
/// `-fflags nobuffer` reduces input buffering. `-framerate fps` sets the input
/// rate, and passthrough avoids synthesizing duplicate frames after a stall.
pub fn x11grab_argv(config: &X11CaptureConfig) -> Vec<String> {
    vec![
        config.ffmpeg_bin.to_string_lossy().into_owned(),
        "-hide_banner".to_owned(),
        "-loglevel".to_owned(),
        "error".to_owned(),
        // nobuffer discards packets consumed during FFmpeg stream analysis.
        // X11 supplies a raw format and explicit frame rate at open.
        if config.fast_start {
            "-probesize"
        } else {
            "-fflags"
        }
        .to_owned(),
        if config.fast_start { "32" } else { "nobuffer" }.to_owned(),
        "-f".to_owned(),
        "x11grab".to_owned(),
        "-framerate".to_owned(),
        config.fps.to_string(),
        "-i".to_owned(),
        config.input(),
        "-pix_fmt".to_owned(),
        PixelFormat::Rgb24.as_str().to_owned(),
        "-f".to_owned(),
        "rawvideo".to_owned(),
        "-s".to_owned(),
        format!("{}x{}", config.width, config.height),
        "-fps_mode".to_owned(),
        "passthrough".to_owned(),
        // Raw RGB needs no compression. Frame threading can queue a full
        // frame before writing it to the pipe.
        "-threads:v".to_owned(),
        "1".to_owned(),
        "-".to_owned(),
    ]
}

/// Alias matching the other ffmpeg-backed providers' argv helper name.
pub fn ffmpeg_argv(config: &X11CaptureConfig) -> Vec<String> {
    x11grab_argv(config)
}

/// A spawnable ffmpeg child whose stdout is the raw-frame stream.
#[async_trait]
pub trait X11Child: Send {
    /// Read up to `buffer.len()` bytes. `Ok(0)` is end of stream.
    async fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize>;

    /// Terminate the child. Best effort; `wait` still reaps it.
    async fn kill(&mut self) -> io::Result<()>;

    /// Reap the child and return its exit code.
    async fn wait(&mut self) -> io::Result<Option<i32>>;

    /// Bounded tail of stderr, if the backend retains one.
    fn stderr_tail(&self) -> Option<String> {
        None
    }
}

/// Injectable process factory for [`X11CaptureSource`].
#[async_trait]
pub trait X11Spawner: Send + Sync {
    /// Spawn ffmpeg with `argv` and return its raw-frame child.
    async fn spawn(&self, argv: &[String]) -> io::Result<Box<dyn X11Child>>;
}

/// Production [`X11Spawner`] backed by [`tokio::process`].
#[derive(Debug, Default, Clone, Copy)]
pub struct ProcessX11Spawner;

impl ProcessX11Spawner {
    /// A stateless spawner.
    pub fn new() -> Self {
        Self
    }
}

#[async_trait]
impl X11Spawner for ProcessX11Spawner {
    async fn spawn(&self, argv: &[String]) -> io::Result<Box<dyn X11Child>> {
        let (program, args) = argv.split_first().ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidInput, "empty ffmpeg command argv")
        })?;

        let mut child = Command::new(program)
            .args(args)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .kill_on_drop(true)
            .spawn()?;

        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| io::Error::other("ffmpeg did not expose stdout"))?;
        let stderr = child
            .stderr
            .take()
            .ok_or_else(|| io::Error::other("ffmpeg did not expose stderr"))?;
        let stderr_buffer = Arc::new(Mutex::new(Vec::new()));
        let stderr_task = tokio::spawn(drain_stderr(stderr, Arc::clone(&stderr_buffer)));

        Ok(Box::new(ProcessX11Child {
            child,
            stdout,
            stderr_buffer,
            stderr_task: Some(stderr_task),
        }))
    }
}

/// The real ffmpeg child.
struct ProcessX11Child {
    child: tokio::process::Child,
    stdout: tokio::process::ChildStdout,
    stderr_buffer: Arc<Mutex<Vec<u8>>>,
    stderr_task: Option<tokio::task::JoinHandle<()>>,
}

#[async_trait]
impl X11Child for ProcessX11Child {
    async fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        self.stdout.read(buffer).await
    }

    async fn kill(&mut self) -> io::Result<()> {
        match self.child.kill().await {
            Ok(()) => Ok(()),
            // The child may have exited between the last read and stop.
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::InvalidInput | io::ErrorKind::NotFound
                ) =>
            {
                Ok(())
            }
            Err(error) => Err(error),
        }
    }

    async fn wait(&mut self) -> io::Result<Option<i32>> {
        let status = self.child.wait().await?;
        if let Some(mut task) = self.stderr_task.take() {
            // The pipe closes when the child exits; a grandchild that inherited
            // stderr must not be able to hold shutdown.
            if tokio::time::timeout(Duration::from_millis(250), &mut task)
                .await
                .is_err()
            {
                task.abort();
            }
        }
        Ok(status.code())
    }

    fn stderr_tail(&self) -> Option<String> {
        let bytes = self
            .stderr_buffer
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if bytes.is_empty() {
            None
        } else {
            Some(String::from_utf8_lossy(&bytes).trim().to_owned())
        }
    }
}

/// Drain ffmpeg stderr into a bounded tail so the pipe never blocks.
async fn drain_stderr(mut stderr: tokio::process::ChildStderr, buffer: Arc<Mutex<Vec<u8>>>) {
    let mut chunk = [0u8; 512];
    loop {
        match stderr.read(&mut chunk).await {
            Ok(0) | Err(_) => break,
            Ok(read) => {
                let mut tail = buffer
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                tail.extend_from_slice(&chunk[..read]);
                let excess = tail.len().saturating_sub(X11_MAX_STDERR_BYTES);
                if excess > 0 {
                    tail.drain(..excess);
                }
            }
        }
    }
}

/// A capture provider that reads an X11 display through ffmpeg's x11grab.
#[derive(Clone, Debug)]
pub struct X11CaptureProvider {
    config: X11CaptureConfig,
}

impl X11CaptureProvider {
    /// Create a provider for `config`.
    pub fn new(config: X11CaptureConfig) -> Self {
        Self { config }
    }

    /// The configuration this provider was built with.
    pub fn config(&self) -> &X11CaptureConfig {
        &self.config
    }

    /// The capability advertised for a valid configuration.
    ///
    /// This never opens an X connection or starts ffmpeg.
    pub fn capability(&self) -> Option<CaptureCapability> {
        if self.config.validate().is_err() {
            return None;
        }
        Some(CaptureCapability {
            id: self.config.id.clone(),
            name: self.config.name.clone(),
            kind: CaptureKind::X11,
            formats: vec![PixelFormat::Rgb24.as_str().to_owned()],
            max_width: self.config.width,
            max_height: self.config.height,
            max_fps: self.config.fps,
            compressed: false,
            hdr: false,
            has_audio: false,
        })
    }
}

impl CaptureProvider for X11CaptureProvider {
    fn kind(&self) -> CaptureKind {
        CaptureKind::X11
    }

    fn enumerate(&self) -> Result<Vec<CaptureCapability>, ApiError> {
        self.config.validate()?;
        Ok(self.capability().into_iter().collect())
    }

    fn open(&self, capability: &CaptureCapability) -> Result<Box<dyn CaptureSource>, ApiError> {
        if capability.kind != CaptureKind::X11 || capability.id != self.config.id {
            return Err(ApiError::new(
                codes::NOT_FOUND,
                format!("X11 capture source `{}` is not available.", capability.id),
            )
            .with_details(capability.id.clone()));
        }

        self.config.validate()?;
        Ok(Box::new(X11CaptureSource::new(self.config.clone())?))
    }
}

#[cfg(target_os = "linux")]
fn next_native_slot(
    due: tokio::time::Instant,
    now: tokio::time::Instant,
    interval: Duration,
    dispatch: Option<tokio::time::Instant>,
) -> tokio::time::Instant {
    if due > now {
        return due;
    }
    // A long read has already consumed a period. Permit one current read,
    // never a burst for the preceding missed periods.
    (dispatch.unwrap_or(now) + interval).max(now)
}

/// Only use the explicitly configured local screen when its geometry and
/// pixel layout match the stream exactly. Other profiles stay on x11grab.
#[cfg(target_os = "linux")]
struct NativeDisplay {
    damage: Option<DamageHistory>,
    transfer: Option<(u64, &'static str)>,
    conn: x11rb::rust_connection::RustConnection,
    index: usize,
    segment: Option<(u32, std::fs::File, Vec<u8>)>,
}

#[cfg(target_os = "linux")]
struct DamageHistory {
    metadata: ozma_media::FrameDamage,
    dense: u8,
    bypass: u8,
    damage: u32,
    region: u32,
    // Cursor-free, private to this live connection. Never shared with another display.
    base: Vec<u8>,
}

#[cfg(target_os = "linux")]
impl DamageHistory {
    fn open(conn: &x11rb::rust_connection::RustConnection, root: u32) -> Option<Self> {
        use x11rb::{
            connection::Connection,
            protocol::{
                damage::{ConnectionExt as _, ReportLevel},
                xfixes::ConnectionExt as _,
            },
        };
        conn.damage_query_version(1, 1).ok()?.reply().ok()?;
        let region = conn.generate_id().ok()?;
        let damage = conn.generate_id().ok()?;
        conn.xfixes_create_region(region, &[]).ok()?.check().ok()?;
        conn.damage_create(damage, root, ReportLevel::NON_EMPTY)
            .ok()?
            .check()
            .ok()?;
        Some(Self {
            metadata: ozma_media::FrameDamage {
                history: Default::default(),
                regions: [None; 3],
            },
            dense: 0,
            bypass: 0,
            damage,
            region,
            base: Vec::new(),
        })
    }

    fn read(
        &mut self,
        conn: &x11rb::rust_connection::RustConnection,
        screen: &x11rb::protocol::xproto::Screen,
        seq: u64,
        force: bool,
    ) -> Option<(Vec<u8>, u64, &'static str)> {
        use x11rb::{
            connection::Connection,
            protocol::{
                damage::ConnectionExt as _,
                xfixes::ConnectionExt as _,
                xproto::{ConnectionExt as _, ImageFormat, Rectangle},
            },
        };
        // Clear before fetching pixels: concurrent drawing remains dirty for
        // the next pass. Use a single bounding rectangle for a coherent read.
        let clear = conn.damage_subtract(self.damage, 0u32, self.region).ok()?;
        let bounds = conn
            .xfixes_fetch_region(self.region)
            .ok()?
            .reply()
            .ok()?
            .extents;
        clear.check().ok()?;
        for _ in 0..8 {
            if conn.poll_for_event().ok()?.is_none() {
                break;
            }
        }
        let full = Rectangle {
            x: 0,
            y: 0,
            width: screen.width_in_pixels,
            height: screen.height_in_pixels,
        };
        let width = usize::from(full.width);
        let area = width * usize::from(full.height);
        let dirty = usize::from(bounds.width) * usize::from(bounds.height);
        self.metadata.regions = [None, self.metadata.regions[2], None];
        let (rect, reason) = if force {
            (full, "admission")
        } else if self.base.is_empty() {
            (full, "full")
        } else if seq.is_multiple_of(120) {
            (full, "periodic")
        } else if dirty == 0 {
            self.dense = 0;
            return Some((self.base.clone(), 0, "unchanged"));
        } else if dirty > area / 2
            || bounds.x < 0
            || bounds.y < 0
            || bounds.x as usize + usize::from(bounds.width) > width
            || bounds.y as usize + usize::from(bounds.height) > usize::from(full.height)
        {
            (full, "full")
        } else {
            (bounds, "region")
        };
        let count = usize::from(rect.width) * usize::from(rect.height);
        if count == area {
            self.metadata.history = Default::default();
            self.metadata.regions = [None; 3];
        } else {
            let x = rect.x as u32;
            let y = rect.y as u32;
            self.metadata.regions[0] =
                Some([x, y, x + u32::from(rect.width), y + u32::from(rect.height)]);
        }
        self.dense = if dirty > area / 2 && !self.base.is_empty() {
            self.dense + 1
        } else {
            0
        };
        let reply = conn
            .get_image(
                ImageFormat::Z_PIXMAP,
                screen.root,
                rect.x,
                rect.y,
                rect.width,
                rect.height,
                u32::MAX,
            )
            .ok()?
            .raw_reply()
            .ok()?;
        let pixels = image_pixels(&reply, count)?;
        if self.dense >= 4 {
            // Drop the baseline while taking ordinary full pictures. The
            // next probe clears accumulated damage and starts with a full read.
            self.dense = 0;
            self.bypass = 60;
            self.base = Vec::new();
            return Some((reply, count as u64, reason));
        }
        if count == area {
            self.base = reply;
        } else {
            let stride = usize::from(rect.width) * 4;
            for (row, src) in pixels.chunks_exact(stride).enumerate() {
                let start = 32 + 4 * ((row + rect.y as usize) * width + rect.x as usize);
                self.base
                    .get_mut(start..start + stride)?
                    .copy_from_slice(src);
            }
        }
        Some((self.base.clone(), count as u64, reason))
    }
}

#[cfg(target_os = "linux")]
fn create_segment(
    conn: &x11rb::rust_connection::RustConnection,
    len: usize,
) -> Option<(u32, std::fs::File, Vec<u8>)> {
    use x11rb::{connection::Connection, protocol::shm::ConnectionExt};
    let version = conn.shm_query_version().ok()?.reply().ok()?;
    if (version.major_version, version.minor_version) < (1, 2) || len > 1920 * 1080 * 4 {
        return None;
    }
    let id = conn.generate_id().ok()?;
    let reply = conn
        .shm_create_segment(id, len as u32, false)
        .ok()?
        .reply()
        .ok()?;
    let file = std::fs::File::from(reply.shm_fd);
    let meta = file.metadata().ok()?;
    if !meta.is_file() || meta.len() != len as u64 {
        return None;
    }
    Some((id, file, vec![0; len]))
}

#[cfg(target_os = "linux")]
fn image_pixels(reply: &[u8], pixels: usize) -> Option<&[u8]> {
    // Core X11 GetImage: fixed 32-byte header, length in four-byte units
    // in client byte order. The validated visual uses one unit per pixel.
    let header = reply.get(..32)?;
    let units = u32::from_ne_bytes(header[4..8].try_into().ok()?);
    let data = &reply[32..];
    (header[0] == 1
        && header[1] == 24
        && units as usize == pixels
        && data.len() == pixels.checked_mul(4)?)
    .then_some(data)
}

#[cfg(target_os = "linux")]
fn pack_rgb(pixels: &[u8], rgb: &mut [u8], width: usize, reuse: bool) {
    fn pack(src: &[u8], dst: &mut [u8]) {
        for (dst, src) in dst
            .as_chunks_mut::<3>()
            .0
            .iter_mut()
            .zip(src.as_chunks::<4>().0)
        {
            *dst = [src[2], src[1], src[0]];
        }
    }
    if !reuse {
        return pack(pixels, rgb);
    }
    let stride = width * 3;
    let mut previous = None;
    for (i, row) in pixels.chunks_exact(width * 4).enumerate() {
        let offset = i * stride;
        if previous == Some(row) {
            rgb.copy_within(offset - stride..offset, offset);
        } else {
            pack(row, &mut rgb[offset..offset + stride]);
        }
        previous = Some(row);
    }
}

#[cfg(target_os = "linux")]
fn native_rgb(
    config: &X11CaptureConfig,
    existing: Option<NativeDisplay>,
    bgra: bool,
    damage_request: Option<(u64, bool)>,
) -> Option<(NativeDisplay, ozma_media::FrameBuffer, [Instant; 4])> {
    let worker = Instant::now();
    use x11rb::protocol::xfixes::ConnectionExt as _;
    use x11rb::{
        connection::Connection,
        protocol::xproto::{ConnectionExt, ImageFormat, ImageOrder, VisualClass},
    };
    let display = config.display.strip_prefix(':')?;
    if !display
        .split('.')
        .all(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()))
        || display.matches('.').count() > 1
    {
        return None;
    }
    let opening = existing.is_none();
    let NativeDisplay {
        mut damage,
        transfer: _,
        conn,
        index,
        mut segment,
    } = match existing {
        Some(display) => display,
        None => {
            let (conn, index) = x11rb::connect(Some(&config.display)).ok()?;
            conn.xfixes_query_version(2, 0).ok()?.reply().ok()?;
            NativeDisplay {
                damage: None,
                transfer: None,
                conn,
                index,
                segment: None,
            }
        }
    };
    let setup = conn.setup();
    let screen = setup.roots.get(index)?;
    if screen.root_depth != 24
        || setup.image_byte_order != ImageOrder::LSB_FIRST
        || u32::from(screen.width_in_pixels) != config.width
        || u32::from(screen.height_in_pixels) != config.height
        || config.x != 0
        || config.y != 0
        || !setup
            .pixmap_formats
            .iter()
            .any(|f| f.depth == 24 && f.bits_per_pixel == 32)
    {
        return None;
    }
    let visual = screen
        .allowed_depths
        .iter()
        .flat_map(|d| &d.visuals)
        .find(|v| v.visual_id == screen.root_visual)?;
    if visual.class != VisualClass::TRUE_COLOR
        || (visual.red_mask, visual.green_mask, visual.blue_mask) != (0xff0000, 0xff00, 0xff)
    {
        return None;
    }
    let len = config.frame_len()?;
    let mut transfer = None;
    if opening && damage_request.is_some() && bgra && len <= 1920 * 1080 * 3 {
        damage = DamageHistory::open(&conn, screen.root);
    }
    let reconstructed = if let Some((seq, force)) = damage_request {
        if let Some(history) = damage.as_mut().filter(|d| d.bypass > 0) {
            history.bypass -= 1;
            transfer = Some(((len / 3) as u64, if force { "admission" } else { "full" }));
            None
        } else {
            let read = damage
                .as_mut()
                .and_then(|d| d.read(&conn, screen, seq, force));
            if read.is_none() {
                damage = None;
                transfer = Some(((len / 3) as u64, "fallback"));
            }
            read
        }
    } else {
        None
    };
    if opening && config.shm_reads.is_some() {
        segment = create_segment(&conn, (len / 3).checked_mul(4)?);
    }
    let mut reply = Vec::new();
    let pointer;
    let cursor;
    let pixels = if let Some((base, count, reason)) = reconstructed {
        reply = base;
        transfer = Some((count, reason));
        pointer = conn.query_pointer(screen.root).ok()?;
        cursor = conn.xfixes_get_cursor_image().ok()?;
        reply.get(32..)?
    } else if let Some((id, file, buffer)) = &mut segment {
        use std::os::unix::fs::FileExt;
        use x11rb::protocol::shm::ConnectionExt as _;
        let image = conn
            .shm_get_image(
                screen.root,
                0,
                0,
                screen.width_in_pixels,
                screen.height_in_pixels,
                u32::MAX,
                ImageFormat::Z_PIXMAP.into(),
                *id,
                0,
            )
            .ok()?;
        pointer = conn.query_pointer(screen.root).ok()?;
        cursor = conn.xfixes_get_cursor_image().ok()?;
        let image = image.reply().ok()?;
        if image.depth != 24
            || image.visual != screen.root_visual
            || image.size as usize != buffer.len()
        {
            return None;
        }
        // Read only after the X server acknowledges this acquisition. A
        // private copy avoids aliasing a mutable server mapping in Rust.
        file.read_exact_at(buffer, 0).ok()?;
        config
            .shm_reads
            .as_ref()?
            .0
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        buffer.as_slice()
    } else {
        let image = conn
            .get_image(
                ImageFormat::Z_PIXMAP,
                screen.root,
                0,
                0,
                screen.width_in_pixels,
                screen.height_in_pixels,
                u32::MAX,
            )
            .ok()?;
        // GetImageReply::try_parse clones the entire payload. Borrow the cookie's
        // checked reply buffer until RGB packing is complete instead.
        pointer = conn.query_pointer(screen.root).ok()?;
        cursor = conn.xfixes_get_cursor_image().ok()?;
        reply = image.raw_reply().ok()?;
        image_pixels(reply.as_ref(), len / 3)?
    };
    let image_ready = Instant::now();
    let mut rgb = if bgra { Vec::new() } else { vec![0; len] };
    let allocated = Instant::now();
    if !bgra {
        pack_rgb(
            pixels,
            &mut rgb,
            config.width as usize,
            config.reuse_rgb_rows,
        );
    }
    let target = if bgra {
        // The X11 pad byte is unspecified. Make it opaque before exposing
        // the owned reply to a BGRA consumer. Never expose the X11 header.
        let body = reply.get_mut(32..)?;
        for pixel in body.as_chunks_mut::<4>().0 {
            pixel[3] = 255;
        }
        body
    } else {
        rgb.as_mut_slice()
    };
    let packed = Instant::now();
    let pointer = pointer.reply().ok()?;
    let cursor = cursor.reply().ok()?;
    if pointer.same_screen {
        if let Some(history) = &mut damage {
            let x = i32::from(cursor.x) - i32::from(cursor.xhot);
            let y = i32::from(cursor.y) - i32::from(cursor.yhot);
            let right = (x + i32::from(cursor.width)).min(config.width as i32);
            let bottom = (y + i32::from(cursor.height)).min(config.height as i32);
            if right > x.max(0) && bottom > y.max(0) {
                history.metadata.regions[2] = Some([
                    x.max(0) as u32,
                    y.max(0) as u32,
                    right as u32,
                    bottom as u32,
                ]);
            }
        }
        let width = config.width as usize;
        let stride = usize::from(cursor.width);
        if cursor.cursor_image.len() != stride * usize::from(cursor.height) {
            return None;
        }
        // XFixes supplies premultiplied ARGB and a hotspot in screen coordinates.
        for (i, &argb) in cursor.cursor_image.iter().enumerate() {
            let x = i32::from(cursor.x) - i32::from(cursor.xhot) + (i % stride) as i32;
            let y = i32::from(cursor.y) - i32::from(cursor.yhot) + (i / stride) as i32;
            if x < 0 || y < 0 || x >= config.width as i32 || y >= config.height as i32 {
                continue;
            }
            let offset = (if bgra { 4 } else { 3 }) * (y as usize * width + x as usize);
            let [alpha, r, g, b] = argb.to_be_bytes();
            let channels = if bgra { [b, g, r] } else { [r, g, b] };
            for (d, s) in target[offset..offset + 3].iter_mut().zip(channels) {
                *d = s.saturating_add(((u16::from(*d) * u16::from(255 - alpha) + 127) / 255) as u8);
            }
        }
    }
    Some((
        NativeDisplay {
            damage,
            transfer,
            conn,
            index,
            segment,
        },
        if bgra {
            let bytes = ozma_media::FrameBuffer::new(reply).ok()?.into_bytes();
            ozma_media::FrameBuffer::new(bytes.slice(32..)).ok()?
        } else {
            ozma_media::FrameBuffer::new(rgb).ok()?
        },
        [worker, image_ready, allocated, packed],
    ))
}

#[cfg(target_os = "linux")]
fn scheduling() -> Option<[u64; 2]> {
    let line = std::fs::read_to_string("/proc/thread-self/schedstat").ok()?;
    let mut fields = line.split_ascii_whitespace();
    Some([fields.next()?.parse().ok()?, fields.next()?.parse().ok()?])
}

/// RGB24 from x11grab or the opt-in persistent local X11 reader.
pub struct X11CaptureSource {
    config: X11CaptureConfig,
    spawner: Arc<dyn X11Spawner>,
    child: Option<Box<dyn X11Child>>,
    #[cfg(target_os = "linux")]
    native: Option<NativeDisplay>,
    #[cfg(target_os = "linux")]
    full_read: Option<Arc<std::sync::Mutex<bool>>>,
    #[cfg(target_os = "linux")]
    capture_fence: Option<Arc<std::sync::atomic::AtomicU64>>,
    #[cfg(target_os = "linux")]
    join_requests: Option<tokio::sync::mpsc::Receiver<u64>>,
    #[cfg(target_os = "linux")]
    updates: Option<tokio::sync::watch::Receiver<Instant>>,
    #[cfg(target_os = "linux")]
    join_picture: bool,
    #[cfg(target_os = "linux")]
    read_start: Option<Instant>,
    read_phases: Option<[Instant; 5]>,
    measure_scheduling: bool,
    read_scheduling: Option<[u64; 2]>,
    format: FrameFormat,
    origin: Instant,
    stopped: bool,
    eof: bool,
    last_sequence: Option<u64>,
    last_pts: Option<u64>,
    pace_injected_source: bool,
    next_emit: Option<tokio::time::Instant>,
    last_error: Option<String>,
}

impl std::fmt::Debug for X11CaptureSource {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("X11CaptureSource")
            .field("config", &self.config)
            .field("spawned", &self.child.is_some())
            .field("stopped", &self.stopped)
            .field("eof", &self.eof)
            .field("last_error", &self.last_error)
            .finish()
    }
}

impl X11CaptureSource {
    /// Build a source using the production ffmpeg spawner.
    ///
    /// This validates configuration but does not spawn ffmpeg.
    pub fn new(config: X11CaptureConfig) -> Result<Self, ApiError> {
        let mut source = Self::with_spawner(config, Arc::new(ProcessX11Spawner::new()))?;
        // x11grab already paces the input. Holding completed pipe reads can
        // add a frame of latency and put backpressure on the capture process.
        source.pace_injected_source = false;
        Ok(source)
    }

    /// Build a source with an injected process factory, for tests/embedding.
    pub fn with_spawner(
        config: X11CaptureConfig,
        spawner: Arc<dyn X11Spawner>,
    ) -> Result<Self, ApiError> {
        config.validate()?;
        let format = FrameFormat::rgb24(config.width, config.height);
        Ok(Self {
            config,
            spawner,
            child: None,
            #[cfg(target_os = "linux")]
            native: None,
            #[cfg(target_os = "linux")]
            full_read: None,
            #[cfg(target_os = "linux")]
            capture_fence: None,
            #[cfg(target_os = "linux")]
            join_requests: None,
            #[cfg(target_os = "linux")]
            updates: None,
            #[cfg(target_os = "linux")]
            join_picture: false,
            #[cfg(target_os = "linux")]
            read_start: None,
            read_phases: None,
            measure_scheduling: false,
            read_scheduling: None,
            format,
            origin: Instant::now(),
            stopped: false,
            eof: false,
            last_sequence: None,
            last_pts: None,
            pace_injected_source: true,
            next_emit: None,
            last_error: None,
        })
    }

    /// The ffmpeg x11grab input argument (`<display>+x,y`).
    pub fn input(&self) -> String {
        self.config.input()
    }

    /// Frame interval derived from the configured fps.
    pub fn frame_interval(&self) -> Duration {
        Duration::from_micros((1_000_000 / u64::from(self.config.fps.max(1))).max(1))
    }

    /// True after [`CaptureSource::stop`] or a clean end of stream.
    pub fn is_stopped(&self) -> bool {
        self.stopped || self.eof
    }

    /// Last bounded ffmpeg error/status observed by this source.
    pub fn last_error(&self) -> Option<&str> {
        self.last_error.as_deref()
    }

    /// Kill and reap the child, if any. Always leaves `child` empty.
    async fn kill_child(&mut self) {
        if let Some(mut child) = self.child.take() {
            if let Err(error) = child.kill().await {
                tracing::warn!(
                    id = %self.config.id,
                    %error,
                    "failed to kill X11 ffmpeg child"
                );
            }
            if let Err(error) = child.wait().await {
                tracing::warn!(
                    id = %self.config.id,
                    %error,
                    "failed to reap X11 ffmpeg child"
                );
            }
        }
    }
}

#[async_trait]
impl CaptureSource for X11CaptureSource {
    #[cfg(target_os = "linux")]
    fn enable_damage_reads(&mut self, full: Arc<std::sync::Mutex<bool>>) -> bool {
        if self.format.pixel_format != PixelFormat::Bgra
            || self.last_sequence.is_some()
            || self.config.width > 1920
            || self.config.height > 1080
        {
            return false;
        }
        self.full_read = Some(full);
        true
    }
    #[cfg(target_os = "linux")]
    fn last_damage_read(&self) -> Option<(u64, &'static str)> {
        self.native.as_ref()?.transfer
    }
    #[cfg(target_os = "linux")]
    fn prefer_opaque_bgra(&mut self) -> bool {
        if !self.config.fast_start
            || self.config.shm_reads.is_some()
            || self.config.reuse_rgb_rows
            || self.pace_injected_source
            || self.last_sequence.is_some()
            || self.child.is_some()
            || self.stopped
        {
            return false;
        }
        self.format = FrameFormat::new(PixelFormat::Bgra, self.config.width, self.config.height);
        true
    }
    #[cfg(target_os = "linux")]
    fn set_update_hints(&mut self, updates: tokio::sync::watch::Receiver<Instant>) {
        self.updates = Some(updates);
    }
    #[cfg(target_os = "linux")]
    fn last_read_start(&self) -> Option<Instant> {
        self.read_start
    }
    fn last_read_phases(&self) -> Option<[Instant; 5]> {
        self.read_phases
    }
    fn enable_read_scheduling(&mut self) {
        self.measure_scheduling = true;
    }
    fn last_read_scheduling(&self) -> Option<[u64; 2]> {
        self.read_scheduling
    }
    #[cfg(target_os = "linux")]
    fn set_join_requests(&mut self, requests: tokio::sync::mpsc::Receiver<u64>) {
        self.join_requests = Some(requests);
    }
    #[cfg(target_os = "linux")]
    fn is_join_picture(&self) -> bool {
        self.join_picture
    }
    #[cfg(target_os = "linux")]
    fn set_capture_fence(&mut self, next: Arc<std::sync::atomic::AtomicU64>) {
        self.capture_fence = Some(next);
    }
    fn id(&self) -> &str {
        &self.config.id
    }

    fn format(&self) -> FrameFormat {
        self.format
    }

    async fn next_frame(&mut self) -> Result<Frame, MediaError> {
        if self.stopped || self.eof {
            return Err(MediaError::EndOfStream);
        }

        let length = self.config.frame_len().ok_or_else(|| {
            MediaError::capture(
                &self.config.id,
                format!(
                    "X11 geometry {}x{} overflows the RGB24 frame size",
                    self.config.width, self.config.height
                ),
            )
        })?;

        let starting_pipe = self.child.is_none();
        if starting_pipe {
            #[cfg(target_os = "linux")]
            if self.config.fast_start && !self.pace_injected_source {
                // One extra read at most between scheduled pictures. Stale
                // requests were already satisfied by a regular acquisition.
                let mut extra = false;
                if let Some(due) = self.next_emit {
                    if !self.join_picture {
                        if let Some(requests) = self.join_requests.as_mut() {
                            let next = next_sequence(self.last_sequence);
                            loop {
                                tokio::select! {
                                    biased;
                                    _=tokio::time::sleep_until(due)=>break,
                                    request=requests.recv()=>match request {
                                        Some(minimum) if minimum==next=>{
                                            extra=due.saturating_duration_since(tokio::time::Instant::now())>Duration::from_millis(8);
                                            break;
                                        },
                                        None=>break,
                                        _=>continue,
                                    }
                                }
                            }
                        }
                    }
                    if !extra {
                        tokio::time::sleep_until(due).await;
                        // A confirmed update may lag the nominal timer slightly.
                        // Preserve the original cadence; never bank or accelerate
                        // reads, or hold the initial or extra join picture.
                        let interval = self.frame_interval();
                        if let Some(updates) = self.updates.as_mut() {
                            // A hint nearly a period old can precede another draw
                            // by less than the cost of a read. Consume it once,
                            // then wait only within the original slot budget.
                            let age_limit = interval.saturating_sub(Duration::from_millis(6));
                            let closed = matches!(
                                tokio::time::timeout_at(due + Duration::from_millis(7), async {
                                    updates.changed().await?;
                                    if due
                                        .into_std()
                                        .saturating_duration_since(*updates.borrow_and_update())
                                        > age_limit
                                    {
                                        updates.changed().await?;
                                    }
                                    Ok::<_, tokio::sync::watch::error::RecvError>(())
                                },)
                                .await,
                                Ok(Err(_))
                            );
                            if closed {
                                self.updates = None;
                            }
                        }
                    }
                }
                let continuing = self.last_sequence.is_some();
                // Do not silently reconnect to a different X server after a failed read.
                if continuing && self.native.is_none() {
                    return Err(MediaError::EndOfStream);
                }
                static SLOTS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(2);
                let timeout = self.config.connect_timeout.min(if continuing {
                    Duration::from_millis(250)
                } else if length >= 1920 * 1080 * 3 {
                    // At full HD the initial X11 read alone can consume most
                    // of the small-screen budget. Avoid a spurious migration
                    // to an externally buffered source under scheduler jitter.
                    Duration::from_millis(40)
                } else {
                    Duration::from_millis(20)
                });
                let mut scheduled = self.next_emit;
                let snapshot = if let Ok(Ok(permit)) =
                    tokio::time::timeout(timeout, SLOTS.acquire()).await
                {
                    let config = self.config.clone();
                    extra &= scheduled.is_some_and(|due| due > tokio::time::Instant::now());
                    let display = self.native.take();
                    if let Some(updates) = self.updates.as_mut() {
                        updates.borrow_and_update();
                    }
                    let damage_request = {
                        let full = self.full_read.as_ref().map(|f| f.lock().unwrap());
                        if let (Some(fence), Some(previous)) =
                            (&self.capture_fence, self.last_sequence)
                        {
                            fence.store(
                                previous.saturating_add(2),
                                std::sync::atomic::Ordering::SeqCst,
                            );
                        }
                        full.map(|mut flag| {
                            (
                                next_sequence(self.last_sequence),
                                std::mem::take(&mut *flag),
                            )
                        })
                    };
                    // Count the first read against its slot. Subsequent reads
                    // keep the original cadence until a whole slot is missed.
                    scheduled.get_or_insert_with(tokio::time::Instant::now);
                    self.read_start = Some(Instant::now());
                    let seq = next_sequence(self.last_sequence);
                    tracing::debug!(target: "ozma_video::phase", read_seq = seq);
                    let measure = self.measure_scheduling;
                    let bgra = self.format.pixel_format == PixelFormat::Bgra;
                    let task = tokio::task::spawn_blocking(move || {
                        let _permit = permit;
                        tracing::debug!(target:"ozma_video::phase", worker_seq=seq);
                        let entered = Instant::now();
                        let before = measure.then(scheduling).flatten();
                        let result = native_rgb(&config, display, bgra, damage_request).map(
                            |(display, rgb, [_, b, c, d])| {
                                let times = before.and_then(|[cpu, wait]| {
                                    let [end_cpu, end_wait] = scheduling()?;
                                    Some([end_cpu.checked_sub(cpu)?, end_wait.checked_sub(wait)?])
                                });
                                (display, rgb, [entered, b, c, d, Instant::now()], times)
                            },
                        );
                        tracing::debug!(target:"ozma_video::phase", packed_seq=seq);
                        result
                    });
                    match tokio::time::timeout(timeout, task).await {
                        Ok(Ok(Some(output))) => Some(output),
                        failure => {
                            let reason = match failure {
                                Err(_) => "read_deadline",
                                Ok(Err(_)) => "worker_exit",
                                Ok(Ok(_)) => "provider_read",
                            };
                            tracing::debug!(target:"ozma_video::phase", capture_failure=reason,
                                read_failure_seq=seq, continuing, timeout_ms=timeout.as_millis() as u64);
                            None
                        }
                    }
                } else {
                    tracing::debug!(target:"ozma_video::phase", capture_failure="slot_unavailable",
                        continuing, timeout_ms=timeout.as_millis() as u64);
                    None
                };
                if let Some((display, rgb, phases, times)) = snapshot {
                    self.read_scheduling = times;
                    self.read_phases = Some(phases);
                    self.native = Some(display);
                    if !continuing {
                        if let Some(fence) = &self.capture_fence {
                            fence.store(1, std::sync::atomic::Ordering::SeqCst);
                        }
                    }
                    let now = tokio::time::Instant::now();
                    let interval = self.frame_interval();
                    let due = scheduled.unwrap_or(now) + interval;
                    self.join_picture = extra;
                    if extra {
                        tracing::debug!(target:"ozma_video::phase",extra_seq=next_sequence(self.last_sequence));
                    } else {
                        let resume = self.config.resume_on_dispatch && self.config.fps == 60;
                        self.next_emit = Some(next_native_slot(
                            due,
                            now,
                            interval,
                            self.read_start
                                .filter(|_| resume)
                                .map(tokio::time::Instant::from_std),
                        ));
                    }
                    let pts = monotonic_pts(elapsed_micros(self.origin), self.last_pts);
                    let seq = next_sequence(self.last_sequence);
                    let mut frame = Frame::new(self.format, pts, seq, false, rgb)?;
                    if let Some(history) = self
                        .native
                        .as_ref()
                        .and_then(|d| d.damage.as_ref())
                        .filter(|d| !d.base.is_empty())
                    {
                        frame = frame.with_damage(history.metadata.clone());
                    }
                    self.last_sequence = Some(seq);
                    self.last_pts = Some(pts);
                    return Ok(frame);
                }
                if continuing {
                    self.eof = true;
                    self.native = None;
                    return Err(MediaError::capture(
                        &self.config.id,
                        "Native X11 capture lost",
                    ));
                }
                self.read_start = None;
                self.read_phases = None;
                self.read_scheduling = None;
                tracing::debug!(target: "ozma_video::startup", x11_fallback=1u64, "native X11 unavailable; using x11grab");
            }
            #[cfg(target_os = "linux")]
            if let Some(fence) = self.capture_fence.take() {
                fence.store(u64::MAX, std::sync::atomic::Ordering::SeqCst);
            }
            match self.spawner.spawn(&x11grab_argv(&self.config)).await {
                Ok(child) => {
                    self.child = Some(child);
                }
                Err(error) => {
                    let message = format!(
                        "could not start ffmpeg `{}` for X11 display `{}`: {error}",
                        self.config.ffmpeg_bin.display(),
                        self.config.display
                    );
                    self.last_error = Some(message.clone());
                    return Err(MediaError::capture(&self.config.id, message));
                }
            }
        }

        let id = self.config.id.clone();
        let timeout = self.config.connect_timeout;
        let outcome = {
            let child = self
                .child
                .as_mut()
                .expect("X11 ffmpeg child was just spawned");
            let read = read_frame_bytes(child.as_mut(), length, &id);
            if starting_pipe {
                match tokio::time::timeout(timeout, read).await {
                    Ok(result) => result,
                    Err(_) => Err(MediaError::capture(
                        &id,
                        format!(
                            "timed out after {timeout:?} waiting for the first X11 frame from `{}`",
                            self.config.display
                        ),
                    )),
                }
            } else {
                read.await
            }
        };

        let payload = match outcome {
            Ok(Some(payload)) => payload,
            Ok(None) => {
                // Clean EOF: reap the child and make later calls idempotent.
                self.eof = true;
                let tail = self.child.as_ref().and_then(|child| child.stderr_tail());
                if tail.is_some() {
                    self.last_error = tail;
                }
                self.kill_child().await;
                return Err(MediaError::EndOfStream);
            }
            Err(error) => {
                self.last_error = Some(error.to_string());
                // The raw stream may be misaligned after a partial frame or I/O
                // failure; never try to resynchronise a byte stream.
                self.kill_child().await;
                return Err(error);
            }
        };

        if self.pace_injected_source {
            // An injected process need not pace frames itself.
            let frame_interval = self.frame_interval();
            let now = tokio::time::Instant::now();
            let next_emit = self.next_emit.unwrap_or(now);
            if next_emit > now {
                tokio::time::sleep_until(next_emit).await;
            }
            let next_deadline = next_emit + frame_interval;
            self.next_emit = Some(if next_deadline > now {
                next_deadline
            } else {
                now + frame_interval
            });
        }

        let pts = monotonic_pts(elapsed_micros(self.origin), self.last_pts);
        let sequence = next_sequence(self.last_sequence);
        let format = self.format;
        let payload = if format.pixel_format == PixelFormat::Bgra {
            payload
                .as_chunks::<3>()
                .0
                .iter()
                .flat_map(|p| [p[2], p[1], p[0], 255])
                .collect()
        } else {
            payload
        };
        let frame = Frame::with_data(format, pts, sequence, false, payload)?;

        self.last_sequence = Some(sequence);
        self.last_pts = Some(pts);
        self.format = format;
        Ok(frame)
    }

    async fn stop(&mut self) -> Result<(), MediaError> {
        if self.stopped {
            return Ok(());
        }
        self.stopped = true;
        #[cfg(target_os = "linux")]
        {
            self.native = None;
        }
        self.kill_child().await;
        Ok(())
    }
}

/// Read exactly one frame, distinguishing clean EOF from a truncated frame.
async fn read_frame_bytes(
    child: &mut dyn X11Child,
    length: usize,
    id: &str,
) -> Result<Option<Vec<u8>>, MediaError> {
    let mut data = vec![0u8; length];
    let mut filled = 0usize;
    while filled < length {
        match child.read(&mut data[filled..]).await {
            Ok(0) => {
                if filled == 0 {
                    return Ok(None);
                }
                return Err(MediaError::capture(
                    id,
                    format!(
                        "ffmpeg ended the X11 stream after {filled} of {length} RGB24 bytes; \
                         the configured geometry does not match the x11grab output"
                    ),
                ));
            }
            Ok(read) => filled += read,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => {
                return Err(MediaError::capture(
                    id,
                    format!("reading an X11 frame from ffmpeg failed: {error}"),
                ));
            }
        }
    }
    Ok(Some(data))
}

fn elapsed_micros(origin: Instant) -> u64 {
    u64::try_from(origin.elapsed().as_micros()).unwrap_or(u64::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "linux")]
    #[test]
    fn borrowed_image_requires_exact_z_pixmap_reply() {
        let mut reply = [0u8; 40];
        reply[..2].copy_from_slice(&[1, 24]);
        reply[4..8].copy_from_slice(&2u32.to_ne_bytes());
        reply[32..].copy_from_slice(&[1, 2, 3, 0, 4, 5, 6, 0]);
        let pixels = image_pixels(&reply, 2).unwrap();
        assert!(std::ptr::eq(pixels, &reply[32..]));
        for end in 0..reply.len() {
            assert!(image_pixels(&reply[..end], 2).is_none());
        }
        assert!(image_pixels(&reply, 1).is_none());
        for i in [0, 1, 4] {
            let mut malformed = reply;
            malformed[i] ^= 1;
            assert!(image_pixels(&malformed, 2).is_none());
        }
    }
    use std::io::Cursor;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[derive(Clone)]
    enum FakeMode {
        Data(Vec<u8>),
        Fail(io::ErrorKind),
        Block,
    }

    struct FakeSpawner {
        mode: FakeMode,
        spawned: Arc<AtomicUsize>,
        killed: Arc<AtomicUsize>,
        last_argv: Arc<Mutex<Vec<String>>>,
    }

    impl FakeSpawner {
        fn new(mode: FakeMode) -> (Arc<Self>, Arc<AtomicUsize>, Arc<AtomicUsize>) {
            let spawned = Arc::new(AtomicUsize::new(0));
            let killed = Arc::new(AtomicUsize::new(0));
            (
                Arc::new(Self {
                    mode,
                    spawned: Arc::clone(&spawned),
                    killed: Arc::clone(&killed),
                    last_argv: Arc::new(Mutex::new(Vec::new())),
                }),
                spawned,
                killed,
            )
        }
    }

    #[async_trait]
    impl X11Spawner for FakeSpawner {
        async fn spawn(&self, argv: &[String]) -> io::Result<Box<dyn X11Child>> {
            self.spawned.fetch_add(1, Ordering::Relaxed);
            *self
                .last_argv
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()) = argv.to_vec();
            match &self.mode {
                FakeMode::Data(data) => Ok(Box::new(FakeChild {
                    cursor: Cursor::new(data.clone()),
                    killed: Arc::clone(&self.killed),
                })),
                FakeMode::Fail(kind) => Err(io::Error::new(*kind, "fake x11grab spawn failure")),
                FakeMode::Block => Ok(Box::new(BlockingChild {
                    killed: Arc::clone(&self.killed),
                })),
            }
        }
    }

    struct FakeChild {
        cursor: Cursor<Vec<u8>>,
        killed: Arc<AtomicUsize>,
    }

    #[async_trait]
    impl X11Child for FakeChild {
        async fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
            std::io::Read::read(&mut self.cursor, buffer)
        }

        async fn kill(&mut self) -> io::Result<()> {
            self.killed.fetch_add(1, Ordering::Relaxed);
            Ok(())
        }

        async fn wait(&mut self) -> io::Result<Option<i32>> {
            Ok(Some(0))
        }

        fn stderr_tail(&self) -> Option<String> {
            Some("fake x11grab stderr".to_owned())
        }
    }

    struct BlockingChild {
        killed: Arc<AtomicUsize>,
    }

    #[async_trait]
    impl X11Child for BlockingChild {
        async fn read(&mut self, _buffer: &mut [u8]) -> io::Result<usize> {
            std::future::pending::<()>().await;
            unreachable!("pending never resolves")
        }

        async fn kill(&mut self) -> io::Result<()> {
            self.killed.fetch_add(1, Ordering::Relaxed);
            Ok(())
        }

        async fn wait(&mut self) -> io::Result<Option<i32>> {
            Ok(None)
        }
    }

    fn small_config() -> X11CaptureConfig {
        X11CaptureConfig::new(":0.0")
            .with_dimensions(2, 2)
            .with_fps(200)
    }

    fn frame_bytes(marker: u8) -> Vec<u8> {
        vec![marker; 2 * 2 * 3]
    }

    fn test_source(
        config: X11CaptureConfig,
        mode: FakeMode,
    ) -> (X11CaptureSource, Arc<AtomicUsize>, Arc<AtomicUsize>) {
        let (spawner, spawned, killed) = FakeSpawner::new(mode);
        (
            X11CaptureSource::with_spawner(config, spawner).unwrap(),
            spawned,
            killed,
        )
    }

    #[test]
    fn defaults_are_an_unconfigured_display() {
        let config = X11CaptureConfig::default();
        assert_eq!(config.id, "x11");
        assert_eq!(config.name, "X11 display");
        assert!(config.display.is_empty());
        assert_eq!((config.width, config.height), (1920, 1080));
        assert_eq!(config.fps, 30);
        assert_eq!(config.ffmpeg_bin, PathBuf::from("ffmpeg"));
        assert!(config.validate().is_err());
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn bgra_selection_is_pre_capture_only_and_fallback_keeps_layout() {
        let mut config = small_config();
        let mut source = X11CaptureSource::new(config.clone()).unwrap();
        assert!(!source.prefer_opaque_bgra());
        config.fast_start = true;
        config.shm_reads = Some(Default::default());
        assert!(!X11CaptureSource::new(config.clone())
            .unwrap()
            .prefer_opaque_bgra());
        config.shm_reads = None;
        let mut eligible = X11CaptureSource::new(config.clone()).unwrap();
        assert!(eligible.prefer_opaque_bgra());
        let (mut fallback, _, _) = test_source(config, FakeMode::Data([7, 31, 152].repeat(4)));
        assert!(!fallback.prefer_opaque_bgra());
        fallback.format = eligible.format();
        let frame = fallback.next_frame().await.unwrap();
        assert_eq!(frame.format().pixel_format, PixelFormat::Bgra);
        assert_eq!(frame.data(), [152, 31, 7, 255].repeat(4));
        assert!(!fallback.prefer_opaque_bgra());
    }

    #[test]
    fn fast_start_fallback_only_changes_input_analysis() {
        let mut config = small_config();
        let baseline = x11grab_argv(&config);
        config.fast_start = true;
        let fast = x11grab_argv(&config);
        assert_eq!(&baseline[4..6], ["-fflags", "nobuffer"]);
        assert_eq!(&fast[4..6], ["-probesize", "32"]);
        assert_eq!(fast[6..], baseline[6..]);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn repeated_rows_match_full_rgb_conversion() {
        for width in [1, 7, 64, 1919, 1920] {
            let mut pixels = vec![0u8; width * 4 * 10];
            for (row, value) in pixels
                .chunks_exact_mut(width * 4)
                .zip([1, 1, 2, 3, 3, 3, 4, 4, 5, 5])
            {
                for (i, pixel) in row.chunks_exact_mut(4).enumerate() {
                    pixel.copy_from_slice(&[i as u8, value, 128, 0]);
                }
            }
            pixels[width * 8 - 2] = 207;
            pixels[width * 4 * 7 + 3] = 11;
            let mut full = vec![0; width * 3 * 10];
            let mut reused = vec![255; width * 3 * 10];
            pack_rgb(&pixels, &mut full, width, false);
            pack_rgb(&pixels, &mut reused, width, true);
            assert_eq!(full, reused);
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn late_dispatch_never_banks_capture_slots() {
        let start = tokio::time::Instant::now();
        let period = Duration::from_micros(16667);
        let due = start + period;
        let late = start + period * 4;
        assert_eq!(next_native_slot(due, start, period, Some(start)), due);
        assert_eq!(next_native_slot(due, late, period, None), late + period);
        assert_eq!(next_native_slot(due, late, period, Some(start)), late);
        assert_eq!(
            next_native_slot(due, late, period, Some(late - period / 2)),
            late - period / 2 + period
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    #[ignore = "requires disposable 640x480 OV_TEST_XVFB"]
    fn damage_reconstruction_tracks_regions_idle_cursor_and_admission() {
        use x11rb::{
            connection::Connection,
            protocol::xproto::{ConnectionExt, CreateGCAux, Rectangle},
        };
        let config =
            X11CaptureConfig::new(std::env::var("OV_TEST_XVFB").unwrap()).with_dimensions(640, 480);
        let (conn, index) = x11rb::connect(Some(&config.display)).unwrap();
        let root = conn.setup().roots[index].root;
        let gc = conn.generate_id().unwrap();
        conn.create_gc(gc, root, &CreateGCAux::new().foreground(0x34ab71))
            .unwrap()
            .check()
            .unwrap();
        let mut previous = None;
        let mut prior: Option<ozma_media::FrameDamage> = None;
        for (seq, expected) in [
            (0, "full"),
            (1, "region"),
            (2, "unchanged"),
            (3, "admission"),
            (4, "full"),
            (120, "periodic"),
        ] {
            if seq == 1 || seq == 4 {
                let (x, y, width, height) = if seq == 1 {
                    (603, 459, 37, 21)
                } else {
                    (0, 0, 640, 480)
                };
                conn.poly_fill_rectangle(
                    root,
                    gc,
                    &[Rectangle {
                        x,
                        y,
                        width,
                        height,
                    }],
                )
                .unwrap()
                .check()
                .unwrap();
            }
            if seq == 2 {
                conn.warp_pointer(0u32, root, 0, 0, 0, 0, 120, 75)
                    .unwrap()
                    .check()
                    .unwrap();
            }
            let (display, image, _) =
                native_rgb(&config, previous, true, Some((seq, seq == 3))).unwrap();
            let (_, reference, _) = native_rgb(&config, None, true, None).unwrap();
            assert_eq!(display.transfer.unwrap().1, expected);
            let metadata = &display.damage.as_ref().unwrap().metadata;
            if let Some(old) = prior.as_ref() {
                if matches!(expected, "region" | "unchanged") {
                    assert_eq!(metadata.history, old.history);
                    assert_eq!(metadata.regions[1], old.regions[2]);
                } else {
                    assert_ne!(metadata.history, old.history);
                }
                if seq == 2 {
                    assert!(metadata.regions[0].is_none());
                    assert_ne!(metadata.regions[1], metadata.regions[2]);
                }
            }
            prior = Some(metadata.clone());
            assert!(image == reference, "mismatched picture {seq}");
            previous = Some(display);
        }
        for seq in 121..=186 {
            if seq <= 124 || seq == 186 {
                let width = if seq == 186 { 10 } else { 640 };
                conn.poly_fill_rectangle(
                    root,
                    gc,
                    &[Rectangle {
                        x: 0,
                        y: 0,
                        width,
                        height: 480,
                    }],
                )
                .unwrap()
                .check()
                .unwrap();
            }
            let (display, image, _) =
                native_rgb(&config, previous, true, Some((seq, seq == 125))).unwrap();
            let reason = display.transfer.unwrap().1;
            if seq == 124 {
                assert_eq!(display.damage.as_ref().unwrap().bypass, 60);
            }
            if seq == 125 {
                assert_eq!(reason, "admission");
            }
            if seq == 185 {
                assert_eq!(reason, "full");
            }
            if seq == 186 {
                assert_eq!(reason, "region");
            }
            let (_, reference, _) = native_rgb(&config, None, true, None).unwrap();
            assert!(image == reference);
            previous = Some(display);
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    #[ignore = "requires disposable 640x480 OV_TEST_XVFB"]
    fn shared_memory_matches_core_across_repaints() {
        use x11rb::{
            connection::Connection,
            protocol::xproto::{ConnectionExt, CreateGCAux, Rectangle},
        };
        let config =
            X11CaptureConfig::new(std::env::var("OV_TEST_XVFB").unwrap()).with_dimensions(640, 480);
        let (conn, index) = x11rb::connect(Some(&config.display)).unwrap();
        let root = conn.setup().roots[index].root;
        let mut shared = config.clone();
        shared.shm_reads = Some(Default::default());
        shared.reuse_rgb_rows = true;
        let mut previous = None;
        for color in [0x481295, 0xabcd40, 0x90ef34] {
            let gc = conn.generate_id().unwrap();
            conn.create_gc(gc, root, &CreateGCAux::new().foreground(color))
                .unwrap()
                .check()
                .unwrap();
            conn.poly_fill_rectangle(
                root,
                gc,
                &[Rectangle {
                    x: 0,
                    y: 0,
                    width: 640,
                    height: 480,
                }],
            )
            .unwrap()
            .check()
            .unwrap();
            let (display, actual, phases) = native_rgb(&shared, previous, false, None).unwrap();
            let (_, expected, core) = native_rgb(&config, None, false, None).unwrap();
            let (_, direct, _) = native_rgb(&config, None, true, None).unwrap();
            assert_eq!(direct.len(), 640 * 480 * 4);
            for (p, q) in direct
                .as_slice()
                .chunks_exact(4)
                .zip(expected.as_slice().chunks_exact(3))
            {
                assert_eq!(p, [q[2], q[1], q[0], 255]);
            }
            assert!(phases.is_sorted() && core.is_sorted());
            assert_eq!(actual, expected);
            assert_eq!(&actual.as_slice()[..3], &color.to_be_bytes()[1..]);
            previous = Some(display);
        }
        assert_eq!(shared.shm_reads.unwrap().count(), 3);
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    #[ignore = "requires disposable 640x480 OV_TEST_XVFB"]
    async fn hints_coalesce_and_silence_or_disconnect_preserve_capture() {
        let mut config = X11CaptureConfig::new(std::env::var("OV_TEST_XVFB").unwrap())
            .with_dimensions(640, 480)
            .with_fps(60)
            .with_ffmpeg_bin("/nonexistent-ov-ffmpeg");
        config.fast_start = true;
        let mut source = X11CaptureSource::new(config).unwrap();
        let (tx, rx) = tokio::sync::watch::channel(Instant::now());
        source.set_update_hints(rx);
        let fence = Arc::new(std::sync::atomic::AtomicU64::new(u64::MAX));
        source.set_capture_fence(fence.clone());
        let start = Instant::now();
        tokio::time::timeout(Duration::from_secs(2), async {
            for seq in 0..10 {
                if seq == 1 {
                    for _ in 0..100 {
                        tx.send_replace(Instant::now());
                    }
                }
                assert_eq!(source.next_frame().await.unwrap().sequence(), seq);
                assert_eq!(fence.load(std::sync::atomic::Ordering::SeqCst), seq + 1);
                assert!(!source.updates.as_ref().unwrap().has_changed().unwrap());
            }
            drop(tx);
            assert_eq!(source.next_frame().await.unwrap().sequence(), 10);
            assert!(source.updates.is_none());
            assert_eq!(source.next_frame().await.unwrap().sequence(), 11);
        })
        .await
        .unwrap();
        assert!(start.elapsed() >= Duration::from_millis(180));
        source.stop().await.unwrap();
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    #[ignore = "requires disposable 640x480 OV_TEST_XVFB and ffmpeg"]
    async fn persistent_cursor_pacing_and_fallback() {
        use x11rb::{
            connection::Connection,
            protocol::xproto::{ConnectionExt, CreateGCAux, Rectangle},
        };
        let display = std::env::var("OV_TEST_XVFB").unwrap();
        let (x, screen) = x11rb::connect(Some(&display)).unwrap();
        let root = x.setup().roots[screen].root;
        let gc = x.generate_id().unwrap();
        x.create_gc(gc, root, &CreateGCAux::new().foreground(0xffffff))
            .unwrap()
            .check()
            .unwrap();
        x.poly_fill_rectangle(
            root,
            gc,
            &[Rectangle {
                x: 0,
                y: 0,
                width: 640,
                height: 480,
            }],
        )
        .unwrap()
        .check()
        .unwrap();
        let mut config = X11CaptureConfig::new(display)
            .with_dimensions(640, 480)
            .with_fps(30);
        config.fast_start = true;
        let mut source =
            X11CaptureSource::new(config.clone().with_ffmpeg_bin("/nonexistent-ov-ffmpeg"))
                .unwrap();
        let mut prior = None;
        let start = Instant::now();
        for i in 0..60 {
            let pos = if i % 2 == 0 { 0 } else { 639 };
            x.warp_pointer(0u32, root, 0, 0, 0, 0, pos, 50)
                .unwrap()
                .check()
                .unwrap();
            let frame = source.next_frame().await.unwrap();
            assert!(source.native.is_some() && source.child.is_none());
            assert_eq!(frame.sequence(), i);
            if let Some(pts) = prior {
                assert!(frame.pts_micros() > pts);
            }
            prior = Some(frame.pts_micros());
            let left = frame
                .data()
                .chunks_exact(640 * 3)
                .any(|row| row[..96].contains(&0));
            let right = frame
                .data()
                .chunks_exact(640 * 3)
                .any(|row| row[640 * 3 - 96..].contains(&0));
            assert_eq!((left, right), (pos == 0, pos == 639));
        }
        assert!(start.elapsed() >= Duration::from_millis(1900));
        source.stop().await.unwrap();
        assert!(source.native.is_none());
        assert!(matches!(
            source.next_frame().await,
            Err(MediaError::EndOfStream)
        ));
        let mut scaled = X11CaptureSource::new(config.with_dimensions(320, 240)).unwrap();
        assert_eq!(
            scaled.next_frame().await.unwrap().data().len(),
            320 * 240 * 3
        );
        assert!(scaled.child.is_some() && scaled.native.is_none());
        scaled.stop().await.unwrap();
    }

    #[test]
    fn argv_uses_x11grab_and_rawvideo_stdout() {
        let config = X11CaptureConfig::new(":0.0")
            .with_offset(10, 20)
            .with_dimensions(640, 480)
            .with_fps(15)
            .with_ffmpeg_bin("/usr/bin/ffmpeg");
        assert_eq!(
            x11grab_argv(&config),
            vec![
                "/usr/bin/ffmpeg",
                "-hide_banner",
                "-loglevel",
                "error",
                "-fflags",
                "nobuffer",
                "-f",
                "x11grab",
                "-framerate",
                "15",
                "-i",
                ":0.0+10,20",
                "-pix_fmt",
                "rgb24",
                "-f",
                "rawvideo",
                "-s",
                "640x480",
                "-fps_mode",
                "passthrough",
                "-threads:v",
                "1",
                "-",
            ]
        );
        assert_eq!(config.input(), ":0.0+10,20");
    }

    #[test]
    fn validation_rejects_missing_and_unsafe_displays() {
        let mut config = small_config();
        config.display.clear();
        assert_eq!(config.validate().unwrap_err().code, codes::INVALID_REQUEST);

        let mut config = small_config();
        config.display = ":0 +10,10".into();
        assert!(config.validate().is_err());

        let mut config = small_config();
        config.display = "-i".into();
        assert!(config.validate().is_err());

        let mut config = small_config();
        config.display = ":0.0+10,10".into();
        assert!(config.validate().is_err());

        let mut config = small_config();
        config.width = 0;
        assert!(config.validate().is_err());

        let mut config = small_config();
        config.height = MAX_X11_DIMENSION + 1;
        assert!(config.validate().is_err());

        let mut config = small_config();
        config.fps = 0;
        assert!(config.validate().is_err());

        let mut config = small_config();
        config.fps = MAX_X11_FPS + 1;
        assert!(config.validate().is_err());

        let mut config = small_config();
        config.ffmpeg_bin = PathBuf::new();
        assert!(config.validate().is_err());

        let mut config = small_config();
        config.connect_timeout = Duration::ZERO;
        assert!(config.validate().is_err());
    }

    #[test]
    fn enumerate_reports_one_capability_without_spawning() {
        let config = X11CaptureConfig::new(":99")
            .with_dimensions(1280, 720)
            .with_fps(20);
        let provider = X11CaptureProvider::new(config.clone());

        assert_eq!(provider.kind(), CaptureKind::X11);
        let capabilities = provider.enumerate().unwrap();
        assert_eq!(capabilities.len(), 1);
        let capability = &capabilities[0];
        assert_eq!(capability.id, "x11");
        assert_eq!(capability.kind, CaptureKind::X11);
        assert_eq!(capability.formats, vec!["rgb24".to_owned()]);
        assert_eq!((capability.max_width, capability.max_height), (1280, 720));
        assert_eq!(capability.max_fps, 20);
        assert!(!capability.compressed);
        assert_eq!(capability.name, config.name);
    }

    #[test]
    fn enumerate_rejects_an_invalid_config() {
        let provider = X11CaptureProvider::new(X11CaptureConfig::default());
        assert_eq!(
            provider.enumerate().unwrap_err().code,
            codes::INVALID_REQUEST
        );
    }

    #[test]
    fn open_rejects_unknown_id_and_kind() {
        let provider = X11CaptureProvider::new(small_config());
        let mut capability = provider.capability().unwrap();

        capability.id = "other".into();
        assert_eq!(
            provider.open(&capability).err().unwrap().code,
            codes::NOT_FOUND
        );

        capability.id = "x11".into();
        capability.kind = CaptureKind::Vnc;
        assert_eq!(
            provider.open(&capability).err().unwrap().code,
            codes::NOT_FOUND
        );
    }

    #[tokio::test]
    async fn fake_child_reads_two_frames_then_end_of_stream() {
        let mut data = frame_bytes(1);
        data.extend(frame_bytes(2));
        let (mut source, spawned, _) = test_source(small_config(), FakeMode::Data(data));

        let first = source.next_frame().await.unwrap();
        assert_eq!(first.format(), FrameFormat::rgb24(2, 2));
        assert_eq!(first.data(), frame_bytes(1).as_slice());
        assert_eq!(first.sequence(), 0);

        let second = source.next_frame().await.unwrap();
        assert_eq!(second.data(), frame_bytes(2).as_slice());
        assert_eq!(second.sequence(), 1);
        assert!(second.pts_micros() >= first.pts_micros());

        assert_eq!(
            source.next_frame().await.unwrap_err(),
            MediaError::EndOfStream
        );
        assert_eq!(spawned.load(Ordering::Relaxed), 1);
        assert!(source.is_stopped());
        assert_eq!(source.last_error(), Some("fake x11grab stderr"));
    }

    #[tokio::test]
    async fn short_frame_is_a_typed_capture_error() {
        let mut data = frame_bytes(1);
        data.truncate(data.len() - 1);
        let (mut source, _, killed) = test_source(small_config(), FakeMode::Data(data));

        match source.next_frame().await.unwrap_err() {
            MediaError::Capture { id, message } => {
                assert_eq!(id, "x11");
                assert!(message.contains("11 of 12"), "{message}");
            }
            other => panic!("expected a capture error, got {other:?}"),
        }
        assert_eq!(killed.load(Ordering::Relaxed), 1);
        assert!(source.last_error().is_some());
    }

    #[tokio::test]
    async fn stop_is_idempotent_and_later_reads_are_end_of_stream() {
        let (mut source, spawned, killed) = test_source(small_config(), FakeMode::Data(Vec::new()));

        // Never spawned: stopping is still a clean no-op.
        source.stop().await.unwrap();
        source.stop().await.unwrap();
        assert_eq!(
            source.next_frame().await.unwrap_err(),
            MediaError::EndOfStream
        );
        assert_eq!(spawned.load(Ordering::Relaxed), 0);
        assert_eq!(killed.load(Ordering::Relaxed), 0);

        let (mut source, spawned, killed) =
            test_source(small_config(), FakeMode::Data(frame_bytes(3)));
        source.next_frame().await.unwrap();
        source.stop().await.unwrap();
        source.stop().await.unwrap();
        assert_eq!(
            source.next_frame().await.unwrap_err(),
            MediaError::EndOfStream
        );
        assert_eq!(spawned.load(Ordering::Relaxed), 1);
        assert_eq!(killed.load(Ordering::Relaxed), 1);
    }

    #[tokio::test]
    async fn spawn_failure_is_a_typed_capture_error() {
        let (mut source, _, _) = test_source(
            small_config().with_ffmpeg_bin("/definitely/missing/ffmpeg"),
            FakeMode::Fail(io::ErrorKind::NotFound),
        );

        match source.next_frame().await.unwrap_err() {
            MediaError::Capture { message, .. } => {
                assert!(message.contains("could not start ffmpeg"), "{message}");
                assert!(message.contains(":0.0"), "{message}");
            }
            other => panic!("expected a capture error, got {other:?}"),
        }
        assert!(source.last_error().is_some());
    }

    #[tokio::test]
    async fn first_frame_timeout_kills_the_child() {
        let config = small_config().with_connect_timeout(Duration::from_millis(10));
        let (mut source, _, killed) = test_source(config, FakeMode::Block);

        match source.next_frame().await.unwrap_err() {
            MediaError::Capture { message, .. } => {
                assert!(message.contains("timed out"), "{message}");
            }
            other => panic!("expected a capture error, got {other:?}"),
        }
        assert_eq!(killed.load(Ordering::Relaxed), 1);
        assert!(source.last_error().is_some());
    }

    #[tokio::test(start_paused = true)]
    async fn instant_frames_are_paced_at_the_configured_fps() {
        let config = small_config().with_fps(10);
        let data = frame_bytes(1).repeat(3);
        let (mut source, _, _) = test_source(config, FakeMode::Data(data));

        let start = tokio::time::Instant::now();
        source.next_frame().await.unwrap();
        tokio::time::advance(Duration::from_millis(120)).await;
        source.next_frame().await.unwrap();
        assert_eq!(start.elapsed(), Duration::from_millis(120));
        source.next_frame().await.unwrap();
        // The next frame keeps the original 100 ms cadence rather than
        // adding the 20 ms delay from the previous frame.
        assert!((Duration::from_millis(200)..Duration::from_millis(220)).contains(&start.elapsed()));
    }

    #[tokio::test]
    async fn missing_ffmpeg_binary_is_a_typed_start_error() {
        // Exercise the production spawner without ffmpeg or X11: the executable
        // is absent, so the failure happens before any read.
        let config = small_config().with_ffmpeg_bin("/definitely/missing/ozma-ffmpeg");
        let mut source = X11CaptureSource::new(config).unwrap();

        match source.next_frame().await.unwrap_err() {
            MediaError::Capture { message, .. } => {
                assert!(message.contains("could not start ffmpeg"), "{message}");
            }
            other => panic!("expected a capture error, got {other:?}"),
        }
        assert!(source.last_error().is_some());
    }

    #[tokio::test]
    #[ignore = "needs ffmpeg with x11grab and a live X11 display; set OZMA_X11_TEST=1"]
    async fn real_x11grab_captures_a_frame() {
        if std::env::var("OZMA_X11_TEST").as_deref() != Ok("1") {
            eprintln!("skipping: set OZMA_X11_TEST=1 and expose an X11 display");
            return;
        }
        let display = std::env::var("DISPLAY").unwrap_or_else(|_| ":0".to_owned());
        let config = X11CaptureConfig::new(display)
            .with_dimensions(640, 480)
            .with_fps(5)
            .with_connect_timeout(Duration::from_secs(10));
        let provider = X11CaptureProvider::new(config);

        let capabilities = provider.enumerate().unwrap();
        let mut source = provider.open(&capabilities[0]).unwrap();
        let frame = source.next_frame().await.unwrap();
        assert_eq!(frame.format(), FrameFormat::rgb24(640, 480));
        assert_eq!(frame.data().len(), 640 * 480 * 3);
        let last = source.next_frame().await.unwrap();
        assert!(last.pts_micros() > frame.pts_micros());
        assert_eq!(last.sequence(), frame.sequence() + 1);
        source.stop().await.unwrap();
    }
}
