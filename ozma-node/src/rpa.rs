// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! RPA helper primitives shared by the controller compatibility routes.
//!
//! This module deliberately contains no automation policy: it maps the
//! Python node's key names/modifier bits to HID usages and runs the optional
//! `tesseract` CLI over a real captured JPEG. The HTTP layer owns auth,
//! capability advertisement, and typed errors.
//!
//! OCR is best-effort and never synthesized: when the binary is absent the
//! caller returns a typed 503; when it runs, the returned text is exactly what
//! tesseract wrote to stdout (trailing whitespace trimmed). Input, frame
//! bytes, pixel count, and output are all bounded.

use std::io::{self, Cursor};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};
use tokio::process::Command;

use ozma_display_ir::scene::{NodeRole, NodeSource, PhysicalNode, PhysicalScene, Rect};

use crate::keyboard_layout::key_event;

/// Bound for one tesseract invocation (spawn + read + wait).
pub const DEFAULT_OCR_TIMEOUT: Duration = Duration::from_secs(20);
/// Largest JPEG accepted for OCR (16 MiB).
pub const MAX_OCR_FRAME_BYTES: usize = 16 * 1024 * 1024;
/// Largest captured frame accepted for OCR (8192x4096 pixels).
pub const MAX_OCR_PIXELS: u64 = 8192 * 4096;
/// Largest tesseract stdout accepted (1 MiB).
pub const MAX_OCR_TEXT_BYTES: usize = 1024 * 1024;
const MAX_OCR_STDERR_BYTES: usize = 8 * 1024;

/// A bounded text box produced by Tesseract TSV output.
#[derive(Clone, Debug, PartialEq, serde::Serialize)]
pub struct OcrTextRegion {
    pub text: String,
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
    pub confidence: f32,
}

/// Converts OCR text boxes into a clipped, spatially grouped [`PhysicalScene`].
pub fn ocr_regions_to_scene(
    viewport_width: u32,
    viewport_height: u32,
    regions: &[OcrTextRegion],
) -> PhysicalScene {
    let nodes = regions
        .iter()
        .enumerate()
        .map(|(idx, r)| {
            PhysicalNode::leaf(
                format!("ocr-{idx}"),
                Rect::new(r.x as i32, r.y as i32, r.width, r.height),
                NodeRole::Text,
                NodeSource::Ocr,
            )
            .with_label(r.text.clone())
            .with_confidence((r.confidence / 100.0).clamp(0.0, 1.0))
        })
        .collect();
    let mut scene = PhysicalScene::new(Rect::new(0, 0, viewport_width, viewport_height), nodes);
    scene.clip_to_viewport();
    scene.group_spatially();
    scene
}

/// Optional tesseract control attached to [`crate::controller_compat::ConnectionState`].
///
/// `detect()` resolves `tesseract` on `PATH`; `unavailable()` and
/// `with_program()` make the route deterministic in tests and on nodes that
/// intentionally do not install OCR.
#[derive(Clone, Debug)]
pub struct OcrControl {
    program: Option<PathBuf>,
    timeout: Duration,
}

impl Default for OcrControl {
    fn default() -> Self {
        Self::detect()
    }
}

impl OcrControl {
    /// Use `tesseract` from `PATH` if it is installed.
    pub fn detect() -> Self {
        Self {
            program: find_executable("tesseract"),
            timeout: DEFAULT_OCR_TIMEOUT,
        }
    }

    /// Report OCR as unavailable; the route answers `rpa.ocr-unavailable`.
    pub fn unavailable() -> Self {
        Self {
            program: None,
            timeout: DEFAULT_OCR_TIMEOUT,
        }
    }

    /// Use an explicit tesseract-compatible program path.
    ///
    /// This is primarily for tests that install a fake CLI; production uses
    /// [`Self::detect`].
    pub fn with_program(program: impl Into<PathBuf>) -> Self {
        Self {
            program: Some(program.into()),
            timeout: DEFAULT_OCR_TIMEOUT,
        }
    }

    /// Bound the whole OCR invocation.
    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    /// Whether an OCR program is configured.
    pub fn is_available(&self) -> bool {
        self.program.is_some()
    }

    /// Resolved program path, when available.
    pub fn program(&self) -> Option<&Path> {
        self.program.as_deref()
    }

    /// OCR one captured JPEG frame and return tesseract's text.
    ///
    /// The frame is piped on stdin, so no temporary image is written. The
    /// output is bounded and trimmed; an empty screen yields an empty string,
    /// never invented text.
    pub async fn recognise(
        &self,
        jpeg: &[u8],
        width: u32,
        height: u32,
    ) -> Result<String, OcrError> {
        let Some(program) = self.program.as_ref() else {
            return Err(OcrError::Unavailable);
        };
        if jpeg.len() > MAX_OCR_FRAME_BYTES {
            return Err(OcrError::FrameTooLarge {
                bytes: jpeg.len(),
                limit: MAX_OCR_FRAME_BYTES,
            });
        }
        let pixels = u64::from(width) * u64::from(height);
        if pixels > MAX_OCR_PIXELS {
            return Err(OcrError::FrameTooManyPixels {
                width,
                height,
                limit: MAX_OCR_PIXELS,
            });
        }

        let output =
            run_tesseract(program, &["--psm", "3", "-l", "eng"], jpeg, self.timeout).await?;

        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(OcrError::Failed {
                status: output.status.to_string(),
                stderr: truncate_chars(stderr.trim(), 512),
            });
        }
        if output.stdout.len() > MAX_OCR_TEXT_BYTES {
            return Err(OcrError::OutputTooLarge {
                bytes: output.stdout.len(),
                limit: MAX_OCR_TEXT_BYTES,
            });
        }

