// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Bounded sample scaling used by experimental output routes.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SampleEncoding {
    Unsigned8,
    Signed16,
    Signed24,
    Signed32,
    Float32,
}

/// Build a PCM WAVEFORMATEXTENSIBLE description for a mapped output layout.
/// The endpoint mask must name exactly one supported Windows speaker position
/// per output channel (speaker bits 0–17).
pub fn mapped_wave_format(
    sample_rate_hz: u32,
    encoding: SampleEncoding,
    output_channels: u16,
    endpoint_channels: u16,
    endpoint_mask: u32,
) -> Result<Vec<u8>, String> {
    if output_channels == 0 || output_channels > 8 || output_channels != endpoint_channels {
        return Err("mapped output count must match endpoint mix channels (1–8)".to_owned());
    }
    if endpoint_mask == 0
        || endpoint_mask & !0x0003_ffff != 0
        || endpoint_mask.count_ones() != u32::from(endpoint_channels)
    {
        return Err(
            "endpoint channel mask is missing, malformed, or does not match its channel count"
                .to_owned(),
        );
    }
    if sample_rate_hz == 0 {
        return Err("sample rate must be nonzero".to_owned());
    }
    let bits = u16::try_from(encoding.bytes_per_sample() * 8)
        .map_err(|_| "sample width is invalid".to_owned())?;
    let block_align = output_channels
        .checked_mul(bits / 8)
        .ok_or_else(|| "mapped output block alignment overflowed".to_owned())?;
    let average = sample_rate_hz
        .checked_mul(u32::from(block_align))
        .ok_or_else(|| "mapped output byte rate overflowed".to_owned())?;
    let subformat = if encoding == SampleEncoding::Float32 {
        3_u32
    } else {
        1_u32
    };
    let mut bytes = vec![0_u8; 40];
    bytes[0..2].copy_from_slice(&0xfffe_u16.to_le_bytes());
    bytes[2..4].copy_from_slice(&output_channels.to_le_bytes());
    bytes[4..8].copy_from_slice(&sample_rate_hz.to_le_bytes());
    bytes[8..12].copy_from_slice(&average.to_le_bytes());
    bytes[12..14].copy_from_slice(&block_align.to_le_bytes());
    bytes[14..16].copy_from_slice(&bits.to_le_bytes());
    bytes[16..18].copy_from_slice(&22_u16.to_le_bytes());
    bytes[18..20].copy_from_slice(&bits.to_le_bytes());
    bytes[20..24].copy_from_slice(&endpoint_mask.to_le_bytes());
    bytes[24..28].copy_from_slice(&subformat.to_le_bytes());
    bytes[28..30].copy_from_slice(&0_u16.to_le_bytes());
    bytes[30..32].copy_from_slice(&0x0010_u16.to_le_bytes());
    bytes[32..40].copy_from_slice(&[0x80, 0x00, 0x00, 0xaa, 0x00, 0x38, 0x9b, 0x71]);
    Ok(bytes)
}

