// SPDX-License-Identifier: AGPL-3.0-only
//! macOS desktop capture provider backed by `/usr/sbin/screencapture`.
//!
//! Uses `screencapture -x -t bmp` so `ozma-node --profile desktop` can capture
//! the primary display in both real Macs and QEMU/KVM macOS VMs (which lack
//! Metal/GPU acceleration for `ScreenCaptureKit`) with zero extra crate deps.

use std::io::Read;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use ozma_media::{CaptureSource, Frame, FrameFormat, MediaError};
use ozma_protocol::{codes, ApiError, CaptureCapability, CaptureKind};

use crate::provider::CaptureProvider;

pub const MACOS_DEFAULT_ID: &str = "macos-desktop0";
pub const MACOS_DEFAULT_NAME: &str = "macOS Desktop";
pub const MACOS_DEFAULT_FPS: u32 = 15;
pub const MACOS_DEFAULT_WIDTH: u32 = 1920;
pub const MACOS_DEFAULT_HEIGHT: u32 = 1080;

static CAPTURE_SEQ: AtomicU64 = AtomicU64::new(0);
const MAX_CAPTURE_BMP_BYTES: u64 = 64 * 1024 * 1024;

/// Discovers and opens the primary macOS display.
#[derive(Clone, Debug)]
pub struct MacOsDisplayProvider {
    fps: u32,
}

impl Default for MacOsDisplayProvider {
    fn default() -> Self {
        Self::new()
    }
}

impl MacOsDisplayProvider {
    pub fn new() -> Self {
        Self {
            fps: MACOS_DEFAULT_FPS,
        }
    }
}

impl CaptureProvider for MacOsDisplayProvider {
    fn kind(&self) -> CaptureKind {
        CaptureKind::PipeWire
    }

    fn enumerate(&self) -> Result<Vec<CaptureCapability>, ApiError> {
        Ok(vec![CaptureCapability {
            id: MACOS_DEFAULT_ID.to_owned(),
            name: MACOS_DEFAULT_NAME.to_owned(),
            kind: CaptureKind::PipeWire,
            formats: vec!["rgb24".to_owned()],
            max_width: MACOS_DEFAULT_WIDTH,
            max_height: MACOS_DEFAULT_HEIGHT,
            max_fps: self.fps,
            compressed: false,
            hdr: false,
            has_audio: false,
        }])
    }

    fn open(&self, capability: &CaptureCapability) -> Result<Box<dyn CaptureSource>, ApiError> {
        if capability.id != MACOS_DEFAULT_ID {
            return Err(ApiError::new(
                codes::NOT_FOUND,
                format!("unknown macOS capture source {:?}", capability.id),
            ));
        }
        Ok(Box::new(MacOsDisplaySource {
            format: FrameFormat::rgb24(MACOS_DEFAULT_WIDTH, MACOS_DEFAULT_HEIGHT),
            interval: Duration::from_secs_f64(1.0 / f64::from(self.fps.max(1))),
            sequence: 0,
            start: Instant::now(),
            next_tick: Instant::now(),
            stopped: false,
        }))
    }
}

/// Active macOS `screencapture` desktop source.
pub struct MacOsDisplaySource {
    format: FrameFormat,
    interval: Duration,
    sequence: u64,
    start: Instant,
    next_tick: Instant,
    stopped: bool,
}

#[async_trait]
impl CaptureSource for MacOsDisplaySource {
    fn id(&self) -> &str {
        MACOS_DEFAULT_ID
    }

    fn format(&self) -> FrameFormat {
        self.format
    }

