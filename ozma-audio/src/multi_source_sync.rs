// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Bounded alignment of independent Float32 capture blocks on a shared QPC clock.
//!
//! Callers push capture packets with their start QPC position and pull aligned
//! source blocks for a render window. Storage is allocated at construction;
//! push and render do not grow queues or allocate. Sources can use a nominal
//! rate within 1:2..2:1 of the shared bus rate; `push_with_drift_ppm` also
//! applies bounded correction for measured source-clock drift. The synchronizer
//! does not estimate drift; callers must supply a measured correction. `qpc_frequency` describes the
//! units used by both timestamps and the pull window. WASAPI's
//! `IAudioCaptureClient::GetBuffer` QPC timestamp is already in 10 MHz (100 ns)
//! units, so use `10_000_000` for those values. Raw QueryPerformanceCounter
//! values can use the value returned by QueryPerformanceFrequency, provided all
//! sources and render windows use that same counter representation.

use std::fmt;

pub const MAX_SYNC_SOURCES: usize = 32;
pub const MAX_SYNC_BLOCK_FRAMES: usize = 8192;
/// Maximum frames produced by one bounded source-rate conversion packet.
pub const MAX_SYNC_RESAMPLED_BLOCK_FRAMES: usize = MAX_SYNC_BLOCK_FRAMES * 2 + 64;
pub const MAX_SYNC_QUEUE_BYTES: usize = 8 * 1024 * 1024;
pub const MAX_SYNC_SEGMENTS_PER_SOURCE: usize = 128;
/// Maximum caller-supplied source clock correction, in parts per million.
pub const MAX_SYNC_DRIFT_PPM: i32 = 2_000;
/// Bound the nominal source/output rate ratio to keep resampler storage bounded.
pub const MIN_SYNC_RATE_RATIO_NUMERATOR: u32 = 1;
pub const MIN_SYNC_RATE_RATIO_DENOMINATOR: u32 = 2;
pub const MAX_SYNC_RATE_RATIO_NUMERATOR: u32 = 2;
/// Default upper bound for one drift measurement window before a discontinuity reset.
const MAX_DRIFT_WINDOW_MULTIPLIER: u64 = 4;

/// Why a QPC drift estimate could not be updated.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DriftEstimateError {
    InvalidConfiguration,
    InvalidPacket,
    TimestampDiscontinuity,
    FrameCountOverflow,
    OutOfRange,
}

/// Estimates source sample-clock error from packet-start QPC timestamps and
/// packet frame counts. The estimate is intentionally independent of any
/// capture API so callers must ensure both values describe the same source.
/// Use a long `measurement_window_qpc` (typically at least one second) to
/// reduce callback scheduling jitter.
#[derive(Clone, Debug)]
pub struct QpcDriftEstimator {
    sample_rate_hz: u32,
    qpc_frequency: u64,
    measurement_window_qpc: u64,
    baseline_qpc: Option<u64>,
    last_qpc: Option<u64>,
    frames_since_baseline: u64,
    smoothed_ppm: Option<f64>,
    reset_count: u64,
}

impl QpcDriftEstimator {
    /// Construct an estimator with a caller-selected observation window.
    pub fn new(
        sample_rate_hz: u32,
        qpc_frequency: u64,
        measurement_window_qpc: u64,
    ) -> Result<Self, DriftEstimateError> {
        if sample_rate_hz == 0 || qpc_frequency == 0 || measurement_window_qpc == 0 {
            return Err(DriftEstimateError::InvalidConfiguration);
        }
        measurement_window_qpc
            .checked_mul(MAX_DRIFT_WINDOW_MULTIPLIER)
            .ok_or(DriftEstimateError::InvalidConfiguration)?;
        Ok(Self {
            sample_rate_hz,
            qpc_frequency,
            measurement_window_qpc,
            baseline_qpc: None,
            last_qpc: None,
            frames_since_baseline: 0,
            smoothed_ppm: None,
            reset_count: 0,
        })
    }

    /// Number of times an observation or explicit caller action reset the
    /// estimator after construction. A partial first observation window is
    /// not counted as a reset.
    pub fn reset_count(&self) -> u64 {
        self.reset_count
    }

    /// Observe a packet whose timestamp is its first frame's QPC position.
    /// Positive ppm means the source clock produces frames faster than its
    /// nominal rate. The first packet establishes a baseline and returns None.
    /// Estimates use an EWMA with a 1/4 update weight. A backwards timestamp,
    /// long gap, or out-of-range result resets the estimator to avoid carrying
    /// stale correction across a stream discontinuity.
    pub fn observe(
        &mut self,
        packet_start_qpc: u64,
        packet_frames: usize,
    ) -> Result<Option<i32>, DriftEstimateError> {
        if packet_frames == 0 || packet_frames > MAX_SYNC_BLOCK_FRAMES {
            self.reset();
            return Err(DriftEstimateError::InvalidPacket);
        }
        let packet_frames =
            u64::try_from(packet_frames).map_err(|_| DriftEstimateError::FrameCountOverflow)?;
        let Some(baseline_qpc) = self.baseline_qpc else {
            self.seed(packet_start_qpc, packet_frames);
            return Ok(None);
        };
        let Some(last_qpc) = self.last_qpc else {
            self.seed(packet_start_qpc, packet_frames);
            return Ok(None);
        };
        if packet_start_qpc <= last_qpc {
            self.reset();
            self.seed(packet_start_qpc, packet_frames);
            return Err(DriftEstimateError::TimestampDiscontinuity);
        }
        let elapsed_qpc = packet_start_qpc
            .checked_sub(baseline_qpc)
            .ok_or(DriftEstimateError::TimestampDiscontinuity)?;
        let max_gap = self
            .measurement_window_qpc
            .saturating_mul(MAX_DRIFT_WINDOW_MULTIPLIER);
        if elapsed_qpc > max_gap {
            self.reset();
            self.seed(packet_start_qpc, packet_frames);
            return Ok(None);
        }

        if elapsed_qpc >= self.measurement_window_qpc {
            let expected_frames =
                elapsed_qpc as f64 * f64::from(self.sample_rate_hz) / self.qpc_frequency as f64;
            let measured_ppm =
                (self.frames_since_baseline as f64 / expected_frames - 1.0) * 1_000_000.0;
            if !measured_ppm.is_finite() || measured_ppm.abs() > f64::from(MAX_SYNC_DRIFT_PPM) {
                self.reset();
                self.seed(packet_start_qpc, packet_frames);
                return Err(DriftEstimateError::OutOfRange);
            }
            let smoothed = self.smoothed_ppm.map_or(measured_ppm, |previous| {
                previous + (measured_ppm - previous) * 0.25
            });
            self.smoothed_ppm = Some(smoothed);
            self.seed(packet_start_qpc, packet_frames);
            return Ok(Some(smoothed.round() as i32));
        }

        self.frames_since_baseline = self
            .frames_since_baseline
            .checked_add(packet_frames)
            .ok_or_else(|| {
                self.reset();
                DriftEstimateError::FrameCountOverflow
            })?;
        self.last_qpc = Some(packet_start_qpc);
        Ok(self.smoothed_ppm.map(|ppm| ppm.round() as i32))
    }

