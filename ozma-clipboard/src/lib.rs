//! ozma-clipboard — cross-platform clipboard access for the Ozma agent.
//!
//! Provides:
//!   - [`ClipboardManager`]: read/write text and PNG images via `arboard`.
//!     On Linux, falls back to `wl-clipboard` (`wl-copy` / `wl-paste`) when
//!     arboard cannot open a display (headless Wayland compositors, etc.).
//!   - [`ClipboardRing`]: bounded history ring (port of clipboard_ring.py).
//!   - [`IpcServer`]: Unix-socket (Linux/macOS) / named-pipe (Windows) server
//!     that exposes GET / SET / WATCH / LIST / SEARCH / PIN / UNPIN / CLEAR
//!     commands to the controller.

pub mod ipc;
pub mod ring;

use std::sync::Arc;

use arboard::Clipboard;
use base64::{engine::general_purpose::STANDARD as B64, Engine as _};
use image::{DynamicImage, ImageFormat, RgbaImage};
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::{broadcast, Mutex};
use tracing::{debug, info, warn};

// ── Public re-exports ─────────────────────────────────────────────────────────

pub use ring::{ClipboardEntry, ClipboardRing, ContentType, EntrySummary};

// ── Clipboard content ─────────────────────────────────────────────────────────

/// A clipboard payload — either plain text or a PNG image (base64-encoded).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum ClipboardContent {
    Text {
        text: String,
    },
    Image {
        png_b64: String,
        width: u32,
        height: u32,
    },
}

impl ClipboardContent {
    pub fn content_type(&self) -> ContentType {
        match self {
            ClipboardContent::Text { .. } => ContentType::Text,
            ClipboardContent::Image { .. } => ContentType::Image,
        }
    }

    pub fn as_text(&self) -> Option<&str> {
        match self {
            ClipboardContent::Text { text } => Some(text),
            _ => None,
        }
    }
}

// ── Change event ──────────────────────────────────────────────────────────────

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ClipboardChangeEvent {
    pub entry: EntrySummary,
}

// ── ClipboardManager ──────────────────────────────────────────────────────────

/// Cross-platform clipboard read/write.
///
/// Wraps `arboard::Clipboard` with:
///   - async-safe `Mutex` (arboard is `!Send` on some platforms)
///   - PNG image encode/decode
///   - Linux wl-clipboard subprocess fallback
///   - Change-event broadcast channel for WATCH subscribers
pub struct ClipboardManager {
    inner: Mutex<Option<Clipboard>>,
    pub ring: Mutex<ClipboardRing>,
    pub tx: broadcast::Sender<ClipboardChangeEvent>,
    node_name: String,
}

impl ClipboardManager {
    /// Create a new manager.  `node_name` is embedded in ring entries.
    pub fn new(node_name: impl Into<String>) -> Arc<Self> {
        let (tx, _) = broadcast::channel(64);
        Arc::new(Self {
            inner: Mutex::new(Self::open_clipboard()),
            ring: Mutex::new(ClipboardRing::new()),
            tx,
            node_name: node_name.into(),
        })
    }

    fn open_clipboard() -> Option<Clipboard> {
        match Clipboard::new() {
            Ok(cb) => Some(cb),
            Err(e) => {
                warn!("arboard: could not open clipboard: {e}");
                None
            }
        }
    }

    // ── Read ──────────────────────────────────────────────────────────────────

    /// Read the current clipboard contents.
    pub async fn get(&self) -> Option<ClipboardContent> {
        // Try arboard first
        {
            let mut guard = self.inner.lock().await;
            if let Some(cb) = guard.as_mut() {
                // Try text
                if let Ok(text) = cb.get_text() {
                    debug!("clipboard get: text ({} bytes)", text.len());
                    return Some(ClipboardContent::Text { text });
                }
                // Try image
                if let Ok(img) = cb.get_image() {
                    if let Some(content) = Self::arboard_image_to_content(img) {
                        return Some(content);
                    }
                }
            }
        }

        // Linux fallback: wl-paste
        #[cfg(target_os = "linux")]
        if let Some(text) = wl_paste().await {
            return Some(ClipboardContent::Text { text });
        }

        None
    }

    // ── Write ─────────────────────────────────────────────────────────────────