        Ok(String::from_utf8_lossy(&output.stdout)
            .trim_end()
            .to_owned())
    }

    /// OCR a frame into line-level text boxes using Tesseract's TSV output.
    /// Only word rows with confidence above 30 are included; adjacent words
    /// from the same line are merged into one box for substring matching.
    pub async fn recognise_regions(
        &self,
        jpeg: &[u8],
        width: u32,
        height: u32,
    ) -> Result<Vec<OcrTextRegion>, OcrError> {
        let Some(program) = self.program.as_ref() else {
            return Err(OcrError::Unavailable);
        };
        validate_ocr_frame(jpeg, width, height)?;

        let output = run_tesseract(
            program,
            &["--psm", "3", "-l", "eng", "tsv"],
            jpeg,
            self.timeout,
        )
        .await?;
        if !output.status.success() {
            return Err(OcrError::Failed {
                status: output.status.to_string(),
                stderr: truncate_chars(String::from_utf8_lossy(&output.stderr).trim(), 512),
            });
        }
        if output.stdout.len() > MAX_OCR_TEXT_BYTES {
            return Err(OcrError::OutputTooLarge {
                bytes: output.stdout.len(),
                limit: MAX_OCR_TEXT_BYTES,
            });
        }
        parse_tesseract_tsv(&output.stdout)
    }
}

struct TesseractOutput {
    status: std::process::ExitStatus,
    stdout: Vec<u8>,
    stderr: Vec<u8>,
}

/// Run Tesseract while retaining bounded stdout/stderr. Readers keep draining
/// after reaching their cap so a noisy child cannot block on a full pipe.
async fn run_tesseract(
    program: &Path,
    args: &[&str],
    jpeg: &[u8],
    timeout: Duration,
) -> Result<TesseractOutput, OcrError> {
    let mut child = Command::new(program)
        .arg("stdin")
        .arg("stdout")
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .map_err(OcrError::Spawn)?;
    let mut stdin = child.stdin.take().ok_or_else(|| {
        OcrError::Spawn(io::Error::new(
            io::ErrorKind::BrokenPipe,
            "missing tesseract stdin",
        ))
    })?;
    let mut stdout = child.stdout.take().ok_or_else(|| {
        OcrError::Spawn(io::Error::new(
            io::ErrorKind::BrokenPipe,
            "missing tesseract stdout",
        ))
    })?;
    let mut stderr = child.stderr.take().ok_or_else(|| {
        OcrError::Spawn(io::Error::new(
            io::ErrorKind::BrokenPipe,
            "missing tesseract stderr",
        ))
    })?;
    let stdout_reader =
        tokio::spawn(async move { read_capped(&mut stdout, MAX_OCR_TEXT_BYTES + 1).await });
    let stderr_reader =
        tokio::spawn(async move { read_capped(&mut stderr, MAX_OCR_STDERR_BYTES).await });
    stdin.write_all(jpeg).await.map_err(OcrError::Io)?;
    drop(stdin);

    match tokio::time::timeout(timeout, async {
        let status = child.wait().await.map_err(OcrError::Spawn)?;
        let stdout = stdout_reader
            .await
            .map_err(|e| OcrError::Spawn(io::Error::other(e)))?
            .map_err(OcrError::Io)?;
        let stderr = stderr_reader
            .await
            .map_err(|e| OcrError::Spawn(io::Error::other(e)))?
            .map_err(OcrError::Io)?;
        Ok::<_, OcrError>(TesseractOutput {
            status,
            stdout,
            stderr,
        })
    })
    .await
    {
        Ok(result) => result,
        Err(_) => Err(OcrError::Timeout { timeout }),
    }
}

async fn read_capped(reader: &mut (impl AsyncRead + Unpin), cap: usize) -> io::Result<Vec<u8>> {
    let mut kept = Vec::with_capacity(cap.min(16 * 1024));
    let mut buffer = [0u8; 8192];
    loop {
        let read = reader.read(&mut buffer).await?;
        if read == 0 {
            return Ok(kept);
        }
        let retain = (cap - kept.len()).min(read);
        kept.extend_from_slice(&buffer[..retain]);
    }
}

fn validate_ocr_frame(jpeg: &[u8], width: u32, height: u32) -> Result<(), OcrError> {
    if jpeg.len() > MAX_OCR_FRAME_BYTES {
        return Err(OcrError::FrameTooLarge {
            bytes: jpeg.len(),
            limit: MAX_OCR_FRAME_BYTES,
        });
    }
    let pixels = u64::from(width) * u64::from(height);
    if pixels > MAX_OCR_PIXELS {
        return Err(OcrError::FrameTooManyPixels {
            width,
            height,
            limit: MAX_OCR_PIXELS,
        });
    }
    Ok(())
}

fn parse_tesseract_tsv(tsv: &[u8]) -> Result<Vec<OcrTextRegion>, OcrError> {
    let text = std::str::from_utf8(tsv).map_err(|_| OcrError::InvalidTsv)?;
    let mut regions: Vec<OcrTextRegion> = Vec::new();
    let mut previous_line: Option<(u32, u32, u32, u32)> = None;
    for row in text.lines().skip(1) {
        let columns: Vec<&str> = row.splitn(12, '\t').collect();
        if columns.len() != 12 || columns[0] != "5" {
            previous_line = None;
            continue;
        }
        let confidence = columns[10].parse::<f32>().unwrap_or(-1.0);
        let word = columns[11].trim();
        if !confidence.is_finite() || confidence <= 30.0 || word.is_empty() {
            previous_line = None;
            continue;
        }
        let line = (
            columns[1].parse().unwrap_or(0),
            columns[2].parse().unwrap_or(0),
            columns[3].parse().unwrap_or(0),
            columns[4].parse().unwrap_or(0),
        );
        let x = columns[6].parse::<u32>().unwrap_or(0);
        let y = columns[7].parse::<u32>().unwrap_or(0);
        let width = columns[8].parse::<u32>().unwrap_or(0);
        let height = columns[9].parse::<u32>().unwrap_or(0);
        if previous_line == Some(line) {
            if let Some(region) = regions.last_mut() {
                region.text.push(' ');
                region.text.push_str(word);
                let right = region
                    .x
                    .saturating_add(region.width)
                    .max(x.saturating_add(width));
                let bottom = region
                    .y
                    .saturating_add(region.height)
                    .max(y.saturating_add(height));
                region.x = region.x.min(x);
                region.y = region.y.min(y);
                region.width = right.saturating_sub(region.x);
                region.height = bottom.saturating_sub(region.y);
                region.confidence = region.confidence.min(confidence);
            }
        } else {
            regions.push(OcrTextRegion {
                text: word.to_owned(),
                x,
                y,
                width,
                height,
                confidence,
            });
        }
        previous_line = Some(line);
    }
    Ok(regions)
}

