// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Shared, bounded media probing and format types.
//!
//! This crate is intentionally a standalone library. It has no dependency on
//! `ozma-media`, `ozma-encode`, or the capability IPC layer.

mod ffmpeg;
mod formats;
pub mod gpu_order;
mod probe;

pub use ffmpeg::{discover_ffmpeg_build, FfmpegBuildInventory, FfmpegDiscoveryError};
pub use formats::{
    AudioFormat, EvidenceBasis, EvidenceFreshness, MediaPresentationFormat, ProbeError,
    PropertyEvidence, SubtitleFormat, VideoFormat,
};
pub use gpu_order::{
    ffmpeg_command_uses_nvenc, needs_pci_order, nvenc_child_environment, uses_nvenc,
};
pub use probe::{probe_av1_rfc6381_codec, probe_local_file, run_bounded_output};
