// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
use crate::{run_bounded_output, ProbeError};
use serde::Serialize;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::env;
use std::path::Path;
use std::time::Duration;
use thiserror::Error;

pub const MAX_INVENTORY_OUTPUT_BYTES: usize = 512 * 1024;

#[derive(Debug, Error)]
pub enum FfmpegDiscoveryError {
    #[error("Selected FFmpeg binary could not be resolved.")]
    MissingBinary,
    #[error("FFmpeg discovery timeout must be positive.")]
    InvalidTimeout,
    #[error("Could not read the selected FFmpeg version.")]
    Version(#[source] ProbeError),
    #[error("Selected binary did not report an FFmpeg version.")]
    InvalidVersion,
    #[error("Could not inventory FFmpeg {0}.")]
    Listing(&'static str, #[source] ProbeError),
    #[error("FFmpeg returned an empty or unrecognized {0} inventory.")]
    InvalidListing(&'static str),
}

#[derive(Clone, Debug, Serialize)]
pub struct FfmpegBuildInventory {
    pub ffmpeg_path: String,
    pub ffprobe_path: String,
    pub version: String,
    pub configuration: Vec<String>,
    pub encoders: Vec<String>,
    pub decoders: Vec<String>,
    pub filters: Vec<String>,
}
impl FfmpegBuildInventory {
    pub fn revision(&self) -> String {
        let mut payload = serde_json::Map::new();
        payload.insert("ffmpeg_path".into(), self.ffmpeg_path.clone().into());
        payload.insert("version".into(), self.version.clone().into());
        payload.insert(
            "configuration".into(),
            serde_json::to_value(&self.configuration).unwrap(),
        );
        payload.insert(
            "encoders".into(),
            serde_json::to_value(&self.encoders).unwrap(),
        );
        payload.insert(
            "decoders".into(),
            serde_json::to_value(&self.decoders).unwrap(),
        );
        payload.insert(
            "filters".into(),
            serde_json::to_value(&self.filters).unwrap(),
        );
        let data = python_ascii_json(&serde_json::to_string(&payload).unwrap());
        let digest = Sha256::digest(data);
        format!("{}+{}", self.version, hex_prefix(&digest, 16))
    }
    pub fn execution_instance_id(&self) -> String {
        format!("ffmpeg:{}:{}", self.ffmpeg_path, self.revision())
    }
    pub fn to_dict(&self) -> Value {
        let mut result = serde_json::to_value(self).expect("inventory is serializable");
        let map = result
            .as_object_mut()
            .expect("serialized inventory is an object");
        map.insert("revision".into(), self.revision().into());
        map.insert(
            "execution_instance_id".into(),
            self.execution_instance_id().into(),
        );
        result
    }
}

pub fn discover_ffmpeg_build(
    ffmpeg: Option<&str>,
    ffprobe: Option<&str>,
    timeout: Duration,
) -> Result<FfmpegBuildInventory, FfmpegDiscoveryError> {
    if timeout.is_zero() {
        return Err(FfmpegDiscoveryError::InvalidTimeout);
    }
    let binary =
        resolve(ffmpeg, "OZMA_FFMPEG", "ffmpeg").ok_or(FfmpegDiscoveryError::MissingBinary)?;
    let probe = if let Some(p) = ffprobe {
        resolve(Some(p), "OZMA_FFPROBE", "ffprobe").unwrap_or_else(|| p.into())
    } else if let Some(p) = env::var("OZMA_FFPROBE")
        .ok()
        .and_then(|x| resolve(Some(&x), "OZMA_FFPROBE", "ffprobe"))
    {
        p
    } else {
        let sibling = Path::new(&binary)
            .parent()
            .filter(|p| *p != Path::new("."))
            .map(|p| p.join(exe_name("ffprobe")))
            .filter(|p| p.is_file());
        sibling
            .map(|p| p.to_string_lossy().into_owned())
            .or_else(|| resolve(None, "OZMA_FFPROBE", "ffprobe"))
            .unwrap_or_else(|| "ffprobe".into())
    };
    let version_output = run_bounded_output(
        &[binary.clone(), "-version".into()],
        timeout,
        64 * 1024,
        true,
    )
    .map_err(FfmpegDiscoveryError::Version)?;
    let version_text = String::from_utf8_lossy(&version_output);
    let first = version_text.lines().next().unwrap_or("");
    let version = first
        .strip_prefix("ffmpeg version ")
        .and_then(|v| v.split_whitespace().next())
        .ok_or(FfmpegDiscoveryError::InvalidVersion)?
        .to_owned();
    let configuration = version_text
        .lines()
        .find_map(|l| {
            l.strip_prefix("configuration:")
                .map(|x| x.split_whitespace().map(str::to_owned).collect())
        })
        .unwrap_or_default();
    let encoders = listing(&binary, "-encoders", "encoders", timeout)?;
    let decoders = listing(&binary, "-decoders", "decoders", timeout)?;
    let filters = listing(&binary, "-filters", "filters", timeout)?;
    Ok(FfmpegBuildInventory {
        ffmpeg_path: binary,
        ffprobe_path: probe,
        version,
        configuration,
        encoders,
        decoders,
        filters,
    })
}
fn listing(
    binary: &str,
    flag: &'static str,
    name: &'static str,
    timeout: Duration,
) -> Result<Vec<String>, FfmpegDiscoveryError> {
    let out = run_bounded_output(
        &[binary.into(), "-hide_banner".into(), flag.into()],
        timeout,
        MAX_INVENTORY_OUTPUT_BYTES,
        true,
    )
    .map_err(|e| FfmpegDiscoveryError::Listing(name, e))?;
    parse_listing(&String::from_utf8_lossy(&out), name)
        .ok_or(FfmpegDiscoveryError::InvalidListing(name))
}

/// Parse FFmpeg's variable-width flag columns, excluding headings and legends.
pub fn parse_listing(text: &str, listing: &str) -> Option<Vec<String>> {
    let (allowed, max) = match listing {
        "encoders" | "decoders" => ("ABCDEFGHIJKLMNOPQRSTUVWXYZ.", 7),
        "filters" => ("TSC.", 3),
        _ => return None,
    };
    let mut names = std::collections::BTreeSet::new();
    for line in text.lines() {
        let mut words = line.split_whitespace();
        let Some(flags) = words.next() else { continue };
        let Some(name) = words.next() else { continue };
        if flags.len() < 2
            || flags.len() > max
            || !flags.chars().all(|c| allowed.contains(c))
            || name.is_empty()
            || !name
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
        {
            continue;
        }
        names.insert(name.to_owned());
    }
    if names.is_empty() {
        None
    } else {
        Some(names.into_iter().collect())
    }
}

fn resolve(explicit: Option<&str>, env_key: &str, fallback: &str) -> Option<String> {
    let value = explicit
        .map(str::to_owned)
        .or_else(|| env::var(env_key).ok())
        .unwrap_or_else(|| fallback.into());
    which(&value).or(Some(value))
}
fn which(name: &str) -> Option<String> {
    if name.contains(std::path::MAIN_SEPARATOR) {
        return Path::new(name).is_file().then(|| name.into());
    }
    let path = env::var_os("PATH")?;
    for dir in env::split_paths(&path) {
        let p = dir.join(exe_name(name));
        if p.is_file() {
            return Some(p.to_string_lossy().into_owned());
        }
    }
    None
}
fn exe_name(s: &str) -> String {
    if cfg!(windows) && !s.to_ascii_lowercase().ends_with(".exe") {
        format!("{s}.exe")
    } else {
        s.into()
    }
}
fn hex_prefix(bytes: &[u8], n: usize) -> String {
    bytes
        .iter()
        .take(n / 2)
        .map(|b| format!("{b:02x}"))
        .collect()
}

// Python's json.dumps(..., ensure_ascii=True) is part of the existing revision
// fingerprint format. Escape Unicode after serde's deterministic compact JSON.
fn python_ascii_json(input: &str) -> Vec<u8> {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        if ch.is_ascii() {
            out.push(ch);
        } else if (ch as u32) <= 0xffff {
            out.push_str(&format!("\\u{:04x}", ch as u32));
        } else {
            let n = ch as u32 - 0x10000;
            let high = 0xd800 + (n >> 10);
            let low = 0xdc00 + (n & 0x3ff);
            out.push_str(&format!("\\u{high:04x}\\u{low:04x}"));
        }
    }
    out.into_bytes()
}

#[cfg(test)]
mod tests {
    use super::parse_listing;

    #[test]
    fn inventory_parser_accepts_hyphens_and_skips_headers() {
        let text = " V..... libaom-av1 libaom AV1 encoder\n V..... h264_nvenc NVIDIA encoder\n ------ encoders:\nLegend: flags\n";
        assert_eq!(
            parse_listing(text, "encoders").unwrap(),
            vec!["h264_nvenc", "libaom-av1"]
        );
    }
}