    async fn next_frame(&mut self) -> Result<Frame, MediaError> {
        if self.stopped {
            return Err(MediaError::EndOfStream);
        }

        let now = Instant::now();
        if self.next_tick > now {
            tokio::time::sleep(self.next_tick - now).await;
        }
        self.next_tick += self.interval;

        let (w, h, rgb) = tokio::task::spawn_blocking(capture_bmp_rgb24)
            .await
            .map_err(|e| {
                MediaError::capture(MACOS_DEFAULT_ID, format!("capture join failed: {e}"))
            })??;

        self.format = FrameFormat::rgb24(w, h);
        let seq = self.sequence;
        self.sequence = self.sequence.wrapping_add(1);
        let pts_micros = self.start.elapsed().as_micros() as u64;

        Frame::with_data(self.format, pts_micros, seq, true, rgb)
    }

    async fn stop(&mut self) -> Result<(), MediaError> {
        self.stopped = true;
        Ok(())
    }
}

fn capture_bmp_rgb24() -> Result<(u32, u32, Vec<u8>), MediaError> {
    let seq = CAPTURE_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = std::env::temp_dir().join(format!("ozma-macos-cap-{}-{seq}.bmp", std::process::id()));
    let status = std::process::Command::new("/usr/sbin/screencapture")
        .args(["-x", "-t", "bmp"])
        .arg(&tmp)
        .status()
        .map_err(|e| MediaError::capture(MACOS_DEFAULT_ID, format!("screencapture failed: {e}")))?;

    let bytes = read_capture_bmp(&tmp);
    let _ = std::fs::remove_file(&tmp);

    if !status.success() {
        return Err(MediaError::capture(
            MACOS_DEFAULT_ID,
            format!("screencapture exited with {status}"),
        ));
    }
    let bmp = bytes.map_err(|e| {
        MediaError::capture(
            MACOS_DEFAULT_ID,
            format!("read screencapture bmp failed: {e}"),
        )
    })?;
    parse_bmp_rgb24(&bmp)
}

fn read_capture_bmp(path: &std::path::Path) -> std::io::Result<Vec<u8>> {
    read_capture_bmp_with_limit(path, MAX_CAPTURE_BMP_BYTES)
}

fn read_capture_bmp_with_limit(path: &std::path::Path, limit: u64) -> std::io::Result<Vec<u8>> {
    let mut file = std::fs::File::open(path)?;
    let mut bytes = Vec::new();
    file.by_ref().take(limit + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > limit {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "screencapture BMP exceeds the configured limit",
        ));
    }
    Ok(bytes)
}