/// OCR failures mapped to typed HTTP responses by the compatibility layer.
#[derive(Debug, thiserror::Error)]
pub enum OcrError {
    /// No tesseract binary was found or configured.
    #[error("tesseract is not installed or not on PATH")]
    Unavailable,
    /// The JPEG exceeded [`MAX_OCR_FRAME_BYTES`].
    #[error("frame is {bytes} bytes; the OCR limit is {limit} bytes")]
    FrameTooLarge {
        /// Actual JPEG length.
        bytes: usize,
        /// Accepted maximum.
        limit: usize,
    },
    /// The captured dimensions exceeded [`MAX_OCR_PIXELS`].
    #[error("frame is {width}x{height}; the OCR pixel limit is {limit}")]
    FrameTooManyPixels {
        /// Frame width.
        width: u32,
        /// Frame height.
        height: u32,
        /// Accepted maximum pixel count.
        limit: u64,
    },
    /// The process could not be spawned or waited for.
    #[error("running tesseract failed: {0}")]
    Spawn(#[source] io::Error),
    /// Writing the frame to the process failed.
    #[error("writing the OCR frame to tesseract failed: {0}")]
    Io(#[source] io::Error),
    /// The process exceeded the configured bound.
    #[error("tesseract did not finish within {timeout:?}")]
    Timeout {
        /// Bound that elapsed.
        timeout: Duration,
    },
    /// The process exited non-zero.
    #[error("tesseract exited with {status}: {stderr}")]
    Failed {
        /// Exit status.
        status: String,
        /// Bounded stderr excerpt.
        stderr: String,
    },
    /// Tesseract wrote more text than [`MAX_OCR_TEXT_BYTES`].
    #[error("tesseract produced {bytes} bytes of text; the limit is {limit} bytes")]
    OutputTooLarge {
        /// Actual stdout length.
        bytes: usize,
        /// Accepted maximum.
        limit: usize,
    },
    /// Tesseract TSV output was not valid UTF-8.
    #[error("tesseract produced invalid UTF-8 TSV output")]
    InvalidTsv,
}

/// Map the Python node's named key spellings to USB HID keyboard usages.
///
/// Single printable characters are handled by the caller through the selected
/// keyboard layout, not here, so dead keys and AltGr remain layout-aware.
pub fn named_key_usage(name: &str) -> Option<u8> {
    let name = name.trim().to_ascii_lowercase();
    let usage = match name.as_str() {
        "enter" | "return" => 0x28,
        "esc" | "escape" => 0x29,
        "backspace" | "back" => 0x2A,
        "tab" => 0x2B,
        "space" | "spacebar" => 0x2C,
        "capslock" | "caps" => 0x39,
        "printscreen" | "print" => 0x46,
        "scrolllock" | "scroll" => 0x47,
        "pause" => 0x48,
        "insert" | "ins" => 0x49,
        "home" => 0x4A,
        "pageup" | "pgup" => 0x4B,
        "delete" | "del" => 0x4C,
        "end" => 0x4D,
        "pagedown" | "pgdn" => 0x4E,
        "right" | "arrowright" => 0x4F,
        "left" | "arrowleft" => 0x50,
        "down" | "arrowdown" => 0x51,
        "up" | "arrowup" => 0x52,
        "numlock" => 0x53,
        "menu" | "apps" => 0x65,
        "minus" | "hyphen" => 0x2D,
        "equal" | "equals" => 0x2E,
        "leftbracket" => 0x2F,
        "rightbracket" => 0x30,
        "backslash" => 0x31,
        "semicolon" => 0x33,
        "apostrophe" | "quote" => 0x34,
        "grave" | "backtick" => 0x35,
        "comma" => 0x36,
        "period" | "dot" => 0x37,
        "slash" => 0x38,
        _ => {
            let function = name.strip_prefix('f')?.parse::<u8>().ok()?;
            if !(1..=12).contains(&function) {
                return None;
            }
            0x3A + (function - 1)
        }
    };
    Some(usage)
}

/// Map a modifier name to the USB HID boot-keyboard modifier bit.
pub fn modifier_bit(name: &str) -> Option<u8> {
    let bit = match name.trim().to_ascii_lowercase().as_str() {
        "ctrl" | "control" => 0x01,
        "shift" => 0x02,
        "alt" => 0x04,
        "meta" | "gui" | "win" | "super" | "command" | "cmd" => 0x08,
        "rightctrl" | "rctrl" => 0x10,
        "rightshift" | "rshift" => 0x20,
        "altgr" | "rightalt" | "ralt" => 0x40,
        "rightgui" | "rightmeta" | "rwin" => 0x80,
        _ => return None,
    };
    Some(bit)
}

/// Modifier HID usages for a boot-keyboard modifier bitmask, in press order.
pub fn modifier_usages(bits: u8) -> Vec<u8> {
    const MODIFIERS: [(u8, u8); 8] = [
        (0x01, 0xE0), // left ctrl
        (0x02, 0xE1), // left shift
        (0x04, 0xE2), // left alt
        (0x08, 0xE3), // left gui
        (0x10, 0xE4), // right ctrl
        (0x20, 0xE5), // right shift
        (0x40, 0xE6), // right alt / AltGr
        (0x80, 0xE7), // right gui
    ];
    MODIFIERS
        .iter()
        .filter(|(bit, _)| bits & bit != 0)
        .map(|(_, usage)| *usage)
        .collect()
}

/// Build one balanced key press/release with the requested modifier bits.
///
/// Modifiers are pressed in canonical order, released in reverse, and the key
/// itself is held by the caller between the down/up halves.
pub fn key_events(usage: u8, modifier_bits: u8) -> Vec<ozma_protocol::input::InputEvent> {
    let modifiers = modifier_usages(modifier_bits);
    let mut events = Vec::with_capacity(2 + modifiers.len() * 2);
    for &modifier in &modifiers {
        events.push(key_event(u32::from(modifier), true));
    }
    events.push(key_event(u32::from(usage), true));
    events.push(key_event(u32::from(usage), false));
    for &modifier in modifiers.iter().rev() {
        events.push(key_event(u32::from(modifier), false));
    }
    events
}

fn default_marker_tolerance() -> u8 {
    32
}

fn default_marker_min_coverage() -> f32 {
    0.4
}

/// Configurable visual/pixel/contrast marker for headless or bitmap BIOS detection.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct BiosBitmapMarker {
    /// Optional human-readable marker name reported in `matched_marker`.
    #[serde(default)]
    pub name: Option<String>,
    /// Region left coordinate (pixels, or normalized `0.0..=1.0` when `normalized` is true).
    #[serde(default)]
    pub x: f32,
    /// Region top coordinate (pixels, or normalized `0.0..=1.0` when `normalized` is true).
    #[serde(default)]
    pub y: f32,
    /// Region width (`0.0` defaults to full remaining width).
    #[serde(default)]
    pub width: f32,
    /// Region height (`0.0` defaults to full remaining height).
    #[serde(default)]
    pub height: f32,
    /// Interpret `x`, `y`, `width`, `height` as `0.0..=1.0` fractions of frame dimensions.
    #[serde(default)]
    pub normalized: bool,
    /// Optional target RGB color `[r, g, b]` to match within the region.
    #[serde(default)]
    pub rgb: Option<[u8; 3]>,
    /// Per-channel tolerance for `rgb` matching (default `32`).
    #[serde(default = "default_marker_tolerance")]
    pub tolerance: u8,
    /// Minimum fraction (`0.0..=1.0`) of sampled pixels matching `rgb` (default `0.4`).
    #[serde(default = "default_marker_min_coverage")]
    pub min_coverage: f32,
    /// Optional minimum luma contrast (`max_luma - min_luma`, `0.0..=255.0`) in the region.
    #[serde(default)]
    pub min_contrast: Option<f32>,
}

/// Result of a bitmap BIOS screen marker or heuristic signature match.
#[derive(Clone, Debug, PartialEq, serde::Serialize)]
pub struct BiosBitmapMatch {
    pub marker: String,
    pub confidence: f32,
    pub blue_coverage: f32,
    pub edge_ratio: f32,
    pub header_contrast: f32,
}

/// Errors produced when decoding a frame for bitmap BIOS detection.
#[derive(Debug, thiserror::Error)]
pub enum BiosBitmapError {
    #[error("frame is {bytes} bytes; the bitmap limit is {limit} bytes")]
    FrameTooLarge { bytes: usize, limit: usize },
    #[error("frame is {width}x{height}; the bitmap pixel limit is {limit}")]
    FrameTooManyPixels { width: u32, height: u32, limit: u64 },
    #[error("invalid or unsupported JPEG frame: {0}")]
    Decode(String),
}

struct DecodedRgbFrame {
    width: u32,
    height: u32,
    rgb: Vec<u8>,
}

fn decode_jpeg_rgb(jpeg: &[u8]) -> Result<DecodedRgbFrame, BiosBitmapError> {
    if jpeg.len() > MAX_OCR_FRAME_BYTES {
        return Err(BiosBitmapError::FrameTooLarge {
            bytes: jpeg.len(),
            limit: MAX_OCR_FRAME_BYTES,
        });
    }
    let mut decoder = jpeg_decoder::Decoder::new(Cursor::new(jpeg));
    let pixels = decoder
        .decode()
        .map_err(|error| BiosBitmapError::Decode(error.to_string()))?;
    let info = decoder
        .info()
        .ok_or_else(|| BiosBitmapError::Decode("missing JPEG frame info".to_owned()))?;
    let width = u32::from(info.width);
    let height = u32::from(info.height);
    if width == 0 || height == 0 {
        return Err(BiosBitmapError::Decode(
            "JPEG frame has zero width or height".to_owned(),
        ));
    }
    let pixel_count = u64::from(width) * u64::from(height);
    if pixel_count > MAX_OCR_PIXELS {
        return Err(BiosBitmapError::FrameTooManyPixels {
            width,
            height,
            limit: MAX_OCR_PIXELS,
        });
    }
    let rgb = match info.pixel_format {
        jpeg_decoder::PixelFormat::RGB24 => pixels,
        jpeg_decoder::PixelFormat::L8 => {
            let mut out = Vec::with_capacity(pixels.len() * 3);
            for l in pixels {
                out.extend_from_slice(&[l, l, l]);
            }
            out
        }
        jpeg_decoder::PixelFormat::L16 => {
            let mut out = Vec::with_capacity((pixels.len() / 2) * 3);
            for idx in 0..(pixels.len() / 2) {
                let l = pixels[idx * 2];
                out.extend_from_slice(&[l, l, l]);
            }
            out
        }
        jpeg_decoder::PixelFormat::CMYK32 => {
            let mut out = Vec::with_capacity((pixels.len() / 4) * 3);
            for idx in 0..(pixels.len() / 4) {
                let cmyk = &pixels[idx * 4..(idx + 1) * 4];
                let c = u16::from(cmyk[0]);
                let m = u16::from(cmyk[1]);
                let y = u16::from(cmyk[2]);
                let k = u16::from(cmyk[3]);
                let r = (255 - ((c * (255 - k)) / 255 + k).min(255)) as u8;
                let g = (255 - ((m * (255 - k)) / 255 + k).min(255)) as u8;
                let b = (255 - ((y * (255 - k)) / 255 + k).min(255)) as u8;
                out.extend_from_slice(&[r, g, b]);
            }
            out
        }
    };
    let expected_rgb_bytes = usize::try_from(pixel_count)
        .ok()
        .and_then(|pixels| pixels.checked_mul(3))
        .ok_or_else(|| {
            BiosBitmapError::Decode("decoded dimensions exceed addressable RGB storage".to_owned())
        })?;
    if rgb.len() < expected_rgb_bytes {
        return Err(BiosBitmapError::Decode(
            "decoded pixel buffer shorter than dimensions".to_owned(),
        ));
    }
    Ok(DecodedRgbFrame { width, height, rgb })
}

#[inline]
fn rgb_luma(r: u8, g: u8, b: u8) -> f32 {
    0.299 * f32::from(r) + 0.587 * f32::from(g) + 0.114 * f32::from(b)
}

fn resolve_marker_rect(
    marker: &BiosBitmapMarker,
    width: u32,
    height: u32,
) -> Option<(u32, u32, u32, u32)> {
    let wf = width as f32;
    let hf = height as f32;
    let (x, y, w, h) = if marker.normalized {
        (
            (marker.x.clamp(0.0, 1.0) * wf).round() as u32,
            (marker.y.clamp(0.0, 1.0) * hf).round() as u32,
            if marker.width <= 0.0 {
                width
            } else {
                (marker.width.clamp(0.0, 1.0) * wf).round() as u32
            },
            if marker.height <= 0.0 {
                height
            } else {
                (marker.height.clamp(0.0, 1.0) * hf).round() as u32
            },
        )
    } else {
        (
            marker.x.max(0.0).round() as u32,
            marker.y.max(0.0).round() as u32,
            if marker.width <= 0.0 {
                width
            } else {
                marker.width.max(0.0).round() as u32
            },
            if marker.height <= 0.0 {
                height
            } else {
                marker.height.max(0.0).round() as u32
            },
        )
    };
    if x >= width || y >= height {
        return None;
    }
    let rw = w.min(width - x);
    let rh = h.min(height - y);
    if rw == 0 || rh == 0 {
        return None;
    }
    Some((x, y, rw, rh))
}

/// Detect a BIOS/UEFI screen from a captured JPEG using configurable pixel/contrast
/// markers or built-in BIOS visual heuristics (classic BIOS blue UI or structured
/// high-contrast header+body layout).
pub fn detect_bios_bitmap_screen(
    jpeg: &[u8],
    markers: &[BiosBitmapMarker],
) -> Result<Option<BiosBitmapMatch>, BiosBitmapError> {
    let frame = decode_jpeg_rgb(jpeg)?;
    let w = frame.width as usize;

    if !markers.is_empty() {
        for (idx, marker) in markers.iter().enumerate() {
            if marker.rgb.is_none() && marker.min_contrast.is_none() {
                continue;
            }
            let Some((rx, ry, rw, rh)) = resolve_marker_rect(marker, frame.width, frame.height)
            else {
                continue;
            };
            let stride = ((rw.max(rh) / 128).max(1)) as usize;
            let mut total = 0usize;
            let mut color_hits = 0usize;
            let mut min_luma = f32::MAX;
            let mut max_luma = f32::MIN;
            let tol = i16::from(marker.tolerance);
            for py in (ry as usize..(ry + rh) as usize).step_by(stride) {
                for px in (rx as usize..(rx + rw) as usize).step_by(stride) {
                    let offset = (py * w + px) * 3;
                    let r = frame.rgb[offset];
                    let g = frame.rgb[offset + 1];
                    let b = frame.rgb[offset + 2];
                    let luma = rgb_luma(r, g, b);
                    min_luma = min_luma.min(luma);
                    max_luma = max_luma.max(luma);
                    if let Some([tr, tg, tb]) = marker.rgb {
                        if (i16::from(r) - i16::from(tr)).abs() <= tol
                            && (i16::from(g) - i16::from(tg)).abs() <= tol
                            && (i16::from(b) - i16::from(tb)).abs() <= tol
                        {
                            color_hits += 1;
                        }
                    }
                    total += 1;
                }
            }
            if total == 0 {
                continue;
            }
            let coverage = color_hits as f32 / total as f32;
            let contrast = (max_luma - min_luma).max(0.0);
            let rgb_ok = marker
                .rgb
                .is_none_or(|_| coverage >= marker.min_coverage.clamp(0.0, 1.0));
            let contrast_ok = marker.min_contrast.is_none_or(|min_c| contrast >= min_c);
            if rgb_ok && contrast_ok {
                let name = marker
                    .name
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToOwned::to_owned)
                    .unwrap_or_else(|| format!("bitmap:marker-{idx}"));
                let confidence = if marker.rgb.is_some() {
                    coverage.clamp(0.0, 1.0)
                } else {
                    (contrast / 255.0).clamp(0.0, 1.0)
                };
                return Ok(Some(BiosBitmapMatch {
                    marker: name,
                    confidence,
                    blue_coverage: 0.0,
                    edge_ratio: 0.0,
                    header_contrast: contrast,
                }));
            }
        }
        return Ok(None);
    }

