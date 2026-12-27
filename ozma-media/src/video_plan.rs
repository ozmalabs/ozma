// SPDX-License-Identifier: AGPL-3.0-only
//! Offline OzmaVideo candidate checks. One source picture, one receiver.
//! Callers qualify profiles, devices, transport and authority separately.

/// Local vocabulary only. An identifier does not imply wire support.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Format {
    Avc,
    Hevc,
    Av1,
    Av2,
    /// Private offline luma experiment, never advertised on the wire.
    ExperimentalLuma,
}

/// Operations refer to earlier indices. The last operation supplies the output.
#[derive(Clone, Copy, Debug)]
pub enum Op {
    Input(Format),
    Decode(usize),
    Analyze(usize),
    Edit(usize),
    Encode {
        pixels: usize,
        hints: Option<usize>,
        format: Format,
    },
    Transrate(usize),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Value {
    Stream(Format),
    Pixels,
    Analysis,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refusal {
    InvalidInput(usize),
    Unused(usize),
    NoStream,
    Receiver,
    Bandwidth,
    Deadline,
    Distortion,
}

/// All metrics describe the complete route, including any reference mismatch.
/// Error is measured against the intended 8-bit output, after requested edits.
#[derive(Clone, Copy, Debug)]
pub struct Envelope {
    pub wire_bps: u64,
    pub latency_us: u64,
    pub max_abs_error: u8,
}

/// Check a topologically ordered candidate in linear time. A single input is
/// a forwarding route, including where no local decoder exists.
pub fn admit(
    ops: &[Op],
    accepted: &[Format],
    measured: Envelope,
    limit: Envelope,
) -> Result<Format, Refusal> {
    let mut values = Vec::with_capacity(ops.len());
    let mut used = vec![false; ops.len()];
    for (i, op) in ops.iter().enumerate() {
        let mut read = |index| {
            let value = values.get(index).copied().ok_or(Refusal::InvalidInput(i))?;
            used[index] = true;
            Ok(value)
        };
        let value = match *op {
            Op::Input(format) if i == 0 => Value::Stream(format),
            Op::Decode(n) if matches!(read(n)?, Value::Stream(_)) => Value::Pixels,
            Op::Analyze(n) if read(n)? == Value::Pixels => Value::Analysis,
            Op::Edit(n) if read(n)? == Value::Pixels => Value::Pixels,
            Op::Encode {
                pixels,
                hints,
                format,
            } if read(pixels)? == Value::Pixels => {
                if let Some(n) = hints {
                    if read(n)? != Value::Analysis {
                        return Err(Refusal::InvalidInput(i));
                    }
                }
                Value::Stream(format)
            }
            Op::Transrate(n) => match read(n)? {
                stream @ Value::Stream(_) => stream,
                _ => return Err(Refusal::InvalidInput(i)),
            },
            _ => return Err(Refusal::InvalidInput(i)),
        };
        values.push(value);
    }
    let Some(&Value::Stream(format)) = values.last() else {
        return Err(Refusal::NoStream);
    };
    used.pop();
    if let Some(n) = used.iter().position(|v| !v) {
        return Err(Refusal::Unused(n));
    }
    if !accepted.contains(&format) {
        return Err(Refusal::Receiver);
    }
    if measured.wire_bps > limit.wire_bps {
        return Err(Refusal::Bandwidth);
    }
    if measured.latency_us > limit.latency_us {
        return Err(Refusal::Deadline);
    }
    if measured.max_abs_error > limit.max_abs_error {
        return Err(Refusal::Distortion);
    }
    Ok(format)
}

/// Scalar reference model for one 8-bit sample, not a codec bitstream.
/// The remaining signed error can be supplied as the next correction.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Reconstruction {
    pub sample: u8,
    pub remaining: i16,
}

pub fn reconstruct(target: u8, prediction: u8, decoded_delta: i16) -> Reconstruction {
    let sample = (i32::from(prediction) + i32::from(decoded_delta)).clamp(0, 255) as u8;
    Reconstruction {
        sample,
        remaining: i16::from(target) - i16::from(sample),
    }
}

#[cfg(test)]
mod tests {
    use super::{Format::*, Op::*, Refusal::*, *};

    const LIMIT: Envelope = Envelope {
        wire_bps: 3_000_000,
        latency_us: 40_000,
        max_abs_error: 5,
    };

    #[test]
    fn av2_forwarding_requires_explicit_receiver() {
        assert_eq!(admit(&[Input(Av2)], &[Av2], LIMIT, LIMIT), Ok(Av2));
        assert_eq!(admit(&[Input(Av2)], &[Av1], LIMIT, LIMIT), Err(Receiver));
    }

    #[test]
    fn shared_decode_feeds_analysis_and_edit() {
        let plan = [
            Input(Avc),
            Decode(0),
            Analyze(1),
            Edit(1),
            Encode {
                pixels: 3,
                hints: Some(2),
                format: Hevc,
            },
        ];
        assert_eq!(admit(&plan, &[Hevc], LIMIT, LIMIT), Ok(Hevc));
    }

    #[test]
    fn rejects_cycles_unused_work_and_wrong_types() {
        let check = |ops: &[Op]| admit(ops, &[Avc], LIMIT, LIMIT);
        assert_eq!(check(&[]), Err(NoStream));
        assert_eq!(
            check(&[Input(Avc), Decode(2), Transrate(1)]),
            Err(InvalidInput(1))
        );
        assert_eq!(check(&[Input(Avc), Edit(0)]), Err(InvalidInput(1)));
        assert_eq!(
            check(&[Input(Avc), Decode(0), Transrate(0)]),
            Err(Unused(1))
        );
    }

    #[test]
    fn transrating_preserves_family_and_checks_each_budget() {
        let check = |m| admit(&[Input(Avc), Transrate(0)], &[Avc], m, LIMIT);
        assert_eq!(check(LIMIT), Ok(Avc));
        assert_eq!(
            check(Envelope {
                wire_bps: 3_000_001,
                ..LIMIT
            }),
            Err(Bandwidth)
        );
        assert_eq!(
            check(Envelope {
                latency_us: 40_001,
                ..LIMIT
            }),
            Err(Deadline)
        );
        assert_eq!(
            check(Envelope {
                max_abs_error: 6,
                ..LIMIT
            }),
            Err(Distortion)
        );
    }

    #[test]
    fn substitute_prediction_leaves_a_correctable_residual() {
        // Target 110, encoder prediction 100, quantized correction +8.
        let exact_base = reconstruct(110, 100, 8);
        assert_eq!(exact_base.remaining, 2);
        let substitute = reconstruct(110, 97, 8);
        assert_eq!(substitute.remaining, 5);
        let observed = Envelope {
            max_abs_error: substitute.remaining.unsigned_abs() as u8,
            ..LIMIT
        };
        assert_eq!(admit(&[Input(Avc)], &[Avc], observed, LIMIT), Ok(Avc));
        assert_eq!(
            reconstruct(110, substitute.sample, substitute.remaining).remaining,
            0
        );
        assert_eq!(reconstruct(0, 255, i16::MAX).remaining, -255);
        assert_eq!(reconstruct(255, 0, i16::MIN).remaining, 255);
    }
}