/// Parse an uncompressed 24-bit or 32-bit BMP into packed top-down RGB24.
pub fn parse_bmp_rgb24(bmp: &[u8]) -> Result<(u32, u32, Vec<u8>), MediaError> {
    const MAX_DIMENSION: usize = 16_384;
    const MAX_RGB_BYTES: usize = 64 * 1024 * 1024;
    if bmp.len() < 54 || &bmp[0..2] != b"BM" {
        return Err(MediaError::capture(MACOS_DEFAULT_ID, "invalid BMP header"));
    }
    let data_offset = u32::from_le_bytes([bmp[10], bmp[11], bmp[12], bmp[13]]) as usize;
    let width_i32 = i32::from_le_bytes([bmp[18], bmp[19], bmp[20], bmp[21]]);
    let height_i32 = i32::from_le_bytes([bmp[22], bmp[23], bmp[24], bmp[25]]);
    let bpp = u16::from_le_bytes([bmp[28], bmp[29]]);
    let compression = u32::from_le_bytes([bmp[30], bmp[31], bmp[32], bmp[33]]);

    if width_i32 <= 0 || height_i32 == 0 || (compression != 0 && compression != 3) {
        return Err(MediaError::capture(
            MACOS_DEFAULT_ID,
            format!("unsupported BMP geometry/compression ({width_i32}x{height_i32}, comp={compression})"),
        ));
    }
    let width = width_i32 as usize;
    let top_down = height_i32 < 0;
    let height = height_i32.unsigned_abs() as usize;
    if width > MAX_DIMENSION || height > MAX_DIMENSION {
        return Err(MediaError::capture(
            MACOS_DEFAULT_ID,
            format!("BMP geometry exceeds {MAX_DIMENSION}x{MAX_DIMENSION}"),
        ));
    }
    let rgb_bytes = width
        .checked_mul(height)
        .and_then(|pixels| pixels.checked_mul(3))
        .ok_or_else(|| MediaError::capture(MACOS_DEFAULT_ID, "BMP RGB output size overflows"))?;
    if rgb_bytes > MAX_RGB_BYTES {
        return Err(MediaError::capture(
            MACOS_DEFAULT_ID,
            format!("BMP RGB output exceeds {MAX_RGB_BYTES} bytes"),
        ));
    }
    let bytes_per_px = match bpp {
        24 => 3,
        32 => 4,
        _ => {
            return Err(MediaError::capture(
                MACOS_DEFAULT_ID,
                format!("unsupported BMP bpp: {bpp}"),
            ))
        }
    };
    let row_stride = width
        .checked_mul(bytes_per_px)
        .and_then(|bytes| bytes.div_ceil(4).checked_mul(4))
        .ok_or_else(|| MediaError::capture(MACOS_DEFAULT_ID, "BMP row stride overflows"))?;
    let needed = data_offset
        .checked_add(row_stride.checked_mul(height).ok_or_else(|| {
            MediaError::capture(MACOS_DEFAULT_ID, "BMP pixel data size overflows")
        })?)
        .ok_or_else(|| MediaError::capture(MACOS_DEFAULT_ID, "BMP pixel data size overflows"))?;
    if bmp.len() < needed {
        return Err(MediaError::capture(
            MACOS_DEFAULT_ID,
            "truncated BMP pixel data",
        ));
    }

    let mut rgb = Vec::with_capacity(rgb_bytes);
    for y in 0..height {
        let src_y = if top_down { y } else { height - 1 - y };
        let row = &bmp[data_offset + src_y * row_stride
            ..data_offset + src_y * row_stride + width * bytes_per_px];
        for px in row.chunks_exact(bytes_per_px) {
            rgb.push(px[2]);
            rgb.push(px[1]);
            rgb.push(px[0]);
        }
    }
    Ok((width as u32, height as u32, rgb))
}

#[cfg(test)]
mod tests {
    use super::{parse_bmp_rgb24, read_capture_bmp_with_limit};
    use std::io::Write;

    #[test]
    fn rejects_bmp_dimensions_before_allocating() {
        let mut bmp = vec![0u8; 54];
        bmp[0..2].copy_from_slice(b"BM");
        bmp[18..22].copy_from_slice(&i32::MAX.to_le_bytes());
        bmp[22..26].copy_from_slice(&i32::MAX.to_le_bytes());
        bmp[28..30].copy_from_slice(&24u16.to_le_bytes());
        assert!(parse_bmp_rgb24(&bmp).is_err());
    }

    #[test]
    fn rejects_bmp_rgb_output_before_allocating() {
        let mut bmp = vec![0u8; 54];
        bmp[0..2].copy_from_slice(b"BM");
        bmp[18..22].copy_from_slice(&16_384i32.to_le_bytes());
        bmp[22..26].copy_from_slice(&16_384i32.to_le_bytes());
        bmp[28..30].copy_from_slice(&24u16.to_le_bytes());
        assert!(parse_bmp_rgb24(&bmp)
            .expect_err("oversized RGB output must be rejected")
            .to_string()
            .contains("RGB output exceeds"));
    }

    #[test]
    fn rejects_capture_bmp_that_exceeds_read_limit() {
        let path =
            std::env::temp_dir().join(format!("ozma-capture-test-{}.bmp", std::process::id()));
        let mut file = std::fs::File::create(&path).expect("create test BMP");
        file.write_all(b"12345").expect("write test BMP");
        drop(file);
        let result = read_capture_bmp_with_limit(&path, 4);
        let _ = std::fs::remove_file(&path);
        assert!(result.is_err());
    }
}