/// Select/reorder interleaved PCM channels into a reusable output buffer.
/// Each output selects one input channel; this does not sum channels. The map
/// length is the output channel count and may differ from the input count.
pub fn map_interleaved_channels_into(
    input: &[u8],
    input_channels: u16,
    input_block_align: u16,
    encoding: SampleEncoding,
    output_from_input: &[u8],
    output: &mut Vec<u8>,
) -> Result<(), String> {
    let bytes_per_sample = encoding.bytes_per_sample();
    let input_align = usize::from(input_channels)
        .checked_mul(bytes_per_sample)
        .ok_or_else(|| "PCM block alignment overflowed".to_owned())?;
    if input_channels == 0
        || input_channels > 8
        || usize::from(input_block_align) != input_align
        || !input.len().is_multiple_of(input_align)
    {
        return Err("PCM packet has a malformed channel or block alignment".to_owned());
    }
    if !(1..=8).contains(&output_from_input.len())
        || output_from_input
            .iter()
            .any(|&input_channel| input_channel >= input_channels as u8)
    {
        return Err(
            "channel map must contain 1 to 8 outputs selecting valid input channels".to_owned(),
        );
    }
    let output_align = output_from_input
        .len()
        .checked_mul(bytes_per_sample)
        .ok_or_else(|| "PCM output block alignment overflowed".to_owned())?;
    let frame_count = input.len() / input_align;
    let output_bytes = frame_count
        .checked_mul(output_align)
        .ok_or_else(|| "PCM output packet byte count overflowed".to_owned())?;

    // This fast path keeps the common identity map allocation-free.
    if output_from_input.len() == usize::from(input_channels)
        && output_from_input
            .iter()
            .copied()
            .eq(0..input_channels as u8)
    {
        output.clear();
        output.extend_from_slice(input);
        return Ok(());
    }

    // Eight output channels × a 32-bit sample is the maximum scratch size.
    // The caller reuses this Vec across packets to avoid render-path allocation.
    output.clear();
    if output.capacity() < output_bytes {
        output.reserve(output_bytes);
    }
    let mut original = [0_u8; 32];
    for frame in input.chunks_exact(input_align) {
        original[..input_align].copy_from_slice(frame);
        for &input_channel in output_from_input {
            let source_start = usize::from(input_channel) * bytes_per_sample;
            output.extend_from_slice(&original[source_start..source_start + bytes_per_sample]);
        }
    }
    debug_assert_eq!(output.len(), output_bytes);
    Ok(())
}

impl SampleEncoding {
    pub fn bytes_per_sample(self) -> usize {
        match self {
            Self::Unsigned8 => 1,
            Self::Signed16 => 2,
            Self::Signed24 => 3,
            Self::Signed32 | Self::Float32 => 4,
        }
    }
}

/// Return the normalized absolute peak of interleaved PCM (0.0–1.0).
///
/// The caller must supply an encoding identified from a validated format.
/// Non-finite float samples count as silence, matching the output scaler.
pub fn peak_interleaved_samples(
    data: &[u8],
    channels: u16,
    block_align: u16,
    encoding: SampleEncoding,
) -> Result<f32, String> {
    let bytes_per_sample = encoding.bytes_per_sample();
    let expected_align = usize::from(channels)
        .checked_mul(bytes_per_sample)
        .ok_or_else(|| "PCM block alignment overflowed".to_owned())?;
    if channels == 0
        || usize::from(block_align) != expected_align
        || !data.len().is_multiple_of(expected_align)
    {
        return Err("PCM packet has a malformed channel or block alignment".to_owned());
    }

    let peak = match encoding {
        SampleEncoding::Unsigned8 => data
            .iter()
            .map(|sample| (i16::from(*sample) - 128).unsigned_abs() as f32 / 128.0)
            .fold(0.0_f32, f32::max),
        SampleEncoding::Signed16 => data
            .as_chunks::<2>()
            .0
            .iter()
            .map(|bytes| {
                let sample = i16::from_le_bytes([bytes[0], bytes[1]]);
                i32::from(sample).unsigned_abs() as f32 / 32_768.0
            })
            .fold(0.0_f32, f32::max),
        SampleEncoding::Signed24 => data
            .as_chunks::<3>()
            .0
            .iter()
            .map(|bytes| {
                let raw =
                    i32::from(bytes[0]) | (i32::from(bytes[1]) << 8) | (i32::from(bytes[2]) << 16);
                let sample = (raw << 8) >> 8;
                sample.unsigned_abs() as f32 / 8_388_608.0
            })
            .fold(0.0_f32, f32::max),
        SampleEncoding::Signed32 => data
            .as_chunks::<4>()
            .0
            .iter()
            .map(|bytes| {
                let sample = i32::from_le_bytes(*bytes);
                sample.unsigned_abs() as f64 / 2_147_483_648.0
            })
            .map(|sample| sample as f32)
            .fold(0.0_f32, f32::max),
        SampleEncoding::Float32 => data
            .as_chunks::<4>()
            .0
            .iter()
            .map(|bytes| f32::from_le_bytes(*bytes))
            .map(|sample| {
                if sample.is_finite() {
                    sample.abs().min(1.0)
                } else {
                    0.0
                }
            })
            .fold(0.0_f32, f32::max),
    };
    Ok(peak.min(1.0))
}

