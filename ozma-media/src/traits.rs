// SPDX-License-Identifier: AGPL-3.0-only
//! The capture and encode boundaries of the media pipeline.
//!
//! Both traits are asynchronous and object-safe. A source owns its device and
//! yields frames until it reports [`MediaError::EndOfStream`]; an encoder
//! consumes one frame at a time and returns exactly one encoded access unit.

use async_trait::async_trait;

use crate::error::MediaError;
use crate::frame::{EncodedFrame, Frame, FrameFormat};
use ozma_protocol::MediaFormat;

/// An asynchronous source of captured frames.
///
/// Implementations must produce monotonically increasing `sequence` and PTS
/// values, non-empty payloads, and must make [`CaptureSource::stop`] prompt.
/// The pipeline treats `EndOfStream` as a clean shutdown and every other error
/// as a failure that stops the track.
#[async_trait]
pub trait CaptureSource: Send {
    /// Stable identifier, for example `/dev/video0` or `fake0`.
    fn id(&self) -> &str;

    /// Format of the frames this source will produce.
    fn format(&self) -> FrameFormat;

    /// Optional admission fence. Publish the next eligible sequence before
    /// each actual capture, after pacing. MAX means freshness is unknown
    /// (e.g. an externally buffered stream), so new joins must stay private.
    fn set_capture_fence(&mut self, _next: std::sync::Arc<std::sync::atomic::AtomicU64>) {}

    /// Optional scoped reconstruction. Admission and dispatch serialize the
    /// full-read request with access to the sequence fence under this lock.
    fn enable_damage_reads(&mut self, _full: std::sync::Arc<std::sync::Mutex<bool>>) -> bool {
        false
    }

    /// Number of server image pixels and acquisition mode for the latest read.
    fn last_damage_read(&self) -> Option<(u64, &'static str)> {
        None
    }

    /// Optional extra acquisition for a newly admitted representation. The
    /// sender supplies its freshness fence. Regular capture keeps its cadence.
    fn set_join_requests(&mut self, _requests: tokio::sync::mpsc::Receiver<u64>) {}

    /// Optional local notification after a source update. Hints coalesce and
    /// never replace the acquisition fence or grant access to a picture.
    fn set_update_hints(&mut self, _updates: tokio::sync::watch::Receiver<std::time::Instant>) {}

    /// Local monotonic dispatch time for the latest returned acquisition.
    fn last_read_start(&self) -> Option<std::time::Instant> {
        None
    }

    /// Worker entry, image ready, RGB allocated, packed, and worker exit for
    /// the last completed native read. These use the dispatch clock.
    fn last_read_phases(&self) -> Option<[std::time::Instant; 5]> {
        None
    }

    /// Opt in to local worker scheduling observations where available.
    fn enable_read_scheduling(&mut self) {}

    /// Request opaque BGRA before acquisition when all consumers support it.
    /// Declining must leave the source format unchanged.
    fn prefer_opaque_bgra(&mut self) -> bool {
        false
    }

    /// CPU execution and runnable wait in nanoseconds during the last read.
    fn last_read_scheduling(&self) -> Option<[u64; 2]> {
        None
    }

    /// Whether the most recently returned picture was an extra acquisition.
    fn is_join_picture(&self) -> bool {
        false
    }

    /// Wait for the next frame.
    async fn next_frame(&mut self) -> Result<Frame, MediaError>;

    /// Stop the device and release resources. Must be idempotent.
    async fn stop(&mut self) -> Result<(), MediaError> {
        Ok(())
    }
}

/// An asynchronous video encoder.
///
/// The encoder declares the exact [`FrameFormat`] it accepts so the pipeline
/// can reject a mis-negotiated capture path before any frame is encoded.
#[async_trait]
pub trait Encoder: Send {
    /// Stable identifier, for example `vaapi-h264` or `fake-h264`.
    fn id(&self) -> &str;

    /// The raw frame format this encoder accepts.
    fn input_format(&self) -> FrameFormat;

    /// The encoded format this encoder produces.
    fn output_format(&self) -> MediaFormat;

    /// Encode one frame. Implementations should preserve PTS and sequence.
    ///
    /// Returning [`MediaError::FormatMismatch`] for an unexpected input format
    /// is mandatory; do not silently reinterpret bytes.
    async fn encode(&mut self, frame: Frame) -> Result<EncodedFrame, MediaError>;

    /// Ask the encoder to produce a keyframe as soon as possible.
    async fn request_keyframe(&mut self) -> Result<(), MediaError> {
        Ok(())
    }

    /// Drain any buffered frames at end of stream.
    async fn flush(&mut self) -> Result<Vec<EncodedFrame>, MediaError> {
        Ok(Vec::new())
    }
}