    /// Drop the current window and any smoothed estimate.
    pub fn reset(&mut self) {
        self.reset_count = self.reset_count.saturating_add(1);
        self.baseline_qpc = None;
        self.last_qpc = None;
        self.frames_since_baseline = 0;
        self.smoothed_ppm = None;
    }

    fn seed(&mut self, qpc: u64, packet_frames: u64) {
        self.baseline_qpc = Some(qpc);
        self.last_qpc = Some(qpc);
        self.frames_since_baseline = packet_frames;
    }
}

struct DriftResampler {
    phase: f64,
    output: Vec<f32>,
    previous_frame: Vec<f32>,
    previous_previous_frame: Vec<f32>,
    previous_third_frame: Vec<f32>,
    has_previous: bool,
    has_previous_previous: bool,
    has_previous_third: bool,
}

impl DriftResampler {
    fn output_capacity_frames(
        max_input_frames: usize,
        source_rate_hz: u32,
        target_rate_hz: u32,
    ) -> Result<usize, SyncError> {
        // The slowest permitted source clock yields the most output frames.
        let output_frames = (max_input_frames as f64 * f64::from(target_rate_hz)
            / f64::from(source_rate_hz)
            / (1.0 - f64::from(MAX_SYNC_DRIFT_PPM) / 1_000_000.0))
            .ceil() as usize
            + 2;
        if output_frames > MAX_SYNC_RESAMPLED_BLOCK_FRAMES {
            return Err(SyncError::InvalidConfiguration);
        }
        Ok(output_frames)
    }

    fn new(
        max_frames: usize,
        channels: u8,
        source_rate_hz: u32,
        target_rate_hz: u32,
    ) -> Result<Self, SyncError> {
        let output_frames =
            Self::output_capacity_frames(max_frames, source_rate_hz, target_rate_hz)?;
        Ok(Self {
            phase: 0.0,
            output: Vec::with_capacity(output_frames * usize::from(channels)),
            previous_frame: vec![0.0; usize::from(channels)],
            previous_previous_frame: vec![0.0; usize::from(channels)],
            previous_third_frame: vec![0.0; usize::from(channels)],
            has_previous: false,
            has_previous_previous: false,
            has_previous_third: false,
        })
    }

    // Keep the established packet/configuration API stable; parameters map directly to the audio clock model.
    #[allow(clippy::too_many_arguments)]
    fn process(
        &mut self,
        samples: &[f32],
        channels: u8,
        source_rate_hz: u32,
        target_rate_hz: u32,
        drift_ppm: i32,
        qpc_packet_output_frames: usize,
        start_fraction: f64,
    ) -> Result<&[f32], SyncError> {
        if drift_ppm.unsigned_abs() > MAX_SYNC_DRIFT_PPM as u32 {
            return Err(SyncError::InvalidConfiguration);
        }
        let channels = usize::from(channels);
        let input_frames = samples.len() / channels;
        let step = f64::from(source_rate_hz) / f64::from(target_rate_hz)
            * (1.0 + f64::from(drift_ppm) / 1_000_000.0);
        self.output.clear();
        if source_rate_hz != target_rate_hz {
            // Each nominal-rate packet is anchored at its own QPC timestamp.
            // Choose its target frame count from the packet duration and map
            // samples over the source packet, clamping the final interpolation
            // point to its last frame. This avoids accumulating a fractional
            // boundary into the next QPC-anchored segment.
            let output_frames = qpc_packet_output_frames;
            if output_frames > self.output.capacity() / channels {
                return Err(SyncError::OutputTooLarge);
            }
            let first_position = -start_fraction * step;
            for frame in 0..output_frames {
                let position = first_position + frame as f64 * step;
                for channel in 0..channels {
                    let value = if position < 0.0 {
                        if position >= -1.0 {
                            let fraction = (position + 1.0) as f32;
                            let previous = if self.has_previous {
                                self.previous_frame[channel]
                            } else {
                                samples[channel]
                            };
                            previous + (samples[channel] - previous) * fraction
                        } else if position >= -2.0 && self.has_previous_previous {
                            let fraction = (position + 2.0) as f32;
                            self.previous_previous_frame[channel]
                                + (self.previous_frame[channel]
                                    - self.previous_previous_frame[channel])
                                    * fraction
                        } else if position >= -3.0 && self.has_previous_third {
                            let fraction = (position + 3.0) as f32;
                            self.previous_third_frame[channel]
                                + (self.previous_previous_frame[channel]
                                    - self.previous_third_frame[channel])
                                    * fraction
                        } else if self.has_previous {
                            self.previous_frame[channel]
                        } else {
                            samples[channel]
                        }
                    } else {
                        let position = position.min((input_frames - 1) as f64);
                        let left = position.floor() as usize;
                        let fraction = (position - left as f64) as f32;
                        let right = (left + 1).min(input_frames - 1);
                        let a = samples[left * channels + channel];
                        let b = samples[right * channels + channel];
                        a + (b - a) * fraction
                    };
                    self.output.push(value);
                }
            }
            self.phase = 0.0;
        } else {
            let mut position = self.phase;
            while position <= (input_frames - 1) as f64 {
                let (left, fraction, cross_packet) = if position < 0.0 {
                    if !self.has_previous || position < -1.0 {
                        break;
                    }
                    (0, (position + 1.0) as f32, true)
                } else {
                    let left = position.floor() as usize;
                    let fraction = (position - left as f64) as f32;
                    if fraction > 0.0 && left + 1 >= input_frames {
                        break;
                    }
                    (left, fraction, false)
                };
                for channel in 0..channels {
                    let (a, b) = if cross_packet {
                        (self.previous_frame[channel], samples[channel])
                    } else {
                        let right = (left + 1).min(input_frames - 1);
                        (
                            samples[left * channels + channel],
                            samples[right * channels + channel],
                        )
                    };
                    if self.output.len() + channels > self.output.capacity() {
                        return Err(SyncError::OutputTooLarge);
                    }
                    self.output.push(a + (b - a) * fraction);
                }
                position += step;
            }
            self.phase = position - input_frames as f64;
        }
        self.previous_third_frame
            .copy_from_slice(&self.previous_previous_frame);
        self.has_previous_third = self.has_previous_previous;
        self.previous_previous_frame
            .copy_from_slice(&self.previous_frame);
        self.has_previous_previous = self.has_previous;
        self.previous_frame
            .copy_from_slice(&samples[(input_frames - 1) * channels..]);
        self.has_previous = true;
        Ok(&self.output)
    }
}