    /// Write content to the clipboard and push it onto the ring.
    pub async fn set(&self, content: ClipboardContent) -> Result<(), String> {
        let result = self.set_raw(&content).await;

        // Always push to ring regardless of clipboard write success
        let entry = {
            let mut ring = self.ring.lock().await;
            let text = match &content {
                ClipboardContent::Text { text } => text.clone(),
                ClipboardContent::Image { width, height, .. } => {
                    format!("[image {}×{}]", width, height)
                }
            };
            ring.push(text, &self.node_name, "", content.content_type())
        };

        // Broadcast change event
        let _ = self.tx.send(ClipboardChangeEvent {
            entry: entry.to_summary(),
        });

        // OS clipboard write failure is non-fatal — ring was updated.
        if let Err(e) = result {
            warn!("OS clipboard write failed (headless?): {e}");
        }
        Ok(())
    }

    async fn set_raw(&self, content: &ClipboardContent) -> Result<(), String> {
        {
            let mut guard = self.inner.lock().await;
            if let Some(cb) = guard.as_mut() {
                match content {
                    ClipboardContent::Text { text } => {
                        cb.set_text(text).map_err(|e| e.to_string())?;
                        info!("clipboard set: text ({} bytes)", text.len());
                        return Ok(());
                    }
                    ClipboardContent::Image { png_b64, .. } => {
                        let png_bytes = decode_png_payload(png_b64)?;
                        let img = image::load_from_memory_with_format(&png_bytes, ImageFormat::Png)
                            .map_err(|e| e.to_string())?
                            .into_rgba8();
                        let (w, h) = img.dimensions();
                        let img_data = arboard::ImageData {
                            width: w as usize,
                            height: h as usize,
                            bytes: img.into_raw().into(),
                        };
                        cb.set_image(img_data).map_err(|e| e.to_string())?;
                        info!("clipboard set: image {w}×{h}");
                        return Ok(());
                    }
                }
            }
        }

        // Linux fallback: wl-copy
        #[cfg(target_os = "linux")]
        if let ClipboardContent::Text { text } = content {
            return wl_copy(text).await;
        }

        Err("clipboard not available".into())
    }

    // ── Helpers ───────────────────────────────────────────────────────────────

    fn arboard_image_to_content(img: arboard::ImageData<'_>) -> Option<ClipboardContent> {
        let width = u32::try_from(img.width).ok()?;
        let height = u32::try_from(img.height).ok()?;
        let rgba = RgbaImage::from_raw(width, height, img.bytes.into_owned())?;
        let (w, h) = rgba.dimensions();
        let mut buf = Vec::new();
        DynamicImage::ImageRgba8(rgba)
            .write_to(&mut std::io::Cursor::new(&mut buf), ImageFormat::Png)
            .ok()?;
        Some(ClipboardContent::Image {
            png_b64: B64.encode(&buf),
            width: w,
            height: h,
        })
    }