    let stride = ((frame.width.max(frame.height) / 160).max(1)) as usize;
    let header_end = ((frame.height as usize) * 15 / 100).max(1);
    let body_start = ((frame.height as usize) * 20 / 100).min(frame.height as usize);
    let body_end = ((frame.height as usize) * 80 / 100).min(frame.height as usize);

    let mut total = 0usize;
    let mut blue_pixels = 0usize;
    let mut bright_pixels = 0usize;
    let mut edge_hits = 0usize;
    let mut edge_total = 0usize;
    let mut min_luma = f32::MAX;
    let mut max_luma = f32::MIN;
    let mut header_luma_sum = 0.0f64;
    let mut header_count = 0usize;
    let mut body_luma_sum = 0.0f64;
    let mut body_count = 0usize;

    for py in (0..frame.height as usize).step_by(stride) {
        let mut prev_luma: Option<f32> = None;
        for px in (0..w).step_by(stride) {
            let offset = (py * w + px) * 3;
            let r = frame.rgb[offset];
            let g = frame.rgb[offset + 1];
            let b = frame.rgb[offset + 2];
            let luma = rgb_luma(r, g, b);
            min_luma = min_luma.min(luma);
            max_luma = max_luma.max(luma);
            if b >= 70 && i16::from(b) > i16::from(r) + 25 && i16::from(b) > i16::from(g) + 10 {
                blue_pixels += 1;
            }
            if luma >= 165.0 {
                bright_pixels += 1;
            }
            if let Some(prev) = prev_luma {
                edge_total += 1;
                if (luma - prev).abs() >= 40.0 {
                    edge_hits += 1;
                }
            }
            prev_luma = Some(luma);
            if py < header_end {
                header_luma_sum += f64::from(luma);
                header_count += 1;
            } else if py >= body_start && py < body_end {
                body_luma_sum += f64::from(luma);
                body_count += 1;
            }
            total += 1;
        }
    }

