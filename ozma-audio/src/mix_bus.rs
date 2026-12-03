// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Bounded, backend-neutral float PCM mixing for saved audio mix buses.
//!
//! This is a Float32 block-processing primitive. It does not open devices,
//! convert sample rates, schedule real-time callbacks, or apply saved routes.

use crate::routing_store::{
    AudioIntentBusSampleFormat, AudioIntentMixBus, AudioIntentMixBusInput,
    MAX_AUDIO_INTENT_BUS_INPUTS, MAX_AUDIO_INTENT_MIX_BUSES, MAX_AUDIO_INTENT_PLUMBS,
};
use std::collections::{HashMap, HashSet};

/// Reusable one-source PCM processor for a manual live relay. It performs no
/// resampling and accepts only the bus's exact saved rate/channel/encoding.
pub struct MixBusPcmBlockProcessor {
    bus_id: String,
    source_id: String,
    sample_rate_hz: u32,
    channels: u8,
    sample_format: AudioIntentBusSampleFormat,
    workspace: MixGraphWorkspace,
    decoded: Vec<f32>,
}

impl MixBusPcmBlockProcessor {
    pub fn new(
        bus: &AudioIntentMixBus,
        source_id: &str,
        sample_rate_hz: u32,
        channels: u8,
        sample_format: AudioIntentBusSampleFormat,
    ) -> Result<Self, String> {
        if bus.inputs.len() != 1 {
            return Err(
                "experimental live mix-bus relay supports exactly one active source per bus"
                    .to_owned(),
            );
        }
        if bus.inputs[0].source_id != source_id {
            return Err(
                "mix-bus source identity does not match the verified relay source".to_owned(),
            );
        }
        if bus.output_format.sample_rate_hz != sample_rate_hz
            || bus.output_format.channels != channels
            || bus.output_format.sample_format != sample_format
        {
            return Err(format!(
                "mix-bus output format must exactly match captured PCM ({} Hz, {} channels, {:?}); resampling and format conversion are unavailable",
                sample_rate_hz, channels, sample_format
            ));
        }
        let workspace = MixGraphWorkspace::new(std::slice::from_ref(bus), MAX_MIX_BLOCK_FRAMES)?;
        if workspace.source_ids() != [source_id] {
            return Err("mix-bus graph contains an unexpected PCM source".to_owned());
        }
        Ok(Self {
            bus_id: bus.id.clone(),
            source_id: source_id.to_owned(),
            sample_rate_hz,
            channels,
            sample_format,
            workspace,
            decoded: Vec::new(),
        })
    }

    /// Transform one interleaved PCM chunk into caller-owned storage.
    pub fn process_pcm(
        &mut self,
        input: &[u8],
        frames: usize,
        output: &mut Vec<u8>,
    ) -> Result<(), String> {
        let expected = frames
            .checked_mul(usize::from(self.channels))
            .and_then(|samples| {
                samples.checked_mul(crate::pcm_convert::bytes_per_sample(self.sample_format))
            })
            .ok_or_else(|| "mix-bus PCM block size overflowed".to_owned())?;
        if input.len() != expected {
            return Err(
                "captured PCM byte length does not match frame count and bus format".to_owned(),
            );
        }
        crate::pcm_convert::decode_pcm_into(input, self.sample_format, &mut self.decoded)?;
        self.workspace.render(
            &[MixGraphSourcePcm {
                source_id: &self.source_id,
                sample_rate_hz: self.sample_rate_hz,
                channels: self.channels,
                samples: &self.decoded,
            }],
            frames,
        )?;
        let mixed = self
            .workspace
            .output_samples(&self.bus_id)
            .ok_or_else(|| "mix-bus workspace did not produce output".to_owned())?;
        crate::pcm_convert::encode_pcm_into(mixed, self.sample_format, output)
    }
}

/// Encoded capture format for a stable application Plumb in a multi-source bus.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MultiSourcePcmFormat {
    pub source_id: String,
    pub sample_rate_hz: u32,
    pub channels: u8,
    pub sample_format: AudioIntentBusSampleFormat,
}

/// Reusable encoded-block processor for a saved bus with multiple captured sources.
///
/// Every source is decoded into reusable Float32 scratch and placed in its
/// timestamped bounded queue. A requested QPC window aligns all sources, mixes
/// through the validated saved graph, and encodes the chosen bus once into a
/// preallocated byte vector. Queue-full errors mean the incoming packet was
/// dropped; capture callers must count/report them rather than retrying on an
/// audio callback.
pub struct MultiSourceMixBusPcmBlockProcessor {
    bus_id: String,
    source_formats: Vec<MultiSourcePcmFormat>,
    synchronizer: crate::multi_source_sync::MultiSourcePcmSynchronizer,
    workspace: MixGraphWorkspace,
    decoded: Vec<f32>,
    output: Vec<u8>,
    output_format: AudioIntentBusSampleFormat,
    output_channels: u8,
    max_frames: usize,
}

impl MultiSourceMixBusPcmBlockProcessor {
    /// Validate the saved graph and source format table, then allocate all
    /// capture, mixing, decoding, and output buffers.
    pub fn new(
        buses: &[AudioIntentMixBus],
        target_bus_id: &str,
        source_formats: &[MultiSourcePcmFormat],
        qpc_frequency: u64,
        max_frames: usize,
        queue_frames_per_source: usize,
        segments_per_source: usize,
    ) -> Result<Self, String> {
        let workspace = MixGraphWorkspace::new(buses, max_frames)?;
        if source_formats.len() != workspace.source_ids().len() {
            return Err("source format table does not match saved graph input Plumbs".to_owned());
        }
        let target_format = workspace
            .output_format(target_bus_id)
            .ok_or_else(|| "target mix bus does not exist in the saved graph".to_owned())?;
        let target_channels = target_format.channels;
        let output_format = target_format.sample_format;
        for (expected_id, format) in workspace.source_ids().iter().zip(source_formats) {
            if expected_id != &format.source_id {
                return Err(format!(
                    "source format table order/identity mismatch: expected {expected_id}, received {}",
                    format.source_id
                ));
            }
            if !(8_000..=192_000).contains(&format.sample_rate_hz)
                || !(1..=8).contains(&format.channels)
            {
                return Err(format!("source {} format is invalid", format.source_id));
            }
            if source_formats
                .first()
                .is_some_and(|first| first.channels != format.channels)
            {
                return Err(
                    "multi-source live bus requires one capture channel count; implicit channel conversion is unavailable"
                        .to_owned(),
                );
            }
        }
        let first = source_formats.first().ok_or_else(|| {
            "multi-source live bus requires at least one captured source".to_owned()
        })?;
        let source_rates = source_formats
            .iter()
            .map(|format| format.sample_rate_hz)
            .collect::<Vec<_>>();
        let synchronizer =
            crate::multi_source_sync::MultiSourcePcmSynchronizer::new_with_source_rates(
                &workspace.source_ids,
                target_format.sample_rate_hz,
                &source_rates,
                first.channels,
                qpc_frequency,
                max_frames,
                queue_frames_per_source,
                segments_per_source,
            )
            .map_err(|error| error.to_string())?;
        // Check rate/channel compatibility before accepting packets. This also
        // prevents render from consuming queued capture if the graph is invalid.
        workspace.validate_synchronizer_format(&synchronizer)?;
        let max_samples = max_frames
            .checked_mul(usize::from(first.channels))
            .ok_or_else(|| "multi-source decode buffer size overflowed".to_owned())?;
        let output_bytes = max_frames
            .checked_mul(usize::from(target_channels))
            .and_then(|samples| {
                samples.checked_mul(crate::pcm_convert::bytes_per_sample(output_format))
            })
            .ok_or_else(|| "multi-source bus output size overflowed".to_owned())?;
        if output_bytes > MAX_MIX_GRAPH_OUTPUT_BYTES {
            return Err(format!(
                "multi-source bus encoded output exceeds {MAX_MIX_GRAPH_OUTPUT_BYTES} bytes"
            ));
        }
        let decoded = Vec::with_capacity(max_samples);
        let output = Vec::with_capacity(output_bytes);
        Ok(Self {
            bus_id: target_bus_id.to_owned(),
            source_formats: source_formats.to_vec(),
            synchronizer,
            workspace,
            decoded,
            output,
            output_format,
            output_channels: target_channels,
            max_frames,
        })
    }

    /// Decode and queue one timestamped capture packet by stable source Plumb ID.
    /// `QueueFull` and `SegmentQueueFull` explicitly indicate that this packet
    /// was dropped; callers should increment overrun telemetry.
    pub fn queue_source_pcm(
        &mut self,
        source_id: &str,
        start_qpc: u64,
        sample_rate_hz: u32,
        channels: u8,
        sample_format: AudioIntentBusSampleFormat,
        input: &[u8],
    ) -> Result<(), crate::multi_source_sync::SyncError> {
        self.queue_source_pcm_inner(
            source_id,
            start_qpc,
            sample_rate_hz,
            channels,
            sample_format,
            input,
            None,
        )
    }