    /// Start a background polling loop that detects external clipboard changes
    /// (e.g. user copies something) and pushes them onto the ring.
    pub async fn start_watch_loop(self: Arc<Self>, interval_ms: u64) {
        let mut last: Option<String> = None;
        loop {
            tokio::time::sleep(tokio::time::Duration::from_millis(interval_ms)).await;
            if let Some(content) = self.get().await {
                if let Some(text) = content.as_text() {
                    let changed = last.as_deref() != Some(text);
                    if changed {
                        last = Some(text.to_owned());
                        let entry = {
                            let mut ring = self.ring.lock().await;
                            ring.push(text, &self.node_name, "", ContentType::Text)
                        };
                        let _ = self.tx.send(ClipboardChangeEvent {
                            entry: entry.to_summary(),
                        });
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::ClipboardManager;
    use arboard::ImageData;
    use std::borrow::Cow;

    #[test]
    fn rejects_image_dimensions_that_do_not_fit_wire_type() {
        if usize::BITS <= u32::BITS {
            return;
        }

        let image = ImageData {
            width: (u32::MAX as usize) + 1,
            height: 1,
            bytes: Cow::Owned(Vec::new()),
        };
        assert!(ClipboardManager::arboard_image_to_content(image).is_none());
    }
}

// ── Linux wl-clipboard fallback ───────────────────────────────────────────────

#[cfg(target_os = "linux")]
const MAX_WL_PASTE_BYTES: usize = 4 * 1024 * 1024;

/// Bound encoded image payloads before base64 decoding.  Clipboard IPC is
/// controller-facing, so decoding an unbounded string here would allow a
/// peer to force a large allocation before the image decoder can reject it.
const MAX_IMAGE_PNG_BYTES: usize = 16 * 1024 * 1024;

fn decode_png_payload(png_b64: &str) -> Result<Vec<u8>, String> {
    // Four base64 bytes encode at most three payload bytes.  Check the text
    // length first so malformed or oversized input cannot trigger a large
    // allocation inside the decoder.
    let max_encoded = MAX_IMAGE_PNG_BYTES
        .saturating_add(2)
        .checked_div(3)
        .and_then(|groups| groups.checked_mul(4))
        .ok_or_else(|| "image payload limit overflow".to_string())?;
    if png_b64.len() > max_encoded {
        return Err("image payload exceeds 16 MiB limit".to_string());
    }
    let bytes = B64.decode(png_b64).map_err(|e| e.to_string())?;
    if bytes.len() > MAX_IMAGE_PNG_BYTES {
        return Err("image payload exceeds 16 MiB limit".to_string());
    }
    Ok(bytes)
}

#[cfg(target_os = "linux")]
async fn wl_paste() -> Option<String> {
    // Only attempt if wl-paste is on PATH
    if which::which("wl-paste").is_err() {
        return None;
    }
    let mut child = tokio::process::Command::new("wl-paste")
        .arg("--no-newline")
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .ok()?;
    let stdout = child.stdout.take()?;
    let stderr = child.stderr.take()?;
    let (stdout_result, stderr_result) = tokio::join!(
        async {
            let mut bytes = Vec::new();
            stdout
                .take((MAX_WL_PASTE_BYTES + 1) as u64)
                .read_to_end(&mut bytes)
                .await
                .map(|_| bytes)
        },
        async {
            let mut bytes = Vec::new();
            stderr
                .take((64 * 1024 + 1) as u64)
                .read_to_end(&mut bytes)
                .await
        }
    );
    let status = child.wait().await.ok()?;
    let bytes = stdout_result.ok()?;
    let _ = stderr_result;
    if status.success() {
        decode_wl_paste(bytes)
    } else {
        None
    }
}

#[cfg(target_os = "linux")]
fn decode_wl_paste(bytes: Vec<u8>) -> Option<String> {
    if bytes.len() > MAX_WL_PASTE_BYTES {
        return None;
    }
    String::from_utf8(bytes).ok()
}

#[cfg(target_os = "linux")]
async fn wl_copy(text: &str) -> Result<(), String> {
    which::which("wl-copy").map_err(|_| "wl-copy not found".to_string())?;
    // Stream the payload over stdin instead of putting it in argv.  Besides
    // avoiding shell/argument escaping, this keeps large clipboard entries
    // usable on systems whose ARG_MAX is far below the clipboard limit.
    let mut child = tokio::process::Command::new("wl-copy")
        .args(wl_copy_args())
        .stdin(std::process::Stdio::piped())
        .spawn()
        .map_err(|e| e.to_string())?;
    let mut stdin = child
        .stdin
        .take()
        .ok_or_else(|| "wl-copy stdin was not piped".to_string())?;
    stdin
        .write_all(text.as_bytes())
        .await
        .map_err(|e| e.to_string())?;
    drop(stdin);
    let status = child.wait().await.map_err(|e| e.to_string())?;

    if status.success() {
        Ok(())
    } else {
        Err(format!("wl-copy exited with {status}"))
    }
}

#[cfg(target_os = "linux")]
fn wl_copy_args() -> [&'static str; 1] {
    ["--"]
}

#[cfg(all(test, target_os = "linux"))]
mod wl_tests {
    use super::{decode_wl_paste, MAX_WL_PASTE_BYTES};

    #[test]
    fn wl_paste_rejects_oversized_output() {
        assert!(decode_wl_paste(vec![b'x'; MAX_WL_PASTE_BYTES + 1]).is_none());
    }

    #[test]
    fn wl_copy_does_not_place_payload_in_argv() {
        assert_eq!(super::wl_copy_args(), ["--"]);
    }
}

#[cfg(test)]
mod image_tests {
    use super::{decode_png_payload, MAX_IMAGE_PNG_BYTES};

    #[test]
    fn image_payload_rejects_oversized_base64_before_decoding() {
        let oversized = "A".repeat(MAX_IMAGE_PNG_BYTES * 2);
        let error = decode_png_payload(&oversized).expect_err("oversized payload must fail");
        assert!(error.contains("16 MiB"));
    }
}
