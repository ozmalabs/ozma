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
    if input.samples.len() % usize::from(input.channels) != 0 {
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
            ))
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
            mix_graph_pcm_encoded(&[bus.clone()], &[source(&valid, 48_000)], 2)
                .unwrap_err()
                .contains("frame count")
        );
        assert!(
            mix_graph_pcm_encoded(&[bus.clone()], &[source(&valid, 44_100)], 1)
                .unwrap_err()
                .contains("sample rate")
        );
        assert!(
            mix_graph_pcm_encoded(&[bus.clone()], &[source(&valid[..3], 48_000)], 1)
                .unwrap_err()
                .contains("frame count")
        );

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
    fn rejects_missing_sources_duplicate_ids_and_cycles() {
        let bus = graph_bus("bus", "missing");
        assert!(mix_graph_pcm(&[bus.clone()], &[], 1)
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
            &[bus.clone()],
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
