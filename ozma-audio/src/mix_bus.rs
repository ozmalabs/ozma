// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Bounded, backend-neutral float PCM mixing for saved audio mix buses.
//!
//! This is a Float32 block-processing primitive. It does not open devices,
//! convert sample rates, schedule real-time callbacks, or apply saved routes.

use crate::routing_store::{
    AudioIntentMixBus, AudioIntentMixBusInput, MAX_AUDIO_INTENT_BUS_INPUTS,
};

/// Maximum frames accepted by one call (about 170 ms at 48 kHz).
pub const MAX_MIX_BLOCK_FRAMES: usize = 8192;
const MAX_CHANNELS: u8 = 8;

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