/// Scale interleaved PCM in place, clamping integer and float output. This
/// function accepts only an explicitly identified encoding supplied by the
/// caller after validating the source WAVEFORMAT representation.
pub fn scale_interleaved_samples(
    data: &mut [u8],
    channels: u16,
    block_align: u16,
    encoding: SampleEncoding,
    gain_millidb: i32,
    muted: bool,
) -> Result<(), String> {
    if !(-60_000..=12_000).contains(&gain_millidb) {
        return Err("gain must be between -60000 and 12000 millidecibels".to_owned());
    }
    let expected_align = usize::from(channels)
        .checked_mul(encoding.bytes_per_sample())
        .ok_or_else(|| "PCM block alignment overflowed".to_owned())?;
    if channels == 0
        || usize::from(block_align) != expected_align
        || !data.len().is_multiple_of(expected_align)
    {
        return Err("PCM packet has a malformed channel or block alignment".to_owned());
    }
    if muted {
        data.fill(0);
        if encoding == SampleEncoding::Unsigned8 {
            for sample in data {
                *sample = 128;
            }
        }
        return Ok(());
    }

    let multiplier = 10.0_f64.powf(f64::from(gain_millidb) / 20_000.0);
    match encoding {
        SampleEncoding::Unsigned8 => {
            for sample in data {
                let centered = f64::from(*sample) - 128.0;
                *sample = (centered * multiplier + 128.0).round().clamp(0.0, 255.0) as u8;
            }
        }
        SampleEncoding::Signed16 => {
            for bytes in data.as_chunks_mut::<2>().0 {
                let value = i16::from_le_bytes([bytes[0], bytes[1]]);
                let scaled = (f64::from(value) * multiplier)
                    .round()
                    .clamp(f64::from(i16::MIN), f64::from(i16::MAX))
                    as i16;
                bytes.copy_from_slice(&scaled.to_le_bytes());
            }
        }
        SampleEncoding::Signed24 => {
            for bytes in data.as_chunks_mut::<3>().0 {
                let raw =
                    i32::from(bytes[0]) | (i32::from(bytes[1]) << 8) | (i32::from(bytes[2]) << 16);
                let value = (raw << 8) >> 8;
                let scaled = (f64::from(value) * multiplier)
                    .round()
                    .clamp(-8_388_608.0, 8_388_607.0) as i32;
                let encoded = scaled.to_le_bytes();
                bytes.copy_from_slice(&encoded[..3]);
            }
        }
        SampleEncoding::Signed32 => {
            for bytes in data.as_chunks_mut::<4>().0 {
                let value = i32::from_le_bytes(*bytes);
                let scaled = (f64::from(value) * multiplier)
                    .round()
                    .clamp(f64::from(i32::MIN), f64::from(i32::MAX))
                    as i32;
                bytes.copy_from_slice(&scaled.to_le_bytes());
            }
        }
        SampleEncoding::Float32 => {
            for bytes in data.as_chunks_mut::<4>().0 {
                let value = f32::from_le_bytes(*bytes);
                let scaled = if value.is_finite() {
                    (f64::from(value) * multiplier).clamp(-1.0, 1.0) as f32
                } else {
                    0.0
                };
                bytes.copy_from_slice(&scaled.to_le_bytes());
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mapped_wave_format_is_valid_extensible_pcm_for_endpoint_mask() {
        let wave = mapped_wave_format(48_000, SampleEncoding::Signed16, 6, 6, 0x3f).unwrap();
        assert_eq!(wave.len(), 40);
        assert_eq!(u16::from_le_bytes([wave[0], wave[1]]), 0xfffe);
        assert_eq!(u16::from_le_bytes([wave[2], wave[3]]), 6);
        assert_eq!(u32::from_le_bytes(wave[4..8].try_into().unwrap()), 48_000);
        assert_eq!(u16::from_le_bytes([wave[12], wave[13]]), 12);
        assert_eq!(u16::from_le_bytes([wave[16], wave[17]]), 22);
        assert_eq!(u32::from_le_bytes(wave[20..24].try_into().unwrap()), 0x3f);
        assert_eq!(
            u32::from_le_bytes(wave[8..12].try_into().unwrap()),
            48_000 * 12
        );
        assert_eq!(u16::from_le_bytes([wave[18], wave[19]]), 16);
        assert_eq!(
            &wave[24..40],
            &[1, 0, 0, 0, 0, 0, 16, 0, 128, 0, 0, 170, 0, 56, 155, 113]
        );
    }

    #[test]
    fn mapped_wave_format_rejects_bad_masks_and_mismatched_counts() {
        assert!(mapped_wave_format(48_000, SampleEncoding::Signed16, 2, 2, 0).is_err());
        assert!(mapped_wave_format(48_000, SampleEncoding::Signed16, 2, 2, 1).is_err());
        assert!(mapped_wave_format(48_000, SampleEncoding::Signed16, 2, 2, 0x40001).is_err());
        assert!(mapped_wave_format(48_000, SampleEncoding::Signed16, 6, 2, 0x3f).is_err());
        assert!(mapped_wave_format(u32::MAX, SampleEncoding::Signed32, 8, 8, 0xff).is_err());
        let float = mapped_wave_format(44_100, SampleEncoding::Float32, 2, 2, 3).unwrap();
        assert_eq!(u32::from_le_bytes(float[24..28].try_into().unwrap()), 3);
        assert_eq!(
            &float[24..40],
            &[3, 0, 0, 0, 0, 0, 16, 0, 128, 0, 0, 170, 0, 56, 155, 113]
        );
    }

    #[test]
    fn gain_scales_and_saturates_signed_samples() {
        let mut pcm = [0x30, 0x75, 0x00, 0x80]; // 30000, -32768
        scale_interleaved_samples(&mut pcm, 2, 4, SampleEncoding::Signed16, 6_000, false).unwrap();
        assert_eq!(i16::from_le_bytes([pcm[0], pcm[1]]), i16::MAX);
        assert_eq!(i16::from_le_bytes([pcm[2], pcm[3]]), i16::MIN);
    }

    #[test]
    fn mute_is_format_aware_for_unsigned_eight_bit_pcm() {
        let mut pcm = [0_u8, 128, 255];
        scale_interleaved_samples(&mut pcm, 1, 1, SampleEncoding::Unsigned8, 0, true).unwrap();
        assert_eq!(pcm, [128, 128, 128]);
    }

    #[test]
    fn malformed_alignment_and_out_of_range_gain_are_rejected() {
        assert!(
            scale_interleaved_samples(&mut [0; 4], 2, 2, SampleEncoding::Signed16, 0, false)
                .is_err()
        );
        assert!(scale_interleaved_samples(
            &mut [0; 2],
            1,
            2,
            SampleEncoding::Signed16,
            12_001,
            false
        )
        .is_err());
    }

    #[test]
    fn float_samples_are_clamped_and_non_finite_values_are_silenced() {
        let mut pcm = [0_u8; 8];
        pcm[..4].copy_from_slice(&0.75_f32.to_le_bytes());
        pcm[4..].copy_from_slice(&f32::NAN.to_le_bytes());
        scale_interleaved_samples(&mut pcm, 2, 8, SampleEncoding::Float32, 12_000, false).unwrap();
        assert_eq!(f32::from_le_bytes(pcm[..4].try_into().unwrap()), 1.0);
        assert_eq!(f32::from_le_bytes(pcm[4..].try_into().unwrap()), 0.0);
    }

    #[test]
    fn peak_meter_normalizes_supported_formats_and_handles_silence() {
        assert_eq!(
            peak_interleaved_samples(&[0, 0, 0x00, 0x40], 2, 4, SampleEncoding::Signed16).unwrap(),
            0.5
        );
        assert_eq!(
            peak_interleaved_samples(&[0, 128, 255], 1, 1, SampleEncoding::Unsigned8).unwrap(),
            1.0
        );
        assert_eq!(
            peak_interleaved_samples(&[0, 0, 0x40], 1, 3, SampleEncoding::Signed24).unwrap(),
            0.5
        );
        assert_eq!(
            peak_interleaved_samples(&[0, 0, 0, 0x40], 1, 4, SampleEncoding::Signed32).unwrap(),
            0.5
        );
        let mut float_pcm = [0_u8; 8];
        float_pcm[..4].copy_from_slice(&0.75_f32.to_le_bytes());
        float_pcm[4..].copy_from_slice(&f32::NAN.to_le_bytes());
        assert_eq!(
            peak_interleaved_samples(&float_pcm, 2, 8, SampleEncoding::Float32).unwrap(),
            0.75
        );
        assert_eq!(
            peak_interleaved_samples(&[0, 0], 1, 2, SampleEncoding::Signed16).unwrap(),
            0.0
        );
    }

    #[test]
    fn peak_meter_rejects_malformed_channel_alignment() {
        assert!(peak_interleaved_samples(&[0, 0], 2, 2, SampleEncoding::Signed16).is_err());
    }

    #[test]
    fn channel_map_reorders_each_interleaved_frame_without_changing_samples() {
        let input = [1, 0, 2, 0, 3, 0, 4, 0, 5, 0, 6, 0, 7, 0, 8, 0];
        let mut output = Vec::new();
        map_interleaved_channels_into(
            &input,
            4,
            8,
            SampleEncoding::Signed16,
            &[3, 2, 1, 0],
            &mut output,
        )
        .unwrap();
        let samples = output
            .as_chunks::<2>()
            .0
            .iter()
            .map(|bytes| i16::from_le_bytes([bytes[0], bytes[1]]))
            .collect::<Vec<_>>();
        assert_eq!(samples, [4, 3, 2, 1, 8, 7, 6, 5]);
    }

    #[test]
    fn channel_map_supports_mono_to_stereo_and_stereo_to_six_channels() {
        let mono = [0xe8, 0x03, 0x18, 0xfc]; // 1000, -1000
        let mut output = Vec::new();
        map_interleaved_channels_into(&mono, 1, 2, SampleEncoding::Signed16, &[0, 0], &mut output)
            .unwrap();
        assert_eq!(output.len(), 8);
        assert_eq!(
            output
                .as_chunks::<2>()
                .0
                .iter()
                .map(|bytes| i16::from_le_bytes([bytes[0], bytes[1]]))
                .collect::<Vec<_>>(),
            [1000, 1000, -1000, -1000]
        );

        let stereo = [1, 0, 2, 0, 3, 0, 4, 0];
        map_interleaved_channels_into(
            &stereo,
            2,
            4,
            SampleEncoding::Signed16,
            &[0, 0, 1, 1, 0, 1],
            &mut output,
        )
        .unwrap();
        assert_eq!(output.len(), 24);
        assert_eq!(
            output
                .as_chunks::<2>()
                .0
                .iter()
                .map(|bytes| i16::from_le_bytes([bytes[0], bytes[1]]))
                .collect::<Vec<_>>(),
            [1, 1, 2, 2, 1, 2, 3, 3, 4, 4, 3, 4]
        );
    }

    #[test]
    fn channel_map_allows_duplicate_sources_but_rejects_bad_shape_and_indices() {
        let pcm = [0_u8; 8];
        let mut output = Vec::new();
        map_interleaved_channels_into(&pcm, 2, 4, SampleEncoding::Signed16, &[1, 1], &mut output)
            .unwrap();
        assert!(map_interleaved_channels_into(
            &pcm,
            2,
            4,
            SampleEncoding::Signed16,
            &[],
            &mut output
        )
        .is_err());
        assert!(map_interleaved_channels_into(
            &pcm,
            2,
            4,
            SampleEncoding::Signed16,
            &[0, 2],
            &mut output
        )
        .is_err());
        assert!(map_interleaved_channels_into(
            &[0_u8; 18],
            9,
            18,
            SampleEncoding::Signed16,
            &[0, 1, 2, 3, 4, 5, 6, 7, 8],
            &mut output,
        )
        .is_err());
    }
}