    /// Decode and queue one timestamped packet after caller-measured clock
    /// drift correction. Use this consistently for every packet from a source
    /// once that source enters the corrected path. `drift_ppm` is supplied by
    /// a source-specific estimator; zero is appropriate until its first
    /// complete observation window.
    // Keep the established packet/configuration API stable; parameters map directly to the audio clock model.
    #[allow(clippy::too_many_arguments)]
    pub fn queue_source_pcm_with_drift_ppm(
        &mut self,
        source_id: &str,
        start_qpc: u64,
        sample_rate_hz: u32,
        channels: u8,
        sample_format: AudioIntentBusSampleFormat,
        input: &[u8],
        drift_ppm: i32,
    ) -> Result<(), crate::multi_source_sync::SyncError> {
        self.queue_source_pcm_inner(
            source_id,
            start_qpc,
            sample_rate_hz,
            channels,
            sample_format,
            input,
            Some(drift_ppm),
        )
    }

    // Keep the established packet/configuration API stable; parameters map directly to the audio clock model.
    #[allow(clippy::too_many_arguments)]
    fn queue_source_pcm_inner(
        &mut self,
        source_id: &str,
        start_qpc: u64,
        sample_rate_hz: u32,
        channels: u8,
        sample_format: AudioIntentBusSampleFormat,
        input: &[u8],
        drift_ppm: Option<i32>,
    ) -> Result<(), crate::multi_source_sync::SyncError> {
        let source_index = self
            .source_formats
            .iter()
            .position(|format| format.source_id == source_id)
            .ok_or(crate::multi_source_sync::SyncError::InvalidSource)?;
        let expected = &self.source_formats[source_index];
        if sample_rate_hz != expected.sample_rate_hz
            || channels != expected.channels
            || sample_format != expected.sample_format
            || channels != self.synchronizer.channels()
        {
            return Err(crate::multi_source_sync::SyncError::FormatMismatch);
        }
        let bytes_per_sample = crate::pcm_convert::bytes_per_sample(sample_format);
        let frame_bytes = usize::from(channels)
            .checked_mul(bytes_per_sample)
            .ok_or(crate::multi_source_sync::SyncError::InvalidBlock)?;
        if input.is_empty()
            || !input.len().is_multiple_of(frame_bytes)
            || input.len() / frame_bytes > self.max_frames
        {
            return Err(crate::multi_source_sync::SyncError::InvalidBlock);
        }
        crate::pcm_convert::decode_pcm_into(input, sample_format, &mut self.decoded)
            .map_err(|_| crate::multi_source_sync::SyncError::InvalidBlock)?;
        match drift_ppm {
            Some(drift_ppm) => self.synchronizer.push_with_drift_ppm(
                source_index,
                start_qpc,
                sample_rate_hz,
                channels,
                &self.decoded,
                drift_ppm,
            ),
            None => self.synchronizer.push(
                source_index,
                start_qpc,
                sample_rate_hz,
                channels,
                &self.decoded,
            ),
        }
    }

    /// Render one fixed QPC window and encode the selected bus output.
    /// The returned storage is owned by this processor and is reused by the
    /// next call. Missing input frames are zero-filled and remain visible via
    /// [`Self::source_stats`].
    pub fn render_window(&mut self, start_qpc: u64, frames: usize) -> Result<&[u8], String> {
        let mut output = std::mem::take(&mut self.output);
        let result = self.render_window_into(start_qpc, frames, &mut output);
        self.output = output;
        result?;
        Ok(&self.output)
    }

    /// Render and encode into a caller-owned reusable buffer. A relay can use
    /// a bounded buffer pool and return each encoded block after WASAPI consumes
    /// it, avoiding one allocation per render window.
    pub fn render_window_into(
        &mut self,
        start_qpc: u64,
        frames: usize,
        output: &mut Vec<u8>,
    ) -> Result<(), String> {
        if frames == 0 || frames > self.max_frames {
            return Err(format!(
                "multi-source mix block exceeds configured frame limit {}",
                self.max_frames
            ));
        }
        self.workspace
            .render_synchronized(&mut self.synchronizer, start_qpc, frames)?;
        let samples = self
            .workspace
            .output_samples(&self.bus_id)
            .ok_or_else(|| "multi-source mix workspace did not produce target output".to_owned())?;
        if samples.len() != frames * usize::from(self.output_channels) {
            return Err("multi-source target output has an unexpected channel count".to_owned());
        }
        crate::pcm_convert::encode_pcm_into(samples, self.output_format, output)
    }

    pub fn source_stats(
        &self,
        source_id: &str,
    ) -> Option<crate::multi_source_sync::SourceSyncStats> {
        let index = self
            .source_formats
            .iter()
            .position(|format| format.source_id == source_id)?;
        self.synchronizer.source_stats(index)
    }

    pub fn target_bus_id(&self) -> &str {
        &self.bus_id
    }
}

/// Maximum frames accepted by one call (about 170 ms at 48 kHz).
pub const MAX_MIX_BLOCK_FRAMES: usize = 8192;
const MAX_CHANNELS: u8 = 8;
/// Maximum memory retained for all rendered bus blocks (8 MiB).
pub const MAX_MIX_GRAPH_OUTPUT_BYTES: usize = 8 * 1024 * 1024;

/// Interleaved Float32 PCM for one non-bus source in a mix graph.
#[derive(Clone, Copy, Debug)]
pub struct MixGraphSourcePcm<'a> {
    /// Stable Plumb ID referenced by a bus input.
    pub source_id: &'a str,
    pub sample_rate_hz: u32,
    pub channels: u8,
    pub samples: &'a [f32],
}

#[derive(Clone, Copy)]
struct SourcePcmBlock<'a> {
    source_id: &'a str,
    sample_rate_hz: u32,
    channels: u8,
    samples: &'a [f32],
}

/// Interleaved little-endian PCM for one non-bus source in a mix graph.
#[derive(Clone, Copy, Debug)]
pub struct MixGraphSourceBytes<'a> {
    /// Stable Plumb ID referenced by a bus input.
    pub source_id: &'a str,
    pub sample_rate_hz: u32,
    pub channels: u8,
    pub sample_format: AudioIntentBusSampleFormat,
    pub bytes: &'a [u8],
}