    if total == 0 {
        return Ok(None);
    }
    let blue_coverage = blue_pixels as f32 / total as f32;
    let bright_coverage = bright_pixels as f32 / total as f32;
    let edge_ratio = if edge_total > 0 {
        edge_hits as f32 / edge_total as f32
    } else {
        0.0
    };
    let luma_range = (max_luma - min_luma).max(0.0);
    let header_contrast = if header_count > 0 && body_count > 0 {
        ((header_luma_sum / header_count as f64) - (body_luma_sum / body_count as f64)).abs() as f32
    } else {
        0.0
    };

    if blue_coverage >= 0.20 && (bright_coverage >= 0.01 || edge_ratio >= 0.01) {
        return Ok(Some(BiosBitmapMatch {
            marker: "bitmap:classic-bios-blue".to_owned(),
            confidence: (blue_coverage * 0.7 + edge_ratio.min(0.3)).clamp(0.0, 1.0),
            blue_coverage,
            edge_ratio,
            header_contrast,
        }));
    }

    if header_contrast >= 20.0 && edge_ratio >= 0.025 && luma_range >= 80.0 {
        return Ok(Some(BiosBitmapMatch {
            marker: "bitmap:bios-header-contrast".to_owned(),
            confidence: ((header_contrast / 128.0) * 0.5 + edge_ratio.min(0.5)).clamp(0.0, 1.0),
            blue_coverage,
            edge_ratio,
            header_contrast,
        }));
    }