fn qpc_packet_output_frames(
    start_qpc: u64,
    input_frames: usize,
    source_rate_hz: u32,
    target_rate_hz: u32,
    qpc_frequency: u64,
    drift_ppm: i32,
) -> Result<usize, SyncError> {
    // Compute the target-frame interval from the absolute packet QPC position
    // and its nominal (drift-adjusted) duration. Flooring both endpoints makes
    // fractional frame boundaries alternate across packets without overlap.
    let ppm_scale = 1_000_000i128;
    if drift_ppm.unsigned_abs() > MAX_SYNC_DRIFT_PPM as u32 {
        return Err(SyncError::InvalidConfiguration);
    }
    let source_rate_scaled = i128::from(source_rate_hz)
        .checked_mul(ppm_scale + i128::from(drift_ppm))
        .ok_or(SyncError::TimestampOverflow)?;
    let target = i128::from(target_rate_hz);
    let qpc = i128::from(qpc_frequency);
    let start_numerator = i128::from(start_qpc)
        .checked_mul(target)
        .and_then(|value| value.checked_mul(source_rate_scaled))
        .ok_or(SyncError::TimestampOverflow)?;
    let duration_numerator = i128::try_from(input_frames)
        .ok()
        .and_then(|frames| frames.checked_mul(target))
        .and_then(|value| value.checked_mul(ppm_scale))
        .and_then(|value| value.checked_mul(qpc))
        .ok_or(SyncError::TimestampOverflow)?;
    let denominator = qpc
        .checked_mul(source_rate_scaled)
        .ok_or(SyncError::TimestampOverflow)?;
    let start_frame = i128::from(start_qpc)
        .checked_mul(target)
        .ok_or(SyncError::TimestampOverflow)?
        / qpc;
    let end_frame = start_numerator
        .checked_add(duration_numerator)
        .ok_or(SyncError::TimestampOverflow)?
        / denominator;
    usize::try_from(end_frame - start_frame).map_err(|_| SyncError::TimestampOverflow)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SyncError {
    InvalidConfiguration,
    InvalidSource,
    InvalidBlock,
    FormatMismatch,
    NonFiniteSample,
    QueueFull,
    SegmentQueueFull,
    OutOfOrderBlock,
    TimestampOverflow,
    OutputTooLarge,
}

impl fmt::Display for SyncError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::InvalidConfiguration => "multi-source synchronizer configuration is invalid",
            Self::InvalidSource => "source ID is invalid or duplicated",
            Self::InvalidBlock => "capture block format or frame count is invalid",
            Self::FormatMismatch => "capture source format does not match the synchronizer",
            Self::NonFiniteSample => "capture block contains a non-finite sample",
            Self::QueueFull => "capture source queue is full",
            Self::SegmentQueueFull => "capture source segment queue is full",
            Self::OutOfOrderBlock => "capture blocks overlap or arrive out of order",
            Self::TimestampOverflow => "QPC position cannot be represented on the sample clock",
            Self::OutputTooLarge => "render block exceeds the configured frame bound",
        })
    }
}

impl std::error::Error for SyncError {}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SourceSyncStats {
    /// Frames that were unavailable and therefore zero-filled in this render.
    pub underrun_frames: usize,
    /// Queued frames that arrived too late for this render window and were dropped.
    pub late_frames: usize,
    /// Frames still waiting after this render block.
    pub queued_frames: usize,
}

#[derive(Clone, Copy, Debug)]
struct Segment {
    start_frame: u64,
    frames: usize,
}

struct SourceQueue {
    samples: Vec<f32>,
    sample_head: usize,
    queued_frames: usize,
    segments: Vec<Segment>,
    segment_head: usize,
    segment_len: usize,
    aligned: Vec<f32>,
    stats: SourceSyncStats,
}

impl SourceQueue {
    fn new(
        capacity_frames: usize,
        segment_capacity: usize,
        max_block_frames: usize,
        channels: u8,
    ) -> Self {
        Self {
            samples: vec![0.0; capacity_frames * usize::from(channels)],
            sample_head: 0,
            queued_frames: 0,
            segments: vec![
                Segment {
                    start_frame: 0,
                    frames: 0
                };
                segment_capacity
            ],
            segment_head: 0,
            segment_len: 0,
            aligned: vec![0.0; max_block_frames * usize::from(channels)],
            stats: SourceSyncStats::default(),
        }
    }

    fn capacity_frames(&self, channels: u8) -> usize {
        self.samples.len() / usize::from(channels)
    }

    fn push(
        &mut self,
        start_frame: u64,
        frames: usize,
        samples: &[f32],
        channels: u8,
    ) -> Result<(), SyncError> {
        if frames == 0
            || frames > MAX_SYNC_RESAMPLED_BLOCK_FRAMES
            || samples.len() != frames * usize::from(channels)
        {
            return Err(SyncError::InvalidBlock);
        }
        if samples.iter().any(|sample| !sample.is_finite()) {
            return Err(SyncError::NonFiniteSample);
        }
        let end_frame = start_frame
            .checked_add(frames as u64)
            .ok_or(SyncError::TimestampOverflow)?;
        if self.segment_len > 0 {
            let last_index = (self.segment_head + self.segment_len - 1) % self.segments.len();
            let last = self.segments[last_index];
            let last_end = last
                .start_frame
                .checked_add(last.frames as u64)
                .ok_or(SyncError::TimestampOverflow)?;
            if start_frame < last_end {
                return Err(SyncError::OutOfOrderBlock);
            }
        }
        let capacity = self.capacity_frames(channels);
        if frames > capacity - self.queued_frames {
            return Err(SyncError::QueueFull);
        }
        if self.segment_len == self.segments.len() {
            return Err(SyncError::SegmentQueueFull);
        }

        let write_frame = (self.sample_head + self.queued_frames) % capacity;
        let channels_usize = usize::from(channels);
        let first_frames = frames.min(capacity - write_frame);
        let first_samples = first_frames * channels_usize;
        let write_sample = write_frame * channels_usize;
        self.samples[write_sample..write_sample + first_samples]
            .copy_from_slice(&samples[..first_samples]);
        if first_frames < frames {
            let remaining_samples = (frames - first_frames) * channels_usize;
            self.samples[..remaining_samples].copy_from_slice(&samples[first_samples..]);
        }
        let segment_index = (self.segment_head + self.segment_len) % self.segments.len();
        self.segments[segment_index] = Segment {
            start_frame,
            frames,
        };
        self.segment_len += 1;
        self.queued_frames += frames;
        let _ = end_frame;
        Ok(())
    }

