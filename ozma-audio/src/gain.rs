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
        || data.len() % expected_align != 0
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
            for bytes in data.chunks_exact_mut(2) {
                let value = i16::from_le_bytes([bytes[0], bytes[1]]);
                let scaled = (f64::from(value) * multiplier)
                    .round()
                    .clamp(f64::from(i16::MIN), f64::from(i16::MAX))
                    as i16;
                bytes.copy_from_slice(&scaled.to_le_bytes());
            }
        }
        SampleEncoding::Signed24 => {
            for bytes in data.chunks_exact_mut(3) {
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
            for bytes in data.chunks_exact_mut(4) {
                let value = i32::from_le_bytes(bytes.try_into().expect("four-byte sample"));
                let scaled = (f64::from(value) * multiplier)
                    .round()
                    .clamp(f64::from(i32::MIN), f64::from(i32::MAX))
                    as i32;
                bytes.copy_from_slice(&scaled.to_le_bytes());
            }
        }
        SampleEncoding::Float32 => {
            for bytes in data.chunks_exact_mut(4) {
                let value = f32::from_le_bytes(bytes.try_into().expect("four-byte sample"));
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
}
