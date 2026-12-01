// SPDX-License-Identifier: AGPL-3.0-only
//! Optional, non-fatal detection of an `ffmpeg` binary.
//!
//! The software backend is OpenH264 (see [`crate::software`]); the VAAPI
//! backend runs the `ffmpeg` binary as a supervised child process (see
//! [`crate::vaapi`]). This module is the non-fatal capability hint used for
//! diagnostics. A node must start and advertise software capability even when
//! FFmpeg is absent, so detection never panics and never makes a missing
//! binary an error.
//!
//! `OZMA_FFMPEG` overrides the binary, matching the VAAPI backend.

use std::io::Read;
use std::path::PathBuf;
use std::process::{Command, Stdio};

const MAX_FFMPEG_VERSION_BYTES: usize = 64 * 1024;

/// Result of looking for `ffmpeg` on `PATH`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FfmpegStatus {
    /// Whether an `ffmpeg` binary ran successfully.
    pub available: bool,
    /// Path or command name used, when available.
    pub path: Option<PathBuf>,
    /// Parsed version token, for example `6.1.1`.
    pub version: Option<String>,
}

impl FfmpegStatus {
    /// A status representing a missing or unusable binary.
    pub fn unavailable() -> Self {
        Self::default()
    }
}

/// Run `ffmpeg -version` with a short, platform-safe check.
///
/// This is a best-effort capability hint. Callers must not require it, and
/// tests must not assume ffmpeg is installed.
pub fn detect_ffmpeg() -> FfmpegStatus {
    let binary = std::env::var_os(crate::vaapi::FFMPEG_ENV)
        .unwrap_or_else(|| std::ffi::OsString::from("ffmpeg"));
    let mut child = match Command::new(&binary)
        .arg("-version")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
    {
        Ok(child) => child,
        Err(_) => return FfmpegStatus::unavailable(),
    };
    let Some(stdout) = child.stdout.take() else {
        return FfmpegStatus::unavailable();
    };
    let mut bytes = Vec::with_capacity(MAX_FFMPEG_VERSION_BYTES.min(4096));
    if stdout
        .take((MAX_FFMPEG_VERSION_BYTES + 1) as u64)
        .read_to_end(&mut bytes)
        .is_err()
    {
        return FfmpegStatus::unavailable();
    }
    let status = match child.wait() {
        Ok(status) => status,
        Err(_) => return FfmpegStatus::unavailable(),
    };
    if !status.success() || bytes.len() > MAX_FFMPEG_VERSION_BYTES {
        return FfmpegStatus::unavailable();
    }

    let version = parse_ffmpeg_version(&bytes);

    FfmpegStatus {
        available: true,
        path: Some(PathBuf::from(binary)),
        version,
    }
}

fn parse_ffmpeg_version(bytes: &[u8]) -> Option<String> {
    if bytes.len() > MAX_FFMPEG_VERSION_BYTES {
        return None;
    }
    String::from_utf8_lossy(bytes)
        .lines()
        .next()
        .unwrap_or_default()
        .split_whitespace()
        .nth(2)
        .filter(|version| !version.is_empty())
        .map(str::to_owned)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detection_is_non_fatal() {
        let status = detect_ffmpeg();
        if status.available {
            assert!(status.path.is_some());
        } else {
            assert!(status.path.is_none());
            assert!(status.version.is_none());
        }
    }

    #[test]
    fn oversized_version_output_is_rejected_before_parsing() {
        let mut bytes = vec![b'x'; MAX_FFMPEG_VERSION_BYTES + 1];
        bytes[..15].copy_from_slice(b"ffmpeg version ");
        assert!(parse_ffmpeg_version(&bytes).is_none());
    }
}