    Ok(None)
}

/// Supported BIOS/UEFI firmware flavours for boot-order navigation.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum BiosType {
    #[default]
    Auto,
    Ami,
    Phoenix,
    Award,
    Dell,
    Hp,
    Uefi,
    Ovmf,
}

impl BiosType {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "" | "auto" => Some(Self::Auto),
            "ami" | "aptio" => Some(Self::Ami),
            "phoenix" => Some(Self::Phoenix),
            "award" => Some(Self::Award),
            "dell" => Some(Self::Dell),
            "hp" => Some(Self::Hp),
            "uefi" => Some(Self::Uefi),
            "ovmf" => Some(Self::Ovmf),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Ami => "ami",
            Self::Phoenix => "phoenix",
            Self::Award => "award",
            Self::Dell => "dell",
            Self::Hp => "hp",
            Self::Uefi => "uefi",
            Self::Ovmf => "ovmf",
        }
    }

    pub fn move_up_key(self) -> &'static str {
        match self {
            Self::Phoenix | Self::Award => "f6",
            _ => "+",
        }
    }
}

/// Match common BIOS setup text markers in OCR output.
pub fn find_bios_entry_marker(text: &str) -> Option<&'static str> {
    let lower = text.to_lowercase();
    for phrase in [
        "setup utility",
        "american megatrends",
        "aptio",
        "insyde",
        "uefi",
    ] {
        if lower.contains(phrase) {
            return Some(phrase);
        }
    }
    ["bios", "main", "boot"].into_iter().find(|marker| {
        lower
            .split(|character: char| !character.is_ascii_alphanumeric())
            .any(|word| word == *marker)
    })
}

/// Whether OCR text indicates we are on the BIOS Boot tab.
pub fn is_bios_boot_tab(text: &str) -> bool {
    let lower = text.to_lowercase();
    let has_boot = lower
        .split(|c: char| !c.is_ascii_alphanumeric())
        .any(|w| w == "boot");
    has_boot
        && (lower.contains("boot option")
            || lower.contains("boot priority")
            || lower.contains("boot order")
            || lower.contains("boot manager"))
}

/// Match any requested boot device keyword (e.g. `USB`, `Removable`) in OCR text.
pub fn find_boot_device_keyword<'a>(text: &str, order: &'a [String]) -> Option<&'a str> {
    let lower = text.to_lowercase();
    order
        .iter()
        .find(|keyword| {
            let trimmed = keyword.trim().to_lowercase();
            !trimmed.is_empty() && lower.contains(&trimmed)
        })
        .map(String::as_str)
}