    fn render(&mut self, start_frame: u64, frames: usize, channels: u8) -> Result<(), SyncError> {
        let end_frame = start_frame
            .checked_add(frames as u64)
            .ok_or(SyncError::TimestampOverflow)?;
        let channels_usize = usize::from(channels);
        let output_samples = frames * channels_usize;
        self.aligned[..output_samples].fill(0.0);
        self.stats = SourceSyncStats::default();
        let mut covered_until = start_frame;

        while self.segment_len > 0 {
            let segment = self.segments[self.segment_head];
            let segment_end = segment
                .start_frame
                .checked_add(segment.frames as u64)
                .ok_or(SyncError::TimestampOverflow)?;
            if segment_end <= start_frame {
                self.consume(segment.frames, channels);
                self.stats.late_frames += segment.frames;
                continue;
            }
            if segment.start_frame >= end_frame {
                break;
            }

            let overlap_start = segment.start_frame.max(start_frame);
            let overlap_end = segment_end.min(end_frame);
            if overlap_start > covered_until {
                self.stats.underrun_frames += (overlap_start - covered_until) as usize;
            }
            let source_offset = (overlap_start - segment.start_frame) as usize;
            let copy_frames = (overlap_end - overlap_start) as usize;
            let destination_offset = (overlap_start - start_frame) as usize;
            self.stats.late_frames += source_offset;
            self.copy_to_aligned(source_offset, destination_offset, copy_frames, channels);
            let consumed_before = source_offset;
            let consumed_now = copy_frames;
            self.consume(consumed_before + consumed_now, channels);
            covered_until = overlap_end;
            if overlap_end == segment_end {
                // Any unconsumed tail is zero here; `consume` has removed the whole segment.
                continue;
            }
            break;
        }
        if covered_until < end_frame {
            self.stats.underrun_frames += (end_frame - covered_until) as usize;
        }
        self.stats.queued_frames = self.queued_frames;
        Ok(())
    }

    fn copy_to_aligned(
        &mut self,
        source_offset: usize,
        destination_offset: usize,
        frames: usize,
        channels: u8,
    ) {
        let capacity = self.capacity_frames(channels);
        let channels = usize::from(channels);
        let source_frame = (self.sample_head + source_offset) % capacity;
        let first_frames = frames.min(capacity - source_frame);
        let first_samples = first_frames * channels;
        let source_sample = source_frame * channels;
        let destination_sample = destination_offset * channels;
        self.aligned[destination_sample..destination_sample + first_samples]
            .copy_from_slice(&self.samples[source_sample..source_sample + first_samples]);
        if first_frames < frames {
            let remaining_samples = (frames - first_frames) * channels;
            let destination = destination_sample + first_samples;
            self.aligned[destination..destination + remaining_samples]
                .copy_from_slice(&self.samples[..remaining_samples]);
        }
    }

    fn consume(&mut self, frames: usize, channels: u8) {
        let mut remaining = frames;
        let capacity = self.capacity_frames(channels);
        while remaining > 0 && self.segment_len > 0 {
            let current = &mut self.segments[self.segment_head];
            let consumed = remaining.min(current.frames);
            current.start_frame += consumed as u64;
            current.frames -= consumed;
            self.sample_head = (self.sample_head + consumed) % capacity;
            self.queued_frames -= consumed;
            remaining -= consumed;
            if current.frames == 0 {
                self.segment_head = (self.segment_head + 1) % self.segments.len();
                self.segment_len -= 1;
            }
        }
    }
}

/// Fixed-capacity capture queues and output scratch for a common QPC/sample clock.
pub struct MultiSourcePcmSynchronizer {
    source_ids: Vec<String>,
    queues: Vec<SourceQueue>,
    drift_resamplers: Vec<DriftResampler>,
    source_sample_rates_hz: Vec<u32>,
    sample_rate_hz: u32,
    channels: u8,
    qpc_frequency: u64,
    max_block_frames: usize,
}

impl MultiSourcePcmSynchronizer {
    /// Allocate synchronizer buffers. `queue_frames_per_source` and
    /// `segments_per_source` bound all future packet storage. `qpc_frequency`
    /// is the number of timestamp units per second.
    pub fn new(
        source_ids: &[String],
        sample_rate_hz: u32,
        channels: u8,
        qpc_frequency: u64,
        max_block_frames: usize,
        queue_frames_per_source: usize,
        segments_per_source: usize,
    ) -> Result<Self, SyncError> {
        let source_rates = vec![sample_rate_hz; source_ids.len()];
        Self::new_with_source_rates(
            source_ids,
            sample_rate_hz,
            &source_rates,
            channels,
            qpc_frequency,
            max_block_frames,
            queue_frames_per_source,
            segments_per_source,
        )
    }

