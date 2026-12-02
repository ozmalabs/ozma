// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Bounded conversion between normalized Float32 blocks and interleaved PCM.
//!
//! Conversion is sample-format only. It does not resample, reorder channels,
//! open devices, or schedule real-time work.

use crate::mix_bus::MAX_MIX_BLOCK_FRAMES;
use crate::routing_store::AudioIntentBusSampleFormat;

const MAX_CHANNELS: usize = 8;
const MAX_SAMPLES: usize = MAX_MIX_BLOCK_FRAMES * MAX_CHANNELS;

/// Encode normalized Float32 samples into interleaved little-endian PCM.
///
/// Integer formats saturate to their signed range. `-1.0` maps to the minimum
/// representable value and `+1.0` to the maximum. Values between those bounds
/// are rounded to nearest with halfway cases away from zero. Float32 preserves
/// the input bits after finite-value validation.
pub fn encode_pcm(samples: &[f32], format: AudioIntentBusSampleFormat) -> Result<Vec<u8>, String> {
    let mut output = Vec::new();
    encode_pcm_into(samples, format, &mut output)?;
    Ok(output)
}

/// Encode into a caller-owned buffer so a streaming owner can reuse storage.
pub fn encode_pcm_into(
    samples: &[f32],
    format: AudioIntentBusSampleFormat,
    output: &mut Vec<u8>,
) -> Result<(), String> {
    validate_sample_count(samples.len())?;
    if samples.iter().any(|sample| !sample.is_finite()) {
        return Err("PCM input contains a non-finite sample".to_owned());
    }
    let bytes_per_sample = bytes_per_sample(format);
    let byte_count = samples
        .len()
        .checked_mul(bytes_per_sample)
        .ok_or_else(|| "PCM output size overflowed".to_owned())?;
    output.clear();
    if output.capacity() < byte_count {
        output.reserve(byte_count);
    }
    match format {
        AudioIntentBusSampleFormat::Float32 => {
            for sample in samples {
                output.extend_from_slice(&sample.to_le_bytes());
            }
        }
        AudioIntentBusSampleFormat::Pcm16 => {
            for sample in samples {
                output.extend_from_slice(&(quantize_signed(*sample, 16) as i16).to_le_bytes());
            }
        }
        AudioIntentBusSampleFormat::Pcm24 => {
            for sample in samples {
                let encoded = quantize_signed(*sample, 24) as i32;
                let bytes = encoded.to_le_bytes();
                output.extend_from_slice(&bytes[..3]);
            }
        }
        AudioIntentBusSampleFormat::Pcm32 => {
            for sample in samples {
                output.extend_from_slice(&(quantize_signed(*sample, 32) as i32).to_le_bytes());
            }
        }
    }
    Ok(())
}

/// Decode interleaved little-endian PCM to normalized Float32 samples.
/// Integer values are scaled by the magnitude of their negative full-scale
/// endpoint, so the minimum maps to `-1.0` and positive maximum remains below
/// `+1.0`.
pub fn decode_pcm(bytes: &[u8], format: AudioIntentBusSampleFormat) -> Result<Vec<f32>, String> {
    let mut output = Vec::new();
    decode_pcm_into(bytes, format, &mut output)?;
    Ok(output)
}

/// Decode into a caller-owned buffer so a streaming owner can reuse storage.
pub fn decode_pcm_into(
    bytes: &[u8],
    format: AudioIntentBusSampleFormat,
    output: &mut Vec<f32>,
) -> Result<(), String> {
    let width = bytes_per_sample(format);
    if bytes.len() % width != 0 {
        return Err("PCM byte length is not a whole number of samples".to_owned());
    }
    let sample_count = bytes.len() / width;
    validate_sample_count(sample_count)?;
    output.clear();
    if output.capacity() < sample_count {
        output.reserve(sample_count);
    }
    match format {
        AudioIntentBusSampleFormat::Float32 => {
            for sample in bytes.chunks_exact(4) {
                let value = f32::from_le_bytes(sample.try_into().expect("four-byte chunk"));
                if !value.is_finite() {
                    return Err("PCM input contains a non-finite sample".to_owned());
                }
                output.push(value);
            }
        }
        AudioIntentBusSampleFormat::Pcm16 => {
            for sample in bytes.chunks_exact(2) {
                let value = i16::from_le_bytes(sample.try_into().expect("two-byte chunk"));
                output.push(value as f32 / 32_768.0);
            }
        }
        AudioIntentBusSampleFormat::Pcm24 => {
            for sample in bytes.chunks_exact(3) {
                let sign_extension = if sample[2] & 0x80 == 0 { 0 } else { 0xff };
                let raw = i32::from_le_bytes([sample[0], sample[1], sample[2], sign_extension]);
                output.push(decode_integer_sample(raw, 24));
            }
        }
        AudioIntentBusSampleFormat::Pcm32 => {
            for sample in bytes.chunks_exact(4) {
                let value = i32::from_le_bytes(sample.try_into().expect("four-byte chunk"));
                output.push(decode_integer_sample(value, 32));
            }
        }
    }
    Ok(())
}