/// Whether OCR text shows a BIOS save-and-exit confirmation prompt.
pub fn is_bios_save_prompt(text: &str) -> bool {
    let lower = text.to_lowercase();
    lower.contains("save") || lower.contains("y/n") || lower.contains("yes")
}

fn find_executable(name: &str) -> Option<PathBuf> {
    let requested = Path::new(name);
    if requested.components().count() > 1 {
        return is_executable(requested).then(|| requested.to_path_buf());
    }
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .map(|directory| directory.join(name))
        .find(|candidate| is_executable(candidate))
}

#[cfg(unix)]
fn is_executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    path.metadata()
        .map(|metadata| metadata.is_file() && metadata.permissions().mode() & 0o111 != 0)
        .unwrap_or(false)
}

#[cfg(not(unix))]
fn is_executable(path: &Path) -> bool {
    path.is_file()
}

fn truncate_chars(value: &str, limit: usize) -> String {
    if value.chars().count() <= limit {
        return value.to_owned();
    }
    let mut truncated: String = value.chars().take(limit).collect();
    truncated.push('…');
    truncated
}

#[cfg(test)]
mod tests {
    use super::*;
    use ozma_protocol::input::InputEvent;

    fn key(code: u32, down: bool) -> InputEvent {
        InputEvent::Key {
            code,
            down,
            modifiers: ozma_protocol::input::KeyModifiers(0),
        }
    }

    #[test]
    fn named_keys_cover_the_python_node_spellings_and_aliases() {
        for (name, usage) in [
            ("enter", 0x28),
            ("return", 0x28),
            ("esc", 0x29),
            ("backspace", 0x2A),
            ("tab", 0x2B),
            ("space", 0x2C),
            ("delete", 0x4C),
            ("up", 0x52),
            ("pagedown", 0x4E),
            ("f1", 0x3A),
            ("f12", 0x45),
            ("insert", 0x49),
            ("printscreen", 0x46),
            ("menu", 0x65),
        ] {
            assert_eq!(named_key_usage(name), Some(usage), "{name}");
        }
        assert_eq!(named_key_usage("F12"), Some(0x45));
        assert_eq!(named_key_usage("f13"), None);
        assert_eq!(named_key_usage("not-a-key"), None);
    }

    #[test]
    fn modifiers_map_to_boot_bits_and_press_in_order() {
        assert_eq!(modifier_bit("ctrl"), Some(0x01));
        assert_eq!(modifier_bit("Control"), Some(0x01));
        assert_eq!(modifier_bit("altgr"), Some(0x40));
        assert_eq!(modifier_bit("super"), Some(0x08));
        assert_eq!(modifier_bit("hyper"), None);
        assert_eq!(modifier_usages(0x01 | 0x02 | 0x40), vec![0xE0, 0xE1, 0xE6]);
    }

    #[test]
    fn key_events_press_modifiers_first_and_release_them_in_reverse() {
        assert_eq!(
            key_events(0x06, 0x01 | 0x02),
            vec![
                key(0xE0, true),
                key(0xE1, true),
                key(0x06, true),
                key(0x06, false),
                key(0xE1, false),
                key(0xE0, false),
            ]
        );
        assert_eq!(key_events(0x28, 0), vec![key(0x28, true), key(0x28, false)]);
    }

    #[test]
    fn unavailable_ocr_is_typed_without_spawning_a_process() {
        let control = OcrControl::unavailable();
        assert!(!control.is_available());
        assert!(control.program().is_none());
        let error = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(control.recognise(b"not a jpeg", 1, 1))
            .unwrap_err();
        assert!(matches!(error, OcrError::Unavailable));
    }

    #[test]
    fn ocr_rejects_oversized_frames_before_spawning() {
        let control = OcrControl::with_program("/bin/false");
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let large = vec![0u8; MAX_OCR_FRAME_BYTES + 1];
        let error = runtime
            .block_on(control.recognise(&large, 1, 1))
            .unwrap_err();
        assert!(matches!(
            error,
            OcrError::FrameTooLarge {
                bytes,
                limit: MAX_OCR_FRAME_BYTES
            } if bytes == MAX_OCR_FRAME_BYTES + 1
        ));

        let error = runtime
            .block_on(control.recognise(b"jpeg", u32::MAX, u32::MAX))
            .unwrap_err();
        assert!(matches!(error, OcrError::FrameTooManyPixels { .. }));
    }