    /// Construct a synchronizer with a common bus clock and per-source nominal rates.
    // Keep the established packet/configuration API stable; parameters map directly to the audio clock model.
    #[allow(clippy::too_many_arguments)]
    pub fn new_with_source_rates(
        source_ids: &[String],
        sample_rate_hz: u32,
        source_sample_rates_hz: &[u32],
        channels: u8,
        qpc_frequency: u64,
        max_block_frames: usize,
        queue_frames_per_source: usize,
        segments_per_source: usize,
    ) -> Result<Self, SyncError> {
        if source_ids.is_empty()
            || source_ids.len() > MAX_SYNC_SOURCES
            || source_sample_rates_hz.len() != source_ids.len()
            || !(8_000..=192_000).contains(&sample_rate_hz)
            || !(1..=8).contains(&channels)
            || qpc_frequency == 0
            || max_block_frames == 0
            || max_block_frames > MAX_SYNC_BLOCK_FRAMES
            || queue_frames_per_source < max_block_frames
            || segments_per_source == 0
            || segments_per_source > MAX_SYNC_SEGMENTS_PER_SOURCE
        {
            return Err(SyncError::InvalidConfiguration);
        }
        for &source_rate in source_sample_rates_hz {
            if !(8_000..=192_000).contains(&source_rate)
                || u64::from(source_rate) * u64::from(MIN_SYNC_RATE_RATIO_DENOMINATOR)
                    < u64::from(sample_rate_hz) * u64::from(MIN_SYNC_RATE_RATIO_NUMERATOR)
                || u64::from(source_rate)
                    > u64::from(sample_rate_hz) * u64::from(MAX_SYNC_RATE_RATIO_NUMERATOR)
            {
                return Err(SyncError::InvalidConfiguration);
            }
        }
        for (index, id) in source_ids.iter().enumerate() {
            if id.trim().is_empty() || source_ids[..index].iter().any(|previous| previous == id) {
                return Err(SyncError::InvalidSource);
            }
        }
        let sample_bytes = source_ids
            .len()
            .checked_mul(queue_frames_per_source)
            .and_then(|frames| frames.checked_mul(usize::from(channels)))
            .and_then(|samples| samples.checked_mul(std::mem::size_of::<f32>()))
            .ok_or(SyncError::InvalidConfiguration)?;
        let output_bytes = source_ids
            .len()
            .checked_mul(max_block_frames)
            .and_then(|frames| frames.checked_mul(usize::from(channels)))
            .and_then(|samples| samples.checked_mul(std::mem::size_of::<f32>()))
            .ok_or(SyncError::InvalidConfiguration)?;
        let resampler_bytes = source_sample_rates_hz
            .iter()
            .try_fold(0usize, |bytes, rate| {
                let frames = DriftResampler::output_capacity_frames(
                    max_block_frames,
                    *rate,
                    sample_rate_hz,
                )?;
                let samples = frames
                    .checked_mul(usize::from(channels))
                    .and_then(|samples| samples.checked_add(3 * usize::from(channels)))
                    .ok_or(SyncError::InvalidConfiguration)?;
                bytes
                    .checked_add(
                        samples
                            .checked_mul(std::mem::size_of::<f32>())
                            .ok_or(SyncError::InvalidConfiguration)?,
                    )
                    .ok_or(SyncError::InvalidConfiguration)
            })?;
        if sample_bytes
            .checked_add(output_bytes)
            .and_then(|bytes| bytes.checked_add(resampler_bytes))
            .is_none_or(|bytes| bytes > MAX_SYNC_QUEUE_BYTES)
        {
            return Err(SyncError::InvalidConfiguration);
        }
        Ok(Self {
            source_ids: source_ids.to_vec(),
            queues: (0..source_ids.len())
                .map(|_| {
                    SourceQueue::new(
                        queue_frames_per_source,
                        segments_per_source,
                        max_block_frames,
                        channels,
                    )
                })
                .collect(),
            drift_resamplers: source_sample_rates_hz
                .iter()
                .map(|rate| DriftResampler::new(max_block_frames, channels, *rate, sample_rate_hz))
                .collect::<Result<Vec<_>, _>>()?,
            source_sample_rates_hz: source_sample_rates_hz.to_vec(),
            sample_rate_hz,
            channels,
            qpc_frequency,
            max_block_frames,
        })
    }

    pub fn source_ids(&self) -> &[String] {
        &self.source_ids
    }

    pub fn sample_rate_hz(&self) -> u32 {
        self.sample_rate_hz
    }
    pub fn channels(&self) -> u8 {
        self.channels
    }

    /// Queue one packet. `start_qpc` is the timestamp of its first frame.
    /// A full queue is reported immediately; callers should
    /// drop that packet and surface the overrun rather than block a capture thread.
    pub fn push(
        &mut self,
        source_index: usize,
        start_qpc: u64,
        sample_rate_hz: u32,
        channels: u8,
        samples: &[f32],
    ) -> Result<(), SyncError> {
        if source_index >= self.source_ids.len() {
            return Err(SyncError::InvalidSource);
        }
        if self.source_sample_rates_hz[source_index] != sample_rate_hz || channels != self.channels
        {
            return Err(SyncError::FormatMismatch);
        }
        if samples.is_empty() || !samples.len().is_multiple_of(usize::from(channels)) {
            return Err(SyncError::InvalidBlock);
        }
        let frames = samples.len() / usize::from(channels);
        if frames > self.max_block_frames {
            return Err(SyncError::InvalidBlock);
        }
        self.push_with_drift_ppm(
            source_index,
            start_qpc,
            sample_rate_hz,
            channels,
            samples,
            0,
        )
    }

    /// Queue one capture packet after opt-in clock-drift correction.
    /// `drift_ppm` is the measured source clock error: positive values mean
    /// the source clock runs faster than nominal. The bounded linear
    /// resampler converts it to the synchronizer's nominal sample clock.
    /// Supply a stable measured value for every packet of this source; this
    /// method does not estimate drift or correct channel layout. The source
    /// must use either `push` or this method consistently for its lifetime.
    pub fn push_with_drift_ppm(
        &mut self,
        source_index: usize,
        start_qpc: u64,
        sample_rate_hz: u32,
        channels: u8,
        samples: &[f32],
        drift_ppm: i32,
    ) -> Result<(), SyncError> {
        if source_index >= self.source_ids.len() {
            return Err(SyncError::InvalidSource);
        }
        if self.source_sample_rates_hz[source_index] != sample_rate_hz || channels != self.channels
        {
            return Err(SyncError::FormatMismatch);
        }
        if samples.is_empty() || !samples.len().is_multiple_of(usize::from(channels)) {
            return Err(SyncError::InvalidBlock);
        }
        let input_frames = samples.len() / usize::from(channels);
        if input_frames > self.max_block_frames {
            return Err(SyncError::InvalidBlock);
        }
        if samples.iter().any(|sample| !sample.is_finite()) {
            return Err(SyncError::NonFiniteSample);
        }
        let start_frame = self.qpc_to_frame(start_qpc)?;
        let resampler = self
            .drift_resamplers
            .get_mut(source_index)
            .ok_or(SyncError::InvalidSource)?;
        let old_phase = resampler.phase;
        let old_has_previous = resampler.has_previous;
        let old_has_previous_previous = resampler.has_previous_previous;
        let old_has_previous_third = resampler.has_previous_third;
        let mut old_previous = [0.0; 8];
        let mut old_previous_previous = [0.0; 8];
        let mut old_previous_third = [0.0; 8];
        old_previous[..usize::from(channels)].copy_from_slice(&resampler.previous_frame);
        old_previous_previous[..usize::from(channels)]
            .copy_from_slice(&resampler.previous_previous_frame);
        old_previous_third[..usize::from(channels)]
            .copy_from_slice(&resampler.previous_third_frame);
        let qpc_packet_output_frames = if sample_rate_hz == self.sample_rate_hz {
            0
        } else {
            qpc_packet_output_frames(
                start_qpc,
                input_frames,
                sample_rate_hz,
                self.sample_rate_hz,
                self.qpc_frequency,
                drift_ppm,
            )?
        };
        let start_fraction = ((u128::from(start_qpc) * u128::from(self.sample_rate_hz))
            % u128::from(self.qpc_frequency)) as f64
            / self.qpc_frequency as f64;
        let converted = resampler.process(
            samples,
            channels,
            sample_rate_hz,
            self.sample_rate_hz,
            drift_ppm,
            qpc_packet_output_frames,
            start_fraction,
        )?;
        if converted.is_empty() {
            return Ok(());
        }
        let queue = self
            .queues
            .get_mut(source_index)
            .ok_or(SyncError::InvalidSource)?;
        if let Err(error) = queue.push(
            start_frame,
            converted.len() / usize::from(channels),
            converted,
            channels,
        ) {
            self.drift_resamplers[source_index].phase = old_phase;
            self.drift_resamplers[source_index].has_previous = old_has_previous;
            self.drift_resamplers[source_index].has_previous_previous = old_has_previous_previous;
            self.drift_resamplers[source_index].has_previous_third = old_has_previous_third;
            self.drift_resamplers[source_index]
                .previous_frame
                .copy_from_slice(&old_previous[..usize::from(channels)]);
            self.drift_resamplers[source_index]
                .previous_previous_frame
                .copy_from_slice(&old_previous_previous[..usize::from(channels)]);
            self.drift_resamplers[source_index]
                .previous_third_frame
                .copy_from_slice(&old_previous_third[..usize::from(channels)]);
            return Err(error);
        }
        Ok(())
    }