fn validate_sample_count(count: usize) -> Result<(), String> {
    if count > MAX_SAMPLES {
        return Err(format!("PCM block exceeds {MAX_SAMPLES} samples"));
    }
    Ok(())
}

pub(crate) fn bytes_per_sample(format: AudioIntentBusSampleFormat) -> usize {
    match format {
        AudioIntentBusSampleFormat::Pcm16 => 2,
        AudioIntentBusSampleFormat::Pcm24 => 3,
        AudioIntentBusSampleFormat::Pcm32 | AudioIntentBusSampleFormat::Float32 => 4,
    }
}

fn quantize_signed(sample: f32, bits: u32) -> i64 {
    let negative_full_scale = (1i64 << (bits - 1)) as f64;
    let positive_maximum = negative_full_scale - 1.0;
    let scaled = if sample < 0.0 {
        f64::from(sample) * negative_full_scale
    } else {
        f64::from(sample) * positive_maximum
    };
    scaled.round().clamp(-negative_full_scale, positive_maximum) as i64
}

fn decode_integer_sample(sample: i32, bits: u32) -> f32 {
    let divisor = (1i64 << (bits - 1)) as f64;
    let normalized = (f64::from(sample) / divisor) as f32;
    if sample > 0 && normalized >= 1.0 {
        f32::from_bits(1.0f32.to_bits() - 1)
    } else {
        normalized
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pcm16_uses_signed_little_endian_and_saturates() {
        let bytes = encode_pcm(
            &[-2.0, -1.0, -0.5, 0.0, 0.5, 1.0, 2.0],
            AudioIntentBusSampleFormat::Pcm16,
        )
        .unwrap();
        assert_eq!(
            decode_pcm(&bytes, AudioIntentBusSampleFormat::Pcm16).unwrap(),
            vec![
                -1.0,
                -1.0,
                -0.5,
                0.0,
                0.5,
                32767.0 / 32768.0,
                32767.0 / 32768.0
            ]
        );
        assert_eq!(&bytes[..4], &[0x00, 0x80, 0x00, 0x80]);
    }

    #[test]
    fn pcm24_sign_extends_and_round_trips_endpoints() {
        let bytes = encode_pcm(
            &[-1.0, -0.5, 0.0, 0.5, 1.0],
            AudioIntentBusSampleFormat::Pcm24,
        )
        .unwrap();
        assert_eq!(
            decode_pcm(&bytes, AudioIntentBusSampleFormat::Pcm24).unwrap(),
            vec![-1.0, -0.5, 0.0, 0.5, 8_388_607.0 / 8_388_608.0]
        );
        assert_eq!(&bytes[..3], &[0x00, 0x00, 0x80]);
    }

    #[test]
    fn pcm32_and_float32_round_trip() {
        let samples = [-1.0, -0.25, 0.0, 0.25, 1.0];
        for format in [
            AudioIntentBusSampleFormat::Pcm32,
            AudioIntentBusSampleFormat::Float32,
        ] {
            let bytes = encode_pcm(&samples, format).unwrap();
            let decoded = decode_pcm(&bytes, format).unwrap();
            for (actual, expected) in decoded.iter().zip(samples) {
                assert!((actual - expected).abs() < 1e-7);
            }
            if format != AudioIntentBusSampleFormat::Float32 {
                assert!(decoded[4] < 1.0);
            }
        }
    }

    #[test]
    fn rejects_malformed_nonfinite_and_oversized_blocks() {
        assert!(decode_pcm(&[0], AudioIntentBusSampleFormat::Pcm16).is_err());
        assert!(decode_pcm(&[0, 0, 0, 0], AudioIntentBusSampleFormat::Pcm24).is_err());
        assert!(encode_pcm(&[f32::NAN], AudioIntentBusSampleFormat::Pcm16).is_err());
        assert!(decode_pcm(
            &f32::INFINITY.to_le_bytes(),
            AudioIntentBusSampleFormat::Float32
        )
        .is_err());
        assert!(encode_pcm(
            &vec![0.0; MAX_SAMPLES + 1],
            AudioIntentBusSampleFormat::Pcm16
        )
        .is_err());
    }
}