    #[tokio::test]
    async fn capped_ocr_reader_drains_without_retaining_excess_output() {
        let input = vec![b'x'; 64 * 1024];
        let mut reader = Cursor::new(input);
        let retained = read_capped(&mut reader, 17).await.unwrap();
        assert_eq!(retained, vec![b'x'; 17]);
        assert_eq!(reader.position(), 64 * 1024);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn tesseract_runner_caps_stdout_and_stderr_while_draining() {
        use std::os::unix::fs::PermissionsExt;

        let directory = tempfile::tempdir().unwrap();
        let program = directory.path().join("noisy-tesseract");
        std::fs::write(
            &program,
            "#!/bin/sh\nhead -c 1200000 /dev/zero\nhead -c 20000 /dev/zero >&2\ncat >/dev/null\n",
        )
        .unwrap();
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();

        let output = run_tesseract(
            &program,
            &["--psm", "3", "-l", "eng"],
            b"frame",
            Duration::from_secs(5),
        )
        .await
        .unwrap();
        assert!(output.status.success());
        assert_eq!(output.stdout.len(), MAX_OCR_TEXT_BYTES + 1);
        assert_eq!(output.stderr.len(), MAX_OCR_STDERR_BYTES);
    }

    #[test]
    fn ocr_regions_group_into_physical_scene_rows() {
        let regions = vec![
            OcrTextRegion {
                text: "File".to_owned(),
                x: 10,
                y: 10,
                width: 40,
                height: 18,
                confidence: 95.0,
            },
            OcrTextRegion {
                text: "Edit".to_owned(),
                x: 60,
                y: 10,
                width: 40,
                height: 18,
                confidence: 92.0,
            },
            OcrTextRegion {
                text: "OK".to_owned(),
                x: 400,
                y: 300,
                width: 50,
                height: 24,
                confidence: 98.0,
            },
        ];
        let scene = ocr_regions_to_scene(800, 600, &regions);
        assert_eq!(scene.nodes.len(), 2);
        assert_eq!(scene.nodes[0].label.as_deref(), Some("File Edit"));
        let wf = scene.to_wireframe(80, 24);
        assert!(wf.contains("[txt:File]"));
        assert!(wf.contains("[txt:OK]"));
    }

    fn encode_rgb_jpeg(width: u16, height: u16, rgb: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        let encoder = jpeg_encoder::Encoder::new(&mut out, 95);
        encoder
            .encode(rgb, width, height, jpeg_encoder::ColorType::Rgb)
            .expect("encode test jpeg");
        out
    }

    #[test]
    fn bitmap_bios_detector_recognises_classic_blue_and_rejects_blank_frames() {
        let w = 160u16;
        let h = 120u16;
        let blank = vec![0u8; usize::from(w) * usize::from(h) * 3];
        let blank_jpeg = encode_rgb_jpeg(w, h, &blank);
        assert!(detect_bios_bitmap_screen(&blank_jpeg, &[])
            .unwrap()
            .is_none());

        // Classic BIOS blue background (#0018A8) with white header/text bars.
        let mut blue_bios = vec![0u8; usize::from(w) * usize::from(h) * 3];
        for y in 0..h as usize {
            for x in 0..w as usize {
                let off = (y * w as usize + x) * 3;
                if (12..20).contains(&y) && (20..140).contains(&x)
                    || (y == 30 || y == 90) && (16..144).contains(&x)
                {
                    blue_bios[off] = 240;
                    blue_bios[off + 1] = 240;
                    blue_bios[off + 2] = 240;
                } else {
                    blue_bios[off] = 0;
                    blue_bios[off + 1] = 24;
                    blue_bios[off + 2] = 168;
                }
            }
        }
        let blue_jpeg = encode_rgb_jpeg(w, h, &blue_bios);
        let matched = detect_bios_bitmap_screen(&blue_jpeg, &[])
            .unwrap()
            .expect("classic BIOS blue frame should match");
        assert_eq!(matched.marker, "bitmap:classic-bios-blue");
        assert!(matched.blue_coverage >= 0.20);
    }

    #[test]
    fn bitmap_bios_detector_recognises_uefi_header_contrast_and_custom_markers() {
        let w = 160u16;
        let h = 120u16;
        // Dark body with bright header bar and high-contrast menu rows (no blue).
        let mut uefi = vec![20u8; usize::from(w) * usize::from(h) * 3];
        for y in 0..h as usize {
            for x in 0..w as usize {
                let off = (y * w as usize + x) * 3;
                if y < 18 {
                    uefi[off] = 210;
                    uefi[off + 1] = 210;
                    uefi[off + 2] = 210;
                } else if y % 12 == 0 && (10..150).contains(&x) && x % 4 < 2 {
                    uefi[off] = 230;
                    uefi[off + 1] = 230;
                    uefi[off + 2] = 230;
                }
            }
        }
        let uefi_jpeg = encode_rgb_jpeg(w, h, &uefi);
        let matched = detect_bios_bitmap_screen(&uefi_jpeg, &[])
            .unwrap()
            .expect("UEFI header+contrast frame should match");
        assert_eq!(matched.marker, "bitmap:bios-header-contrast");

        // Custom normalized marker targeting the bright header bar.
        let custom = vec![BiosBitmapMarker {
            name: Some("uefi-top-bar".to_owned()),
            x: 0.0,
            y: 0.0,
            width: 1.0,
            height: 0.14,
            normalized: true,
            rgb: Some([210, 210, 210]),
            tolerance: 25,
            min_coverage: 0.8,
            min_contrast: None,
        }];
        let custom_match = detect_bios_bitmap_screen(&uefi_jpeg, &custom)
            .unwrap()
            .expect("custom normalized marker should match");
        assert_eq!(custom_match.marker, "uefi-top-bar");

        // Non-matching custom marker should return None even if heuristics would match.
        let miss = vec![BiosBitmapMarker {
            name: Some("green-badge".to_owned()),
            x: 0.0,
            y: 0.0,
            width: 1.0,
            height: 0.14,
            normalized: true,
            rgb: Some([0, 220, 0]),
            tolerance: 20,
            min_coverage: 0.5,
            min_contrast: None,
        }];
        assert!(detect_bios_bitmap_screen(&uefi_jpeg, &miss)
            .unwrap()
            .is_none());
    }

    #[test]
    fn bios_helpers_parse_types_and_match_text_markers() {
        assert_eq!(BiosType::parse("auto"), Some(BiosType::Auto));
        assert_eq!(BiosType::parse("AMI"), Some(BiosType::Ami));
        assert_eq!(BiosType::parse("phoenix").unwrap().move_up_key(), "f6");
        assert_eq!(BiosType::parse("unknown"), None);

        assert_eq!(
            find_bios_entry_marker("Aptio Setup Utility - Copyright"),
            Some("setup utility")
        );
        assert_eq!(find_bios_entry_marker("Main  Advanced  Boot"), Some("main"));
        assert!(is_bios_boot_tab(
            "Main  Boot  Security\nBoot Option Priorities"
        ));
        assert!(!is_bios_boot_tab("Main  Advanced  Security"));
        let order = vec!["USB".to_owned(), "Removable".to_owned()];
        assert_eq!(
            find_boot_device_keyword("Boot Option #1: USB Flash Disk", &order),
            Some("USB")
        );
        assert!(is_bios_save_prompt("Save configuration and exit? (Y/N)"));
    }
}