    /// Align every source to the render start QPC. Missing intervals are
    /// zero-filled and reported; stale queued audio is discarded and counted.
    pub fn render(&mut self, start_qpc: u64, frames: usize) -> Result<(), SyncError> {
        if frames == 0 || frames > self.max_block_frames {
            return Err(SyncError::OutputTooLarge);
        }
        let start_frame = self.qpc_to_frame(start_qpc)?;
        for queue in &mut self.queues {
            queue.render(start_frame, frames, self.channels)?;
        }
        Ok(())
    }

    /// Aligned interleaved Float32 source block from the most recent render.
    pub fn source_samples(&self, source_index: usize, frames: usize) -> Option<&[f32]> {
        let queue = self.queues.get(source_index)?;
        let sample_count = frames.checked_mul(usize::from(self.channels))?;
        if frames > self.max_block_frames {
            return None;
        }
        Some(&queue.aligned[..sample_count])
    }

    pub fn source_stats(&self, source_index: usize) -> Option<SourceSyncStats> {
        self.queues.get(source_index).map(|queue| queue.stats)
    }

    fn qpc_to_frame(&self, qpc: u64) -> Result<u64, SyncError> {
        let frame = u128::from(qpc)
            .checked_mul(u128::from(self.sample_rate_hz))
            .ok_or(SyncError::TimestampOverflow)?
            / u128::from(self.qpc_frequency);
        u64::try_from(frame).map_err(|_| SyncError::TimestampOverflow)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn synchronizer(ids: &[&str]) -> MultiSourcePcmSynchronizer {
        let ids = ids.iter().map(|id| (*id).to_owned()).collect::<Vec<_>>();
        MultiSourcePcmSynchronizer::new(&ids, 8_000, 1, 8_000, 8, 16, 8).unwrap()
    }

    #[test]
    fn independent_sources_are_aligned_to_qpc_window_and_gaps_zero_filled() {
        let mut sync = synchronizer(&["a", "b"]);
        sync.push(0, 10, 8_000, 1, &[1.0, 2.0, 3.0, 4.0]).unwrap();
        sync.push(1, 12, 8_000, 1, &[10.0, 20.0]).unwrap();
        sync.render(10, 4).unwrap();

        assert_eq!(sync.source_samples(0, 4).unwrap(), &[1.0, 2.0, 3.0, 4.0]);
        assert_eq!(sync.source_samples(1, 4).unwrap(), &[0.0, 0.0, 10.0, 20.0]);
        assert_eq!(sync.source_stats(0).unwrap().underrun_frames, 0);
        assert_eq!(sync.source_stats(1).unwrap().underrun_frames, 2);
        assert_eq!(sync.source_stats(1).unwrap().queued_frames, 0);
    }

    #[test]
    fn late_frames_are_dropped_and_counted_before_aligned_copy() {
        let mut sync = synchronizer(&["a"]);
        sync.push(0, 10, 8_000, 1, &[1.0, 2.0, 3.0, 4.0]).unwrap();
        sync.render(12, 2).unwrap();
        assert_eq!(sync.source_samples(0, 2).unwrap(), &[3.0, 4.0]);
        assert_eq!(sync.source_stats(0).unwrap().late_frames, 2);
        assert_eq!(sync.source_stats(0).unwrap().underrun_frames, 0);
    }

    #[test]
    fn bounded_queue_reports_overrun_and_rejects_overlapping_packets() {
        let ids = vec!["a".to_owned()];
        let mut sync = MultiSourcePcmSynchronizer::new(&ids, 8_000, 1, 8_000, 4, 4, 2).unwrap();
        sync.push(0, 0, 8_000, 1, &[1.0, 2.0, 3.0, 4.0]).unwrap();
        assert_eq!(sync.push(0, 4, 8_000, 1, &[5.0]), Err(SyncError::QueueFull));
        assert_eq!(
            sync.push(0, 3, 8_000, 1, &[5.0]),
            Err(SyncError::OutOfOrderBlock)
        );
    }

    #[test]
    fn partial_render_and_ring_wrap_preserve_frame_order() {
        let ids = vec!["a".to_owned()];
        let mut sync = MultiSourcePcmSynchronizer::new(&ids, 8_000, 1, 8_000, 4, 4, 4).unwrap();
        sync.push(0, 0, 8_000, 1, &[1.0, 2.0, 3.0]).unwrap();
        sync.render(0, 2).unwrap();
        assert_eq!(sync.source_samples(0, 2).unwrap(), &[1.0, 2.0]);
        assert_eq!(sync.source_stats(0).unwrap().queued_frames, 1);

        sync.push(0, 3, 8_000, 1, &[4.0, 5.0, 6.0]).unwrap();
        sync.render(2, 4).unwrap();
        assert_eq!(sync.source_samples(0, 4).unwrap(), &[3.0, 4.0, 5.0, 6.0]);
        assert_eq!(sync.source_stats(0).unwrap().queued_frames, 0);
    }

    #[test]
    fn rejects_format_mismatch_and_invalid_samples() {
        let mut sync = synchronizer(&["a"]);
        assert_eq!(
            sync.push(0, 0, 48_000, 1, &[1.0]),
            Err(SyncError::FormatMismatch)
        );
        assert_eq!(
            sync.push(0, 0, 8_000, 1, &[f32::NAN]),
            Err(SyncError::NonFiniteSample)
        );
    }

    #[test]
    fn rejects_unbounded_segment_and_memory_configuration() {
        let ids = vec!["a".to_owned()];
        assert_eq!(
            MultiSourcePcmSynchronizer::new(
                &ids,
                48_000,
                2,
                10_000_000,
                4,
                8,
                MAX_SYNC_SEGMENTS_PER_SOURCE + 1,
            )
            .err()
            .unwrap(),
            SyncError::InvalidConfiguration
        );
        let many_ids = (0..MAX_SYNC_SOURCES)
            .map(|index| format!("source-{index}"))
            .collect::<Vec<_>>();
        assert_eq!(
            MultiSourcePcmSynchronizer::new(&many_ids, 192_000, 8, 10_000_000, 8_192, 32_768, 8)
                .err()
                .unwrap(),
            SyncError::InvalidConfiguration
        );
    }

    #[test]
    fn nominal_rate_conversion_aligns_mixed_sources_on_bus_clock() {
        let ids = vec!["44k".to_owned(), "48k".to_owned()];
        let mut sync = MultiSourcePcmSynchronizer::new_with_source_rates(
            &ids,
            48_000,
            &[44_100, 48_000],
            1,
            48_000,
            512,
            1_024,
            8,
        )
        .unwrap();
        let input_44k = (0..441).map(|i| i as f32).collect::<Vec<_>>();
        let input_48k = (0..480).map(|i| (i as f32) * 2.0).collect::<Vec<_>>();
        sync.push(0, 0, 44_100, 1, &input_44k).unwrap();
        sync.push(1, 0, 48_000, 1, &input_48k).unwrap();
        sync.render(0, 480).unwrap();
        assert_eq!(sync.source_stats(0).unwrap().underrun_frames, 0);
        assert_eq!(sync.source_stats(1).unwrap().underrun_frames, 0);
        assert_eq!(sync.source_samples(0, 480).unwrap()[0], 0.0);
        assert_eq!(sync.source_samples(0, 480).unwrap()[479], 440.0);
        assert_eq!(sync.source_samples(1, 480).unwrap()[479], 958.0);
    }

    #[test]
    fn unequal_rate_ramp_stays_phase_continuous_across_qpc_packet_edges() {
        let ids = vec!["44k".to_owned()];
        let mut sync = MultiSourcePcmSynchronizer::new_with_source_rates(
            &ids,
            48_000,
            &[44_100],
            1,
            44_100_000,
            1_024,
            4_096,
            8,
        )
        .unwrap();
        for packet_index in 0..3u64 {
            let first_source_frame = packet_index * 1_024;
            let start_qpc = first_source_frame * 1_000;
            let ramp = (first_source_frame..first_source_frame + 1_024)
                .map(|frame| frame as f32)
                .collect::<Vec<_>>();
            sync.push(0, start_qpc, 44_100, 1, &ramp).unwrap();
        }

        let total_output_frames = (3u64 * 1_024 * 48_000 / 44_100) as usize;
        let mut rendered = Vec::with_capacity(total_output_frames);
        let mut frame = 0usize;
        while frame < total_output_frames {
            let count = (total_output_frames - frame).min(1_024);
            let qpc = (frame as u128 * 44_100_000).div_ceil(48_000) as u64;
            sync.render(qpc, count).unwrap();
            rendered.extend_from_slice(sync.source_samples(0, count).unwrap());
            frame += count;
        }
        for (bus_frame, sample) in rendered.iter().enumerate() {
            let expected = bus_frame as f32 * 44_100.0 / 48_000.0;
            assert!(
                (sample - expected).abs() < 0.002,
                "frame {bus_frame}: {sample} != {expected}"
            );
        }
        assert!(rendered
            .windows(2)
            .all(|pair| (pair[1] - pair[0] - 0.91875).abs() < 0.003));
    }

    #[test]
    fn fractional_qpc_boundaries_keep_irregular_packets_ordered() {
        let ids = vec!["44k".to_owned()];
        let mut sync = MultiSourcePcmSynchronizer::new_with_source_rates(
            &ids,
            48_000,
            &[44_100],
            1,
            44_100_000,
            1_024,
            8_192,
            8,
        )
        .unwrap();
        let sizes = [1_024, 997, 1_013, 1_001, 1_024];
        let mut source_frame = 0u64;
        let mut expected_starts = Vec::new();
        for (index, frames) in sizes.into_iter().enumerate() {
            let qpc = source_frame * 1_000;
            expected_starts.push(sync.qpc_to_frame(qpc).unwrap());
            let packet = vec![index as f32; frames];
            sync.push(0, qpc, 44_100, 1, &packet).unwrap();
            source_frame += frames as u64;
        }
        let queue = &sync.queues[0];
        for (index, expected_start) in expected_starts.into_iter().enumerate() {
            let segment = queue.segments[index];
            assert_eq!(segment.start_frame, expected_start);
            if index + 1 < queue.segment_len {
                let next = queue.segments[index + 1];
                assert!(segment.start_frame + segment.frames as u64 <= next.start_frame);
            }
        }
        assert_eq!(sync.drift_resamplers[0].phase, 0.0);
    }

    #[test]
    fn qpc_packet_duration_includes_positive_and_negative_clock_drift() {
        let positive = qpc_packet_output_frames(0, 441, 44_100, 48_000, 44_100_000, 2_000).unwrap();
        let negative =
            qpc_packet_output_frames(0, 441, 44_100, 48_000, 44_100_000, -2_000).unwrap();
        assert_eq!(positive, 479);
        assert_eq!(negative, 480);
    }

    #[test]
    fn drift_adjusted_packet_duration_tracks_next_qpc_start() {
        for drift_ppm in [1_000, -1_000] {
            let ids = vec!["44k".to_owned()];
            let mut sync = MultiSourcePcmSynchronizer::new_with_source_rates(
                &ids,
                48_000,
                &[44_100],
                1,
                44_100_000,
                512,
                2_048,
                8,
            )
            .unwrap();
            let frames = 441u64;
            let scale = 1_000_000i128 + i128::from(drift_ppm);
            let denominator = 44_100i128 * scale;
            for packet_index in 0..4i128 {
                let elapsed =
                    packet_index * i128::from(frames) * 44_100_000i128 * 1_000_000 / denominator;
                let packet_qpc = u64::try_from(elapsed).unwrap();
                let packet = vec![packet_index as f32; frames as usize];
                sync.push_with_drift_ppm(0, packet_qpc, 44_100, 1, &packet, drift_ppm)
                    .unwrap();
            }
        }
    }

    #[test]
    fn rejects_unsafe_nominal_rate_ratios() {
        let ids = vec!["a".to_owned()];
        assert_eq!(
            MultiSourcePcmSynchronizer::new_with_source_rates(
                &ids,
                48_000,
                &[8_000],
                1,
                48_000,
                64,
                128,
                8,
            )
            .err(),
            Some(SyncError::InvalidConfiguration)
        );
    }

    #[test]
    fn drift_resampler_interpolates_and_bounds_correction() {
        let mut resampler = DriftResampler::new(512, 1, 8_000, 8_000).unwrap();
        let input = (0..501).map(|v| v as f32).collect::<Vec<_>>();
        let corrected = resampler
            .process(&input, 1, 8_000, 8_000, 2_000, 0, 0.0)
            .unwrap();
        assert_eq!(corrected.len(), 500);
        assert!((corrected[1] - 1.002).abs() < 0.0001);
        assert_eq!(
            resampler
                .process(&input, 1, 8_000, 8_000, MAX_SYNC_DRIFT_PPM + 1, 0, 0.0)
                .err(),
            Some(SyncError::InvalidConfiguration)
        );
    }

    #[test]
    fn drift_resampler_carries_fractional_phase_across_packets() {
        let mut resampler = DriftResampler::new(512, 1, 8_000, 8_000).unwrap();
        let input = vec![1.0; 500];
        let mut outputs = 0;
        for _ in 0..100 {
            outputs += resampler
                .process(&input, 1, 8_000, 8_000, 2_000, 0, 0.0)
                .unwrap()
                .len();
        }
        // The packet edge remains continuous; over time the faster source
        // contributes fewer output samples.
        assert!((49_899..=49_901).contains(&outputs));
        assert!((-1.0..=0.0).contains(&resampler.phase));
    }

    #[test]
    fn drift_corrected_packets_follow_qpc_packet_starts() {
        let ids = vec!["a".to_owned()];
        let mut sync =
            MultiSourcePcmSynchronizer::new(&ids, 8_000, 1, 8_000, 512, 1_024, 8).unwrap();
        let packet = vec![1.0; 500];
        sync.push_with_drift_ppm(0, 0, 8_000, 1, &packet, 2_000)
            .unwrap();
        // A +2,000 ppm source clock presents the next 500-frame packet after
        // about 499 frames on the nominal QPC/sample clock.
        sync.push_with_drift_ppm(0, 499, 8_000, 1, &packet, 2_000)
            .unwrap();
        sync.render(0, 499).unwrap();
        assert_eq!(sync.source_stats(0).unwrap().queued_frames, 499);
        sync.render(499, 499).unwrap();
        assert_eq!(sync.source_stats(0).unwrap().underrun_frames, 0);
    }

    #[test]
    fn qpc_drift_estimator_reports_nominal_and_positive_clock_error() {
        let mut nominal = QpcDriftEstimator::new(1_000, 1_000_000, 1_000_000).unwrap();
        assert_eq!(nominal.observe(0, 100).unwrap(), None);
        for packet in 1..=10 {
            let estimate = nominal.observe(packet * 100_000, 100).unwrap();
            if packet == 10 {
                assert_eq!(estimate, Some(0));
            }
        }

        let mut faster = QpcDriftEstimator::new(1_000, 1_000_000, 1_000_000).unwrap();
        assert_eq!(faster.observe(0, 100).unwrap(), None);
        let mut estimate = None;
        for packet in 1..=11 {
            estimate = faster.observe(packet * 99_990, 100).unwrap();
        }
        assert_eq!(estimate, Some(100));

        let mut slower = QpcDriftEstimator::new(1_000, 1_000_000, 1_000_000).unwrap();
        slower.observe(0, 100).unwrap();
        let mut estimate = None;
        for packet in 1..=11 {
            estimate = slower.observe(packet * 100_010, 100).unwrap();
        }
        assert_eq!(estimate, Some(-100));
    }

    #[test]
    fn qpc_drift_estimator_smooths_and_resets_after_discontinuities() {
        let mut estimator = QpcDriftEstimator::new(1_000, 1_000_000, 1_000_000).unwrap();
        estimator.observe(0, 1_001).unwrap();
        assert_eq!(estimator.observe(1_000_000, 1_000).unwrap(), Some(1_000));
        assert_eq!(estimator.observe(2_000_000, 1_000).unwrap(), Some(750));
        assert_eq!(
            estimator.observe(1_500_000, 100).unwrap_err(),
            DriftEstimateError::TimestampDiscontinuity
        );
        assert_eq!(estimator.reset_count(), 1);
        assert_eq!(estimator.observe(1_600_000, 100).unwrap(), None);

        // A long pause drops the stale correction and starts a fresh window.
        assert_eq!(estimator.observe(7_000_001, 100).unwrap(), None);
        assert_eq!(estimator.reset_count(), 2);
    }

    #[test]
    fn qpc_drift_estimator_rejects_invalid_and_out_of_range_measurements() {
        assert_eq!(
            QpcDriftEstimator::new(0, 1_000_000, 1_000).err(),
            Some(DriftEstimateError::InvalidConfiguration)
        );
        assert_eq!(
            QpcDriftEstimator::new(1_000, 1_000_000, 0).err(),
            Some(DriftEstimateError::InvalidConfiguration)
        );
        assert_eq!(
            QpcDriftEstimator::new(1_000, 1_000_000, u64::MAX / 4 + 1).err(),
            Some(DriftEstimateError::InvalidConfiguration)
        );
        let mut estimator = QpcDriftEstimator::new(1_000, 1_000_000, 1_000_000).unwrap();
        assert_eq!(
            estimator.observe(0, 0),
            Err(DriftEstimateError::InvalidPacket)
        );
        assert_eq!(estimator.reset_count(), 1);
        estimator.observe(0, 1_003).unwrap();
        assert_eq!(
            estimator.observe(1_000_000, 1_000),
            Err(DriftEstimateError::OutOfRange)
        );
        assert_eq!(estimator.reset_count(), 2);
        assert_eq!(estimator.observe(2_000_000, 1_000).unwrap(), Some(0));
    }
}