/// Decode supported source formats, render the graph internally as Float32,
/// then encode each bus once to its configured output sample format.
///
/// Bus dependencies stay Float32 for the duration of the graph, so an
/// intermediate PCM16/24 bus does not introduce an extra quantization step.
/// Input and output byte storage are each bounded to 8 MiB in addition to the
/// Float32 graph's existing 8 MiB output bound.
pub fn mix_graph_pcm_encoded(
    buses: &[AudioIntentMixBus],
    sources: &[MixGraphSourceBytes<'_>],
    frames: usize,
) -> Result<HashMap<String, Vec<u8>>, String> {
    if frames > MAX_MIX_BLOCK_FRAMES {
        return Err(format!(
            "mix graph block exceeds {MAX_MIX_BLOCK_FRAMES} frames"
        ));
    }
    if sources.len() > MAX_AUDIO_INTENT_PLUMBS {
        return Err(format!(
            "mix graph exceeds {MAX_AUDIO_INTENT_PLUMBS} PCM sources"
        ));
    }
    let mut source_bytes = 0usize;
    let mut decoded = Vec::with_capacity(sources.len());
    for source in sources {
        if !(1..=MAX_CHANNELS).contains(&source.channels) {
            return Err(format!(
                "source {} PCM channel count is invalid",
                source.source_id
            ));
        }
        let sample_count = frames
            .checked_mul(usize::from(source.channels))
            .ok_or_else(|| "mix graph source size overflowed".to_owned())?;
        let bytes_per_sample = match source.sample_format {
            AudioIntentBusSampleFormat::Pcm16 => 2usize,
            AudioIntentBusSampleFormat::Pcm24 => 3,
            AudioIntentBusSampleFormat::Pcm32 | AudioIntentBusSampleFormat::Float32 => 4,
        };
        let expected_bytes = sample_count
            .checked_mul(bytes_per_sample)
            .ok_or_else(|| "mix graph source size overflowed".to_owned())?;
        if source.bytes.len() != expected_bytes {
            return Err(format!(
                "source {} PCM byte length does not match its frame count",
                source.source_id
            ));
        }
        source_bytes = source_bytes
            .checked_add(source.bytes.len())
            .ok_or_else(|| "mix graph source size overflowed".to_owned())?;
        if source_bytes > MAX_MIX_GRAPH_OUTPUT_BYTES {
            return Err(format!(
                "mix graph PCM sources exceed {MAX_MIX_GRAPH_OUTPUT_BYTES} bytes"
            ));
        }
        decoded.push(crate::pcm_convert::decode_pcm(
            source.bytes,
            source.sample_format,
        )?);
    }

    let decoded_sources = sources
        .iter()
        .zip(&decoded)
        .map(|(source, samples)| MixGraphSourcePcm {
            source_id: source.source_id,
            sample_rate_hz: source.sample_rate_hz,
            channels: source.channels,
            samples,
        })
        .collect::<Vec<_>>();
    let float_buses = buses
        .iter()
        .map(|bus| {
            let mut bus = bus.clone();
            bus.output_format.sample_format = AudioIntentBusSampleFormat::Float32;
            bus
        })
        .collect::<Vec<_>>();
    let float_outputs = mix_graph_pcm(&float_buses, &decoded_sources, frames)?;
    let mut total_output_bytes = 0usize;
    let mut encoded = HashMap::with_capacity(buses.len());
    for bus in buses {
        let samples = float_outputs
            .get(&bus.id)
            .ok_or_else(|| format!("mix graph output is missing bus {}", bus.id))?;
        let bytes_per_sample = match bus.output_format.sample_format {
            AudioIntentBusSampleFormat::Pcm16 => 2usize,
            AudioIntentBusSampleFormat::Pcm24 => 3,
            AudioIntentBusSampleFormat::Pcm32 | AudioIntentBusSampleFormat::Float32 => 4,
        };
        let expected_bytes = samples
            .len()
            .checked_mul(bytes_per_sample)
            .ok_or_else(|| "mix graph encoded output size overflowed".to_owned())?;
        total_output_bytes = total_output_bytes
            .checked_add(expected_bytes)
            .ok_or_else(|| "mix graph encoded output size overflowed".to_owned())?;
        if total_output_bytes > MAX_MIX_GRAPH_OUTPUT_BYTES {
            return Err(format!(
                "mix graph encoded output exceeds {MAX_MIX_GRAPH_OUTPUT_BYTES} bytes"
            ));
        }
        let bytes = crate::pcm_convert::encode_pcm(samples, bus.output_format.sample_format)?;
        encoded.insert(bus.id.clone(), bytes);
    }
    Ok(encoded)
}

/// Render every configured bus block in dependency order.
///
/// Bus inputs whose `source_id` matches another bus ID consume that bus's
/// rendered block. All other references resolve through `sources`. Buses and
/// sources must use Float32 PCM and the requested frame count. Output includes
/// one interleaved block per bus, in a map keyed by stable bus ID. This is a
/// bounded block renderer, not a real-time scheduler or device route engine.
pub fn mix_graph_pcm(
    buses: &[AudioIntentMixBus],
    sources: &[MixGraphSourcePcm<'_>],
    frames: usize,
) -> Result<HashMap<String, Vec<f32>>, String> {
    if buses.len() > MAX_AUDIO_INTENT_MIX_BUSES {
        return Err(format!(
            "mix graph exceeds {MAX_AUDIO_INTENT_MIX_BUSES} buses"
        ));
    }
    if frames > MAX_MIX_BLOCK_FRAMES {
        return Err(format!(
            "mix graph block exceeds {MAX_MIX_BLOCK_FRAMES} frames"
        ));
    }

    let mut bus_indices = HashMap::with_capacity(buses.len());
    let mut bus_ids = HashSet::with_capacity(buses.len());
    for (index, bus) in buses.iter().enumerate() {
        validate_bus(bus)?;
        if bus.id.is_empty() || !bus_ids.insert(bus.id.as_str()) {
            return Err("mix graph contains an empty or duplicate bus ID".to_owned());
        }
        bus_indices.insert(bus.id.as_str(), index);
    }

    let mut source_map = HashMap::with_capacity(sources.len());
    for source in sources {
        if source.source_id.is_empty() || bus_ids.contains(source.source_id) {
            return Err("mix graph source ID is empty or collides with a bus ID".to_owned());
        }
        if source_map.insert(source.source_id, source).is_some() {
            return Err(format!("duplicate mix graph source {}", source.source_id));
        }
        if !(1..=MAX_CHANNELS).contains(&source.channels)
            || source.samples.len() != frames * usize::from(source.channels)
        {
            return Err(format!(
                "source {} PCM channel count or frame length is invalid",
                source.source_id
            ));
        }
        if source.samples.iter().any(|sample| !sample.is_finite()) {
            return Err(format!(
                "source {} contains a non-finite PCM sample",
                source.source_id
            ));
        }
    }

    let output_bytes = buses.iter().try_fold(0usize, |total, bus| {
        let samples = frames.checked_mul(usize::from(bus.output_format.channels))?;
        total.checked_add(samples.checked_mul(std::mem::size_of::<f32>())?)
    });
    let Some(output_bytes) = output_bytes else {
        return Err("mix graph output size overflowed".to_owned());
    };
    if output_bytes > MAX_MIX_GRAPH_OUTPUT_BYTES {
        return Err(format!(
            "mix graph output exceeds {MAX_MIX_GRAPH_OUTPUT_BYTES} bytes"
        ));
    }

    let mut visit = vec![0u8; buses.len()];
    let mut order = Vec::with_capacity(buses.len());
    for index in 0..buses.len() {
        visit_bus(index, buses, &bus_indices, &mut visit, &mut order)?;
    }

    let mut rendered = HashMap::<String, Vec<f32>>::with_capacity(buses.len());
    for index in order {
        let bus = &buses[index];
        let mut input_blocks = Vec::with_capacity(bus.inputs.len());
        for config in &bus.inputs {
            if let Some(&input_bus_index) = bus_indices.get(config.source_id.as_str()) {
                let input_bus = &buses[input_bus_index];
                let samples = rendered.get(config.source_id.as_str()).ok_or_else(|| {
                    format!(
                        "mix graph bus {} was not rendered before its consumer",
                        config.source_id
                    )
                })?;
                input_blocks.push(MixBusPcmInput {
                    input_id: &config.id,
                    sample_rate_hz: input_bus.output_format.sample_rate_hz,
                    channels: input_bus.output_format.channels,
                    samples,
                });
            } else {
                let source = source_map
                    .get(config.source_id.as_str())
                    .ok_or_else(|| format!("missing PCM source {}", config.source_id))?;
                input_blocks.push(MixBusPcmInput {
                    input_id: &config.id,
                    sample_rate_hz: source.sample_rate_hz,
                    channels: source.channels,
                    samples: source.samples,
                });
            }
        }
        let mut output = Vec::with_capacity(frames * usize::from(bus.output_format.channels));
        if bus.inputs.is_empty() {
            output.resize(frames * usize::from(bus.output_format.channels), 0.0);
        } else {
            mix_bus_pcm(bus, &input_blocks, &mut output)?;
        }
        rendered.insert(bus.id.clone(), output);
    }
    Ok(rendered)
}

fn visit_bus(
    index: usize,
    buses: &[AudioIntentMixBus],
    bus_indices: &HashMap<&str, usize>,
    visit: &mut [u8],
    order: &mut Vec<usize>,
) -> Result<(), String> {
    match visit[index] {
        2 => return Ok(()),
        1 => return Err("mix graph contains a cycle".to_owned()),
        _ => {}
    }
    visit[index] = 1;
    for input in &buses[index].inputs {
        if let Some(&dependency) = bus_indices.get(input.source_id.as_str()) {
            visit_bus(dependency, buses, bus_indices, visit, order)?;
        }
    }
    visit[index] = 2;
    order.push(index);
    Ok(())
}

#[derive(Clone, Copy, Debug)]
enum WorkspaceInput {
    Bus(usize),
    Source(usize),
}

struct WorkspaceBus {
    config: AudioIntentMixBus,
    declared_output_format: crate::routing_store::AudioIntentBusFormat,
    inputs: Vec<WorkspaceInput>,
}

/// Reusable single-threaded storage for repeated Float32 mix-graph blocks.
///
/// Construction validates and copies the graph, computes its dependency order,
/// and allocates Float32 storage for every bus up to `max_frames`. The original
/// saved format remains available through [`Self::output_format`] for final
/// encoding. `render` accepts source
/// blocks in the order returned by [`MixGraphWorkspace::source_ids`] and
/// reuses those output buffers. It does not schedule real-time callbacks, do
/// device I/O, or apply saved routes.
pub struct MixGraphWorkspace {
    buses: Vec<WorkspaceBus>,
    source_ids: Vec<String>,
    bus_positions: HashMap<String, usize>,
    outputs: Vec<Vec<f32>>,
    max_frames: usize,
    last_frames: usize,
    has_output: bool,
}

impl MixGraphWorkspace {
    /// Validate a graph and preallocate bounded Float32 output blocks.
    pub fn new(buses: &[AudioIntentMixBus], max_frames: usize) -> Result<Self, String> {
        if buses.len() > MAX_AUDIO_INTENT_MIX_BUSES {
            return Err(format!(
                "mix graph exceeds {MAX_AUDIO_INTENT_MIX_BUSES} buses"
            ));
        }
        if max_frames > MAX_MIX_BLOCK_FRAMES {
            return Err(format!(
                "mix graph workspace exceeds {MAX_MIX_BLOCK_FRAMES} frames"
            ));
        }

        let mut input_ids = Vec::with_capacity(buses.len());
        let mut bus_indices = HashMap::with_capacity(buses.len());
        let mut bus_ids = HashSet::with_capacity(buses.len());
        for (index, bus) in buses.iter().enumerate() {
            let mut float_config = bus.clone();
            float_config.output_format.sample_format = AudioIntentBusSampleFormat::Float32;
            validate_bus(&float_config)?;
            if bus.id.is_empty() || !bus_ids.insert(bus.id.as_str()) {
                return Err("mix graph contains an empty or duplicate bus ID".to_owned());
            }
            let mut local_input_ids = HashSet::with_capacity(bus.inputs.len());
            for input in &bus.inputs {
                if input.id.is_empty()
                    || input.source_id.is_empty()
                    || !local_input_ids.insert(input.id.as_str())
                {
                    return Err(format!(
                        "mix graph bus {} contains an empty source/input ID or duplicate input ID",
                        bus.id
                    ));
                }
                if !(-60_000..=12_000).contains(&input.gain_millidb)
                    || !(-1000..=1000).contains(&input.pan_milli)
                {
                    return Err(format!(
                        "mix graph bus {} has input controls outside saved bounds",
                        bus.id
                    ));
                }
            }
            bus_indices.insert(bus.id.as_str(), index);
        }

        let mut visit = vec![0u8; buses.len()];
        let mut order = Vec::with_capacity(buses.len());
        for index in 0..buses.len() {
            visit_bus(index, buses, &bus_indices, &mut visit, &mut order)?;
        }

        let mut source_indices = HashMap::<String, usize>::new();
        for &bus_index in &order {
            for input in &buses[bus_index].inputs {
                if !bus_indices.contains_key(input.source_id.as_str())
                    && !source_indices.contains_key(&input.source_id)
                {
                    let source_index = source_indices.len();
                    source_indices.insert(input.source_id.clone(), source_index);
                    input_ids.push(input.source_id.clone());
                    if input_ids.len() > MAX_AUDIO_INTENT_PLUMBS {
                        return Err(format!(
                            "mix graph exceeds {MAX_AUDIO_INTENT_PLUMBS} PCM sources"
                        ));
                    }
                }
            }
        }

        let mut bus_positions = HashMap::with_capacity(buses.len());
        for (position, &bus_index) in order.iter().enumerate() {
            bus_positions.insert(buses[bus_index].id.clone(), position);
        }

        let mut prepared: Vec<WorkspaceBus> = Vec::with_capacity(buses.len());
        let mut outputs = Vec::with_capacity(buses.len());
        let mut total_output_bytes = 0usize;
        for &bus_index in &order {
            let config = &buses[bus_index];
            let sample_count = max_frames
                .checked_mul(usize::from(config.output_format.channels))
                .ok_or_else(|| "mix graph workspace size overflowed".to_owned())?;
            total_output_bytes = total_output_bytes
                .checked_add(
                    sample_count
                        .checked_mul(std::mem::size_of::<f32>())
                        .ok_or_else(|| "mix graph workspace size overflowed".to_owned())?,
                )
                .ok_or_else(|| "mix graph workspace size overflowed".to_owned())?;
            if total_output_bytes > MAX_MIX_GRAPH_OUTPUT_BYTES {
                return Err(format!(
                    "mix graph workspace exceeds {MAX_MIX_GRAPH_OUTPUT_BYTES} bytes"
                ));
            }
            let mut bindings = Vec::with_capacity(config.inputs.len());
            for input in &config.inputs {
                if let Some(&position) = bus_positions.get(&input.source_id) {
                    if position >= prepared.len() {
                        return Err("mix graph dependency order is invalid".to_owned());
                    }
                    let source_bus = &prepared[position].config;
                    if source_bus.output_format.sample_rate_hz
                        != config.output_format.sample_rate_hz
                    {
                        return Err(format!(
                            "mix graph input {} sample rate does not match bus {}",
                            input.id, config.id
                        ));
                    }
                    match input.channel_routing.as_deref() {
                        Some(map)
                            if map.len() == usize::from(config.output_format.channels)
                                && map.iter().all(|channel| {
                                    *channel < source_bus.output_format.channels
                                }) => {}
                        Some(_) => {
                            return Err(format!(
                                "mix graph input {} channel routing is invalid",
                                input.id
                            ));
                        }
                        None if source_bus.output_format.channels
                            == config.output_format.channels => {}
                        None => {
                            return Err(format!(
                                "mix graph input {} needs explicit channel routing",
                                input.id
                            ));
                        }
                    }
                    bindings.push(WorkspaceInput::Bus(position));
                } else {
                    let source_position = *source_indices
                        .get(&input.source_id)
                        .ok_or_else(|| "mix graph source binding is missing".to_owned())?;
                    bindings.push(WorkspaceInput::Source(source_position));
                }
            }
            prepared.push(WorkspaceBus {
                config: {
                    let mut config = config.clone();
                    config.output_format.sample_format = AudioIntentBusSampleFormat::Float32;
                    config
                },
                declared_output_format: config.output_format.clone(),
                inputs: bindings,
            });
            outputs.push(vec![0.0; sample_count]);
        }

        Ok(Self {
            buses: prepared,
            source_ids: input_ids,
            bus_positions,
            outputs,
            max_frames,
            last_frames: 0,
            has_output: false,
        })
    }

    /// Required stable source IDs, in the order expected by [`Self::render`].
    pub fn source_ids(&self) -> &[String] {
        &self.source_ids
    }

    /// Render one bounded block into the preallocated output buffers.
    pub fn render(
        &mut self,
        sources: &[MixGraphSourcePcm<'_>],
        frames: usize,
    ) -> Result<(), String> {
        self.render_source_blocks(frames, sources.len(), |index| {
            let source = sources[index];
            SourcePcmBlock {
                source_id: source.source_id,
                sample_rate_hz: source.sample_rate_hz,
                channels: source.channels,
                samples: source.samples,
            }
        })
    }

    /// Align capture blocks on the configured QPC clock and feed them directly
    /// into this prepared graph without allocating a per-render source vector.
    pub fn render_synchronized(
        &mut self,
        synchronizer: &mut crate::multi_source_sync::MultiSourcePcmSynchronizer,
        start_qpc: u64,
        frames: usize,
    ) -> Result<(), String> {
        if synchronizer.source_ids() != self.source_ids() {
            return Err("synchronized source order does not match the prepared graph".to_owned());
        }
        if frames == 0 || frames > self.max_frames {
            return Err(format!(
                "synchronized mix block exceeds workspace frame limit {}",
                self.max_frames
            ));
        }
        self.validate_synchronizer_format(synchronizer)?;
        synchronizer
            .render(start_qpc, frames)
            .map_err(|error| error.to_string())?;
        let source_count = synchronizer.source_ids().len();
        let rate = synchronizer.sample_rate_hz();
        let channels = synchronizer.channels();
        let ids = synchronizer.source_ids();
        self.render_source_blocks(frames, source_count, |index| SourcePcmBlock {
            source_id: ids[index].as_str(),
            sample_rate_hz: rate,
            channels,
            samples: synchronizer
                .source_samples(index, frames)
                .expect("synchronizer rendered a bounded source block"),
        })
    }

    /// Check all graph inputs against the synchronizer's common capture format.
    /// This can be called at setup so invalid layouts never consume queued data.
    pub fn validate_synchronizer_format(
        &self,
        synchronizer: &crate::multi_source_sync::MultiSourcePcmSynchronizer,
    ) -> Result<(), String> {
        if synchronizer.source_ids() != self.source_ids() {
            return Err("synchronized source order does not match the prepared graph".to_owned());
        }
        for bus in &self.buses {
            for (input, binding) in bus.config.inputs.iter().zip(&bus.inputs) {
                if !matches!(binding, WorkspaceInput::Source(_)) {
                    continue;
                }
                if bus.config.output_format.sample_rate_hz != synchronizer.sample_rate_hz() {
                    return Err(format!(
                        "synchronized source sample rate does not match bus {}",
                        bus.config.id
                    ));
                }
                match input.channel_routing.as_deref() {
                    Some(map)
                        if map.len() == usize::from(bus.config.output_format.channels)
                            && map.iter().all(|channel| *channel < synchronizer.channels()) => {}
                    Some(_) => {
                        return Err(format!(
                            "synchronized source channel routing is invalid for input {}",
                            input.id
                        ));
                    }
                    None if synchronizer.channels() == bus.config.output_format.channels => {}
                    None => {
                        return Err(format!(
                            "synchronized source needs explicit channel routing for input {}",
                            input.id
                        ));
                    }
                }
            }
        }
        Ok(())
    }

    fn render_source_blocks<'source, F>(
        &mut self,
        frames: usize,
        source_count: usize,
        mut source_at: F,
    ) -> Result<(), String>
    where
        F: FnMut(usize) -> SourcePcmBlock<'source>,
    {
        self.has_output = false;
        if frames > self.max_frames {
            return Err(format!(
                "mix graph block exceeds workspace frame limit {}",
                self.max_frames
            ));
        }
        if source_count != self.source_ids.len() {
            return Err("PCM source count does not match the prepared graph".to_owned());
        }
        let mut total_source_bytes = 0usize;
        for (index, expected_id) in self.source_ids.iter().enumerate().take(source_count) {
            let source = source_at(index);
            if source.source_id != expected_id {
                return Err(format!(
                    "PCM source order mismatch: expected {}, received {}",
                    expected_id, source.source_id
                ));
            }
            if !(1..=MAX_CHANNELS).contains(&source.channels) {
                return Err(format!(
                    "source {} channel count is invalid",
                    source.source_id
                ));
            }
            let sample_count = frames
                .checked_mul(usize::from(source.channels))
                .ok_or_else(|| "mix graph source size overflowed".to_owned())?;
            if source.samples.len() != sample_count {
                return Err(format!(
                    "source {} PCM length does not match the requested frame count",
                    source.source_id
                ));
            }
            total_source_bytes = total_source_bytes
                .checked_add(
                    sample_count
                        .checked_mul(std::mem::size_of::<f32>())
                        .ok_or_else(|| "mix graph source size overflowed".to_owned())?,
                )
                .ok_or_else(|| "mix graph source size overflowed".to_owned())?;
            if total_source_bytes > MAX_MIX_GRAPH_OUTPUT_BYTES {
                return Err(format!(
                    "mix graph sources exceed {MAX_MIX_GRAPH_OUTPUT_BYTES} bytes"
                ));
            }
            if source.samples.iter().any(|sample| !sample.is_finite()) {
                return Err(format!(
                    "source {} contains a non-finite PCM sample",
                    source.source_id
                ));
            }
        }

        for position in 0..self.buses.len() {
            let (previous_outputs, current_and_future) = self.outputs.split_at_mut(position);
            let output = &mut current_and_future[0];
            let bus = &self.buses[position];
            let channels = usize::from(bus.config.output_format.channels);
            let sample_count = frames * channels;
            output[..sample_count].fill(0.0);
            for (input_config, binding) in bus.config.inputs.iter().zip(&bus.inputs) {
                let (sample_rate_hz, input_channels, input_samples) = match *binding {
                    WorkspaceInput::Bus(source_position) => {
                        let source_bus = &self.buses[source_position].config;
                        (
                            source_bus.output_format.sample_rate_hz,
                            source_bus.output_format.channels,
                            &previous_outputs[source_position]
                                [..sample_count_for(frames, source_bus.output_format.channels)],
                        )
                    }
                    WorkspaceInput::Source(source_position) => {
                        let source = source_at(source_position);
                        (source.sample_rate_hz, source.channels, source.samples)
                    }
                };
                if sample_rate_hz != bus.config.output_format.sample_rate_hz {
                    return Err(format!(
                        "input {} sample rate does not match bus {}",
                        input_config.id, bus.config.id
                    ));
                }
                validate_workspace_input(
                    &bus.config,
                    input_config,
                    input_channels,
                    input_samples,
                    frames,
                )?;
                let any_solo = bus
                    .config
                    .inputs
                    .iter()
                    .any(|input| input.solo && !input.muted);
                if input_config.muted || (any_solo && !input_config.solo) {
                    continue;
                }
                let mapping = input_config.channel_routing.as_deref();
                let pan = pan_gains(input_config.pan_milli, bus.config.output_format.channels);
                let gain = millidb_to_gain(input_config.gain_millidb);
                let left_gain = pan[0] * gain;
                let right_gain = pan[1] * gain;
                let phase = if input_config.phase_invert { -1.0 } else { 1.0 };
                for frame in 0..frames {
                    for out_channel in 0..channels {
                        let source_channel =
                            mapping.map_or(out_channel, |map| usize::from(map[out_channel]));
                        let source_index = frame * usize::from(input_channels) + source_channel;
                        let output_index = frame * channels + out_channel;
                        let channel_gain = if out_channel < 2 {
                            left_or_right_gain(out_channel, left_gain, right_gain)
                        } else {
                            left_gain
                        };
                        output[output_index] += input_samples[source_index] * channel_gain * phase;
                    }
                }
            }
            let master_gain = if bus.config.master_muted {
                0.0
            } else {
                millidb_to_gain(bus.config.master_gain_millidb)
            };
            for sample in &mut output[..sample_count] {
                *sample *= master_gain;
                if !sample.is_finite() {
                    return Err(format!(
                        "mixed PCM output for bus {} contains a non-finite sample",
                        bus.config.id
                    ));
                }
            }
        }
        self.last_frames = frames;
        self.has_output = true;
        Ok(())
    }

    /// Retrieve the last rendered block for a stable bus ID.
    pub fn output_samples(&self, bus_id: &str) -> Option<&[f32]> {
        if !self.has_output {
            return None;
        }
        let position = *self.bus_positions.get(bus_id)?;
        let channels = usize::from(self.buses[position].config.output_format.channels);
        Some(&self.outputs[position][..self.last_frames * channels])
    }

    /// Original saved format for the named bus's Float32 workspace output.
    /// The caller can use it to encode the returned samples at the final edge.
    pub fn output_format(
        &self,
        bus_id: &str,
    ) -> Option<&crate::routing_store::AudioIntentBusFormat> {
        let position = *self.bus_positions.get(bus_id)?;
        Some(&self.buses[position].declared_output_format)
    }

    /// Stable IDs in dependency order for the last rendered graph.
    pub fn bus_ids_in_render_order(&self) -> impl Iterator<Item = &str> {
        self.buses.iter().map(|bus| bus.config.id.as_str())
    }
}

fn sample_count_for(frames: usize, channels: u8) -> usize {
    frames * usize::from(channels)
}

fn left_or_right_gain(channel: usize, left: f32, right: f32) -> f32 {
    if channel == 0 {
        left
    } else {
        right
    }
}

fn validate_workspace_input(
    bus: &AudioIntentMixBus,
    config: &AudioIntentMixBusInput,
    channels: u8,
    samples: &[f32],
    frames: usize,
) -> Result<(), String> {
    if !(1..=MAX_CHANNELS).contains(&channels) {
        return Err(format!("input {} channel count is invalid", config.id));
    }
    if samples.len() != sample_count_for(frames, channels) {
        return Err(format!("input {} PCM frame count is invalid", config.id));
    }
    match config.channel_routing.as_deref() {
        Some(map)
            if map.len() == usize::from(bus.output_format.channels)
                && map.iter().all(|channel| *channel < channels) => {}
        Some(_) => return Err(format!("input {} channel routing is invalid", config.id)),
        None if channels == bus.output_format.channels => {}
        None => {
            return Err(format!(
                "input {} needs explicit channel routing",
                config.id
            ));
        }
    }
    Ok(())
}

/// Interleaved normalized float PCM supplied for one saved bus input.
#[derive(Clone, Copy, Debug)]
pub struct MixBusPcmInput<'a> {
    /// Stable ID of the input row in the saved bus configuration.
    pub input_id: &'a str,
    pub sample_rate_hz: u32,
    pub channels: u8,
    /// Interleaved samples. Values outside `[-1, 1]` are allowed as float
    /// headroom; NaN and infinities are rejected.
    pub samples: &'a [f32],
}

/// Mix one bounded PCM block according to a persisted mix-bus configuration.
///
/// Input samples must already use the bus sample rate. When an input has no
/// explicit channel routing, its channel count must equal the bus channel
/// count. Explicit routing selects one source channel for each output channel;
/// it never implicitly downmixes. Pan is a linear balance control applied to
/// the first two output channels (positive pan attenuates left, negative pan
/// attenuates right). Remaining channels are unaffected. The output is float
/// PCM and is not clipped, preserving headroom for a later output stage.
pub fn mix_bus_pcm(
    bus: &AudioIntentMixBus,
    inputs: &[MixBusPcmInput<'_>],
    output: &mut Vec<f32>,
) -> Result<(), String> {
    validate_bus(bus)?;
    if inputs.len() != bus.inputs.len() {
        return Err("PCM input count must match the saved bus inputs".to_owned());
    }

    let channels = bus.output_format.channels;
    let mut frame_count = None;
    let mut ordered = Vec::with_capacity(inputs.len());
    for config in &bus.inputs {
        let mut matching = inputs.iter().filter(|input| input.input_id == config.id);
        let input = matching
            .next()
            .ok_or_else(|| format!("missing PCM for bus input {}", config.id))?;
        if matching.next().is_some() {
            return Err(format!("duplicate PCM for bus input {}", config.id));
        }
        validate_input(bus, config, input)?;
        let frames = input.samples.len() / usize::from(input.channels);
        if frame_count
            .replace(frames)
            .is_some_and(|previous| previous != frames)
        {
            return Err("all PCM inputs must have the same frame count".to_owned());
        }
        ordered.push((config, input));
    }

    let frames = frame_count.unwrap_or(0);
    if frames > MAX_MIX_BLOCK_FRAMES {
        return Err(format!("PCM block exceeds {MAX_MIX_BLOCK_FRAMES} frames"));
    }
    let sample_count = frames
        .checked_mul(usize::from(channels))
        .ok_or_else(|| "mixed PCM sample count overflowed".to_owned())?;
    output.clear();
    output.resize(sample_count, 0.0);

    let any_solo = bus.inputs.iter().any(|input| input.solo && !input.muted);
    for (config, input) in ordered {
        if config.muted || (any_solo && !config.solo) {
            continue;
        }
        let mapping = config.channel_routing.as_deref();
        let gain = pan_gains(config.pan_milli, channels);
        let gain = [
            gain[0] * millidb_to_gain(config.gain_millidb),
            gain[1] * millidb_to_gain(config.gain_millidb),
        ];
        let phase = if config.phase_invert { -1.0 } else { 1.0 };
        for frame in 0..frames {
            for out_channel in 0..channels {
                let source_channel =
                    mapping.map_or(out_channel, |map| map[usize::from(out_channel)]);
                let source_index =
                    frame * usize::from(input.channels) + usize::from(source_channel);
                let output_index = frame * usize::from(channels) + usize::from(out_channel);
                let channel_gain = if out_channel < 2 {
                    gain[usize::from(out_channel)]
                } else {
                    gain[0]
                };
                output[output_index] += input.samples[source_index] * channel_gain * phase;
            }
        }
    }

    let master_gain = if bus.master_muted {
        0.0
    } else {
        millidb_to_gain(bus.master_gain_millidb)
    };
    for sample in output.iter_mut() {
        *sample *= master_gain;
    }
    if output.iter().any(|sample| !sample.is_finite()) {
        output.clear();
        return Err("mixed PCM output contains a non-finite sample".to_owned());
    }
    Ok(())
}

fn validate_bus(bus: &AudioIntentMixBus) -> Result<(), String> {
    let format = &bus.output_format;
    if !(8_000..=192_000).contains(&format.sample_rate_hz)
        || !(1..=MAX_CHANNELS).contains(&format.channels)
    {
        return Err("mix-bus PCM format is outside the supported bounds".to_owned());
    }
    if !(-60_000..=12_000).contains(&bus.master_gain_millidb) {
        return Err("mix-bus master gain is outside the saved bounds".to_owned());
    }
    if format.sample_format != crate::routing_store::AudioIntentBusSampleFormat::Float32 {
        return Err("float PCM mixer requires a Float32 bus output format".to_owned());
    }
    if bus.inputs.len() > MAX_AUDIO_INTENT_BUS_INPUTS {
        return Err("mix-bus input count exceeds the saved bounds".to_owned());
    }
    Ok(())
}

fn validate_input(
    bus: &AudioIntentMixBus,
    config: &AudioIntentMixBusInput,
    input: &MixBusPcmInput<'_>,
) -> Result<(), String> {
    if input.sample_rate_hz != bus.output_format.sample_rate_hz {
        return Err(format!(
            "input {} sample rate does not match the bus",
            config.id
        ));
    }
    if !(1..=MAX_CHANNELS).contains(&input.channels) {
        return Err(format!(
            "input {} channel count is outside 1..=8",
            config.id
        ));
    }
    if !(-60_000..=12_000).contains(&config.gain_millidb)
        || !(-1000..=1000).contains(&config.pan_milli)
    {
        return Err(format!(
            "input {} gain or pan is outside saved bounds",
            config.id
        ));
    }
    if !input
        .samples
        .len()
        .is_multiple_of(usize::from(input.channels))
    {
        return Err(format!("input {} has a partial PCM frame", config.id));
    }
    if input.samples.len() / usize::from(input.channels) > MAX_MIX_BLOCK_FRAMES {
        return Err(format!("input {} exceeds the block frame bound", config.id));
    }
    if input.samples.iter().any(|sample| !sample.is_finite()) {
        return Err(format!(
            "input {} contains a non-finite PCM sample",
            config.id
        ));
    }
    match config.channel_routing.as_deref() {
        Some(map)
            if map.len() == usize::from(bus.output_format.channels)
                && map.iter().all(|channel| *channel < input.channels) => {}
        Some(_) => return Err(format!("input {} channel routing is invalid", config.id)),
        None if input.channels == bus.output_format.channels => {}
        None => {
            return Err(format!(
                "input {} needs explicit channel routing",
                config.id
            ));
        }
    }
    Ok(())
}

fn millidb_to_gain(millidb: i32) -> f32 {
    10.0_f32.powf(millidb as f32 / 20_000.0)
}

fn pan_gains(pan_milli: i16, channels: u8) -> [f32; 2] {
    if channels < 2 {
        return [1.0, 1.0];
    }
    let pan = f32::from(pan_milli) / 1000.0;
    [1.0 - pan.max(0.0), 1.0 + pan.min(0.0)]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::routing_store::{
        AudioIntentBusFormat, AudioIntentBusSampleFormat, AudioIntentMixBusInput,
    };

    fn bus(inputs: Vec<AudioIntentMixBusInput>) -> AudioIntentMixBus {
        AudioIntentMixBus {
            id: "bus".to_owned(),
            output_format: AudioIntentBusFormat {
                sample_rate_hz: 48_000,
                channels: 2,
                sample_format: AudioIntentBusSampleFormat::Float32,
            },
            master_gain_millidb: 0,
            master_muted: false,
            inputs,
        }
    }

    fn input<'a>(id: &'a str, samples: &'a [f32]) -> MixBusPcmInput<'a> {
        MixBusPcmInput {
            input_id: id,
            sample_rate_hz: 48_000,
            channels: 2,
            samples,
        }
    }

    fn config(id: &str) -> AudioIntentMixBusInput {
        AudioIntentMixBusInput {
            id: id.to_owned(),
            source_id: format!("source-{id}"),
            gain_millidb: 0,
            pan_milli: 0,
            muted: false,
            solo: false,
            phase_invert: false,
            channel_routing: None,
        }
    }

    fn graph_bus(id: &str, source_id: &str) -> AudioIntentMixBus {
        let mut bus = bus(vec![config("input")]);
        bus.id = id.to_owned();
        bus.inputs[0].source_id = source_id.to_owned();
        bus
    }

    fn graph_source<'a>(id: &'a str, samples: &'a [f32]) -> MixGraphSourcePcm<'a> {
        MixGraphSourcePcm {
            source_id: id,
            sample_rate_hz: 48_000,
            channels: 2,
            samples,
        }
    }

    #[test]
    fn live_pcm_processor_applies_saved_bus_controls_and_reuses_buffers() {
        let mut bus = graph_bus("bus", "app:stable");
        bus.output_format.sample_format = AudioIntentBusSampleFormat::Pcm16;
        bus.inputs[0].gain_millidb = -6_000;
        let mut processor = MixBusPcmBlockProcessor::new(
            &bus,
            "app:stable",
            48_000,
            2,
            AudioIntentBusSampleFormat::Pcm16,
        )
        .unwrap();
        let input = crate::pcm_convert::encode_pcm(&[0.5, -0.5], AudioIntentBusSampleFormat::Pcm16)
            .unwrap();
        let mut output = Vec::new();
        processor.process_pcm(&input, 1, &mut output).unwrap();
        let capacity = output.capacity();
        let decoded =
            crate::pcm_convert::decode_pcm(&output, AudioIntentBusSampleFormat::Pcm16).unwrap();
        assert!(decoded[0] < 0.5 && decoded[0] > 0.2);
        processor.process_pcm(&input, 1, &mut output).unwrap();
        assert_eq!(output.capacity(), capacity);
    }

    #[test]
    fn multi_source_processor_aligns_mixed_encodings_and_encodes_target_bus() {
        let mut bus = bus(vec![config("a"), config("b")]);
        bus.inputs[0].source_id = "app:a".to_owned();
        bus.inputs[1].source_id = "app:b".to_owned();
        bus.output_format.sample_format = AudioIntentBusSampleFormat::Pcm24;
        let formats = vec![
            MultiSourcePcmFormat {
                source_id: "app:a".to_owned(),
                sample_rate_hz: 48_000,
                channels: 2,
                sample_format: AudioIntentBusSampleFormat::Pcm16,
            },
            MultiSourcePcmFormat {
                source_id: "app:b".to_owned(),
                sample_rate_hz: 44_100,
                channels: 2,
                sample_format: AudioIntentBusSampleFormat::Float32,
            },
        ];
        let mut processor =
            MultiSourceMixBusPcmBlockProcessor::new(&[bus], "bus", &formats, 48_000, 4, 8, 8)
                .unwrap();
        let first =
            crate::pcm_convert::encode_pcm(&[0.25; 8], AudioIntentBusSampleFormat::Pcm16).unwrap();
        let second =
            crate::pcm_convert::encode_pcm(&[0.5; 4], AudioIntentBusSampleFormat::Float32).unwrap();
        processor
            .queue_source_pcm(
                "app:a",
                0,
                48_000,
                2,
                AudioIntentBusSampleFormat::Pcm16,
                &first,
            )
            .unwrap();
        processor
            .queue_source_pcm(
                "app:b",
                2,
                44_100,
                2,
                AudioIntentBusSampleFormat::Float32,
                &second,
            )
            .unwrap();

        let output = processor.render_window(0, 4).unwrap();
        assert_eq!(output.len(), 4 * 2 * 3);
        let decoded =
            crate::pcm_convert::decode_pcm(output, AudioIntentBusSampleFormat::Pcm24).unwrap();
        assert_eq!(&decoded[..4], &[0.25, 0.25, 0.25, 0.25]);
        assert!(decoded[4..]
            .iter()
            .all(|sample| (*sample - 0.75).abs() < 0.000_001));
        assert_eq!(processor.source_stats("app:b").unwrap().underrun_frames, 2);
    }

    #[test]
    fn multi_source_processor_queues_qpc_corrected_encoded_packets() {
        let mut bus = bus(vec![config("a")]);
        bus.inputs[0].source_id = "app:a".to_owned();
        let formats = vec![MultiSourcePcmFormat {
            source_id: "app:a".to_owned(),
            sample_rate_hz: 48_000,
            channels: 2,
            sample_format: AudioIntentBusSampleFormat::Pcm16,
        }];
        let mut processor = MultiSourceMixBusPcmBlockProcessor::new(
            &[bus],
            "bus",
            &formats,
            10_000_000,
            512,
            1024,
            8,
        )
        .unwrap();
        let packet =
            crate::pcm_convert::encode_pcm(&[0.25; 500 * 2], AudioIntentBusSampleFormat::Pcm16)
                .unwrap();
        processor
            .queue_source_pcm_with_drift_ppm(
                "app:a",
                0,
                48_000,
                2,
                AudioIntentBusSampleFormat::Pcm16,
                &packet,
                2_000,
            )
            .unwrap();
        // The next packet begins 499 nominal frames later for this +2,000 ppm
        // source. QPC remains the packet-placement clock; correction changes
        // only the packet's sample count.
        processor
            .queue_source_pcm_with_drift_ppm(
                "app:a",
                103_959,
                48_000,
                2,
                AudioIntentBusSampleFormat::Pcm16,
                &packet,
                2_000,
            )
            .unwrap();
        processor.render_window(0, 499).unwrap();
        assert_eq!(processor.source_stats("app:a").unwrap().queued_frames, 499);
        processor.render_window(103_959, 499).unwrap();
        assert_eq!(processor.source_stats("app:a").unwrap().underrun_frames, 0);
    }

    #[test]
    fn multi_source_processor_reports_format_and_overload_drop_outcomes() {
        let mut bus = bus(vec![config("a")]);
        bus.inputs[0].source_id = "app:a".to_owned();
        let formats = vec![MultiSourcePcmFormat {
            source_id: "app:a".to_owned(),
            sample_rate_hz: 48_000,
            channels: 2,
            sample_format: AudioIntentBusSampleFormat::Pcm16,
        }];
        let mut processor =
            MultiSourceMixBusPcmBlockProcessor::new(&[bus], "bus", &formats, 48_000, 4, 4, 4)
                .unwrap();
        let full =
            crate::pcm_convert::encode_pcm(&[0.25; 8], AudioIntentBusSampleFormat::Pcm16).unwrap();
        processor
            .queue_source_pcm(
                "app:a",
                0,
                48_000,
                2,
                AudioIntentBusSampleFormat::Pcm16,
                &full,
            )
            .unwrap();
        assert_eq!(
            processor.queue_source_pcm(
                "app:a",
                4,
                48_000,
                2,
                AudioIntentBusSampleFormat::Pcm16,
                &full[..4]
            ),
            Err(crate::multi_source_sync::SyncError::QueueFull)
        );
        assert_eq!(
            processor.queue_source_pcm(
                "app:a",
                4,
                44_100,
                2,
                AudioIntentBusSampleFormat::Pcm16,
                &full[..4]
            ),
            Err(crate::multi_source_sync::SyncError::FormatMismatch)
        );
        assert_eq!(
            processor.queue_source_pcm(
                "app:unknown",
                4,
                48_000,
                2,
                AudioIntentBusSampleFormat::Pcm16,
                &full[..4]
            ),
            Err(crate::multi_source_sync::SyncError::InvalidSource)
        );
    }

    #[test]
    fn live_pcm_processor_rejects_multiple_sources_and_format_mismatch() {
        let bus = graph_bus("bus", "app:stable");
        assert!(MixBusPcmBlockProcessor::new(
            &bus,
            "app:stable",
            44_100,
            2,
            AudioIntentBusSampleFormat::Float32
        )
        .err()
        .unwrap()
        .contains("exactly match"));
        assert!(MixBusPcmBlockProcessor::new(
            &bus,
            "app:stable",
            48_000,
            1,
            AudioIntentBusSampleFormat::Float32
        )
        .err()
        .unwrap()
        .contains("exactly match"));
        let mut multiple = bus.clone();
        multiple.inputs.push(config("another"));
        assert!(MixBusPcmBlockProcessor::new(
            &multiple,
            "app:stable",
            48_000,
            2,
            AudioIntentBusSampleFormat::Float32
        )
        .err()
        .unwrap()
        .contains("exactly one"));
    }

    #[test]
    fn encoded_graph_decodes_sources_and_encodes_only_final_bus_outputs() {
        let source = crate::pcm_convert::encode_pcm(
            &[0.123_456_7, -0.345_678_9],
            AudioIntentBusSampleFormat::Float32,
        )
        .unwrap();
        let mut outer = graph_bus("outer", "inner");
        outer.output_format.sample_format = AudioIntentBusSampleFormat::Pcm32;
        let mut inner = graph_bus("inner", "microphone");
        inner.output_format.sample_format = AudioIntentBusSampleFormat::Pcm16;
        let result = mix_graph_pcm_encoded(
            &[outer, inner],
            &[MixGraphSourceBytes {
                source_id: "microphone",
                sample_rate_hz: 48_000,
                channels: 2,
                sample_format: AudioIntentBusSampleFormat::Float32,
                bytes: &source,
            }],
            1,
        )
        .unwrap();

        let inner_decoded =
            crate::pcm_convert::decode_pcm(&result["inner"], AudioIntentBusSampleFormat::Pcm16)
                .unwrap();
        assert!((inner_decoded[0] - 0.123_456_7).abs() > 0.000_001);
        let outer_decoded =
            crate::pcm_convert::decode_pcm(&result["outer"], AudioIntentBusSampleFormat::Pcm32)
                .unwrap();
        assert!((outer_decoded[0] - 0.123_456_7).abs() < 1e-7);
        assert!((outer_decoded[1] + 0.345_678_9).abs() < 1e-7);
    }

    #[test]
    fn encoded_graph_accepts_each_supported_pcm_format() {
        let samples = [0.25, -0.5];
        for format in [
            AudioIntentBusSampleFormat::Float32,
            AudioIntentBusSampleFormat::Pcm16,
            AudioIntentBusSampleFormat::Pcm24,
            AudioIntentBusSampleFormat::Pcm32,
        ] {
            let source_bytes = crate::pcm_convert::encode_pcm(&samples, format).unwrap();
            let mut bus = graph_bus("bus", "source");
            bus.output_format.sample_format = format;
            let result = mix_graph_pcm_encoded(
                &[bus],
                &[MixGraphSourceBytes {
                    source_id: "source",
                    sample_rate_hz: 48_000,
                    channels: 2,
                    sample_format: format,
                    bytes: &source_bytes,
                }],
                1,
            )
            .unwrap();
            let decoded = crate::pcm_convert::decode_pcm(&result["bus"], format).unwrap();
            assert!((decoded[0] - 0.25).abs() < 0.000_04);
            assert!((decoded[1] + 0.5).abs() < 0.000_04);
        }
    }

    #[test]
    fn encoded_graph_rejects_bad_source_format_rate_and_byte_bounds() {
        let bus = graph_bus("bus", "source");
        let valid =
            crate::pcm_convert::encode_pcm(&[0.25, -0.5], AudioIntentBusSampleFormat::Pcm16)
                .unwrap();
        fn source(bytes: &[u8], rate: u32) -> MixGraphSourceBytes<'_> {
            MixGraphSourceBytes {
                source_id: "source",
                sample_rate_hz: rate,
                channels: 2,
                sample_format: AudioIntentBusSampleFormat::Pcm16,
                bytes,
            }
        }
        assert!(
            mix_graph_pcm_encoded(std::slice::from_ref(&bus), &[source(&valid, 48_000)], 2)
                .unwrap_err()
                .contains("frame count")
        );
        assert!(
            mix_graph_pcm_encoded(std::slice::from_ref(&bus), &[source(&valid, 44_100)], 1)
                .unwrap_err()
                .contains("sample rate")
        );
        assert!(mix_graph_pcm_encoded(
            std::slice::from_ref(&bus),
            &[source(&valid[..3], 48_000)],
            1,
        )
        .unwrap_err()
        .contains("frame count"));

        let oversized_data = vec![vec![0; MAX_MIX_BLOCK_FRAMES * 8 * 4]; 33];
        let oversized_sources = oversized_data
            .iter()
            .enumerate()
            .map(|(index, bytes)| MixGraphSourceBytes {
                source_id: if index == 0 { "source" } else { "extra" },
                sample_rate_hz: 48_000,
                channels: 8,
                sample_format: AudioIntentBusSampleFormat::Pcm32,
                bytes,
            })
            .collect::<Vec<_>>();
        assert!(
            mix_graph_pcm_encoded(&[bus], &oversized_sources, MAX_MIX_BLOCK_FRAMES)
                .unwrap_err()
                .contains("sources exceed")
        );
    }

    #[test]
    fn renders_bus_dependencies_in_topological_order() {
        let mut output_bus = graph_bus("output", "inner");
        output_bus.inputs[0].gain_millidb = -6_000;
        let input_bus = graph_bus("inner", "microphone");
        let blocks = mix_graph_pcm(
            &[output_bus, input_bus],
            &[graph_source("microphone", &[0.5, 0.25])],
            1,
        )
        .unwrap();
        assert_eq!(blocks["inner"], vec![0.5, 0.25]);
        assert!((blocks["output"][0] - 0.251).abs() < 0.002);
        assert!((blocks["output"][1] - 0.125).abs() < 0.002);
    }

    #[test]
    fn synchronized_capture_blocks_feed_prepared_graph_output() {
        let mut bus = bus(vec![config("a"), config("b")]);
        bus.inputs[0].source_id = "app:a".to_owned();
        bus.inputs[1].source_id = "app:b".to_owned();
        let mut workspace = MixGraphWorkspace::new(&[bus], 4).unwrap();
        let ids = vec!["app:a".to_owned(), "app:b".to_owned()];
        let mut synchronizer =
            crate::MultiSourcePcmSynchronizer::new(&ids, 48_000, 2, 48_000, 4, 8, 4).unwrap();
        synchronizer
            .push(0, 0, 48_000, 2, &[1.0, 1.0, 2.0, 2.0, 3.0, 3.0, 4.0, 4.0])
            .unwrap();
        synchronizer
            .push(1, 2, 48_000, 2, &[10.0, 10.0, 20.0, 20.0])
            .unwrap();

        workspace
            .render_synchronized(&mut synchronizer, 0, 4)
            .unwrap();
        assert_eq!(
            workspace.output_samples("bus").unwrap(),
            &[1.0, 1.0, 2.0, 2.0, 13.0, 13.0, 24.0, 24.0]
        );
        assert_eq!(synchronizer.source_stats(1).unwrap().underrun_frames, 2);
    }

    #[test]
    fn rejects_missing_sources_duplicate_ids_and_cycles() {
        let bus = graph_bus("bus", "missing");
        assert!(mix_graph_pcm(std::slice::from_ref(&bus), &[], 1)
            .unwrap_err()
            .contains("missing PCM source"));
        assert!(mix_graph_pcm(&[bus.clone(), bus], &[], 1)
            .unwrap_err()
            .contains("duplicate bus ID"));
        let cycle = [graph_bus("a", "b"), graph_bus("b", "a")];
        assert!(mix_graph_pcm(&cycle, &[], 1).unwrap_err().contains("cycle"));
    }

    #[test]
    fn enforces_graph_frame_and_output_memory_bounds() {
        let bus = graph_bus("bus", "source");
        let source_samples = vec![0.0; (MAX_MIX_BLOCK_FRAMES + 1) * 2];
        assert!(mix_graph_pcm(
            std::slice::from_ref(&bus),
            &[graph_source("source", &source_samples)],
            MAX_MIX_BLOCK_FRAMES + 1,
        )
        .unwrap_err()
        .contains("block exceeds"));

        let mut large_bus = graph_bus("large", "source");
        large_bus.output_format.channels = 8;
        large_bus.inputs[0].channel_routing = Some(vec![0; 8]);
        let max_frames = MAX_MIX_BLOCK_FRAMES;
        let source_samples = vec![0.0; max_frames * 8];
        let buses = (0..MAX_AUDIO_INTENT_MIX_BUSES)
            .map(|index| {
                let mut bus = large_bus.clone();
                bus.id = format!("large-{index}");
                bus
            })
            .collect::<Vec<_>>();
        assert!(mix_graph_pcm(
            &buses,
            &[MixGraphSourcePcm {
                source_id: "source",
                sample_rate_hz: 48_000,
                channels: 8,
                samples: &source_samples,
            }],
            max_frames,
        )
        .unwrap_err()
        .contains("output exceeds"));
    }

    #[test]
    fn workspace_reuses_preallocated_buffers_across_blocks() {
        let mut output_bus = graph_bus("output", "inner");
        output_bus.output_format.sample_format = AudioIntentBusSampleFormat::Pcm24;
        let input_bus = graph_bus("inner", "microphone");
        let mut workspace = MixGraphWorkspace::new(&[output_bus, input_bus], 2).unwrap();
        assert_eq!(workspace.source_ids(), &["microphone".to_owned()]);
        assert_eq!(
            workspace.bus_ids_in_render_order().collect::<Vec<_>>(),
            vec!["inner", "output"]
        );
        let capacities = workspace
            .outputs
            .iter()
            .map(Vec::capacity)
            .collect::<Vec<_>>();

        workspace
            .render(&[graph_source("microphone", &[0.5, 0.25, -0.5, -0.25])], 2)
            .unwrap();
        assert_eq!(
            workspace.output_samples("inner").unwrap(),
            &[0.5, 0.25, -0.5, -0.25]
        );
        assert_eq!(
            workspace.output_samples("output").unwrap(),
            &[0.5, 0.25, -0.5, -0.25]
        );
        assert_eq!(
            workspace.output_format("output").unwrap().sample_format,
            AudioIntentBusSampleFormat::Pcm24
        );

        workspace
            .render(&[graph_source("microphone", &[0.125, 0.25, 0.375, 0.5])], 2)
            .unwrap();
        assert_eq!(
            workspace.output_samples("output").unwrap(),
            &[0.125, 0.25, 0.375, 0.5]
        );
        assert_eq!(
            workspace
                .outputs
                .iter()
                .map(Vec::capacity)
                .collect::<Vec<_>>(),
            capacities
        );
    }

    #[test]
    fn workspace_rejects_oversized_and_incompatible_graph_blocks() {
        let bus = graph_bus("bus", "source");
        assert!(
            MixGraphWorkspace::new(std::slice::from_ref(&bus), MAX_MIX_BLOCK_FRAMES + 1)
                .err()
                .unwrap()
                .contains("workspace exceeds")
        );
        let cycle = [graph_bus("a", "b"), graph_bus("b", "a")];
        assert!(MixGraphWorkspace::new(&cycle, 1)
            .err()
            .unwrap()
            .contains("cycle"));
        let mut outer = graph_bus("outer", "inner");
        let mut inner = graph_bus("inner", "source");
        inner.output_format.sample_rate_hz = 44_100;
        assert!(MixGraphWorkspace::new(&[outer.clone(), inner], 1)
            .err()
            .unwrap()
            .contains("sample rate"));
        outer.inputs[0].source_id.clear();
        assert!(MixGraphWorkspace::new(&[outer], 1)
            .err()
            .unwrap()
            .contains("empty source/input"));

        let mut workspace = MixGraphWorkspace::new(&[bus], 1).unwrap();
        assert!(workspace
            .render(&[graph_source("unexpected", &[0.1, 0.2])], 1)
            .unwrap_err()
            .contains("source order mismatch"));
        assert!(workspace.output_samples("bus").is_none());
        assert!(workspace
            .render(&[graph_source("source", &[0.1, 0.2])], 2)
            .unwrap_err()
            .contains("workspace frame limit"));
        assert!(workspace.output_samples("bus").is_none());
    }

    #[test]
    fn sums_inputs_and_applies_master_gain() {
        let mut bus = bus(vec![config("a"), config("b")]);
        bus.master_gain_millidb = -6_000;
        let mut output = Vec::new();
        mix_bus_pcm(
            &bus,
            &[input("a", &[0.5, 0.25]), input("b", &[0.25, 0.25])],
            &mut output,
        )
        .unwrap();
        assert!((output[0] - 0.376).abs() < 0.002);
        assert!((output[1] - 0.251).abs() < 0.002);
    }

    #[test]
    fn applies_pan_phase_solo_and_mute() {
        let mut a = config("a");
        a.pan_milli = 1000;
        a.phase_invert = true;
        let mut b = config("b");
        b.solo = true;
        let bus = bus(vec![a, b]);
        let mut output = Vec::new();
        mix_bus_pcm(
            &bus,
            &[input("a", &[0.5, 0.5]), input("b", &[0.25, 0.25])],
            &mut output,
        )
        .unwrap();
        assert_eq!(output, vec![0.25, 0.25]);

        let mut b_muted = bus.clone();
        b_muted.inputs[1].muted = true;
        mix_bus_pcm(
            &b_muted,
            &[input("a", &[0.5, 0.5]), input("b", &[0.25, 0.25])],
            &mut output,
        )
        .unwrap();
        // A muted solo does not silence other eligible inputs.
        assert_eq!(output, vec![0.0, -0.5]);
    }

    #[test]
    fn honors_explicit_channel_routing() {
        let mut config = config("a");
        config.channel_routing = Some(vec![1, 0]);
        let mono = MixBusPcmInput {
            input_id: "a",
            sample_rate_hz: 48_000,
            channels: 2,
            samples: &[0.2, 0.8],
        };
        let mut output = Vec::new();
        mix_bus_pcm(&bus(vec![config]), &[mono], &mut output).unwrap();
        assert_eq!(output, vec![0.8, 0.2]);
    }

    #[test]
    fn rejects_bad_input_lengths_and_formats() {
        let bus = bus(vec![config("a")]);
        let mut output = Vec::new();
        assert!(mix_bus_pcm(&bus, &[input("a", &[0.1])], &mut output).is_err());
        let wrong_rate = MixBusPcmInput {
            input_id: "a",
            sample_rate_hz: 44_100,
            channels: 2,
            samples: &[0.1, 0.2],
        };
        assert!(mix_bus_pcm(&bus, &[wrong_rate], &mut output).is_err());
        let nonfinite = input("a", &[f32::NAN, 0.0]);
        assert!(mix_bus_pcm(&bus, &[nonfinite], &mut output).is_err());
    }

    #[test]
    fn rejects_oversized_blocks_and_missing_inputs() {
        let bus = bus(vec![config("a")]);
        let samples = vec![0.0; (MAX_MIX_BLOCK_FRAMES + 1) * 2];
        let mut output = Vec::new();
        assert!(mix_bus_pcm(&bus, &[input("a", &samples)], &mut output).is_err());
        assert!(mix_bus_pcm(&bus, &[], &mut output).is_err());
    }

    #[test]
    fn rejects_non_finite_mix_results_and_clears_output() {
        let mut bus = bus(vec![config("a")]);
        bus.inputs[0].gain_millidb = 12_000;
        let mut output = vec![1.0, 1.0];
        let huge = input("a", &[f32::MAX, f32::MAX]);
        assert!(mix_bus_pcm(&bus, &[huge], &mut output).is_err());
        assert!(output.is_empty());
    }

    #[test]
    fn rejects_non_float32_bus_output_format() {
        let mut bus = bus(vec![config("a")]);
        bus.output_format.sample_format = AudioIntentBusSampleFormat::Pcm16;
        let mut output = Vec::new();
        assert!(mix_bus_pcm(&bus, &[input("a", &[0.1, 0.2])], &mut output).is_err());
    }
}
