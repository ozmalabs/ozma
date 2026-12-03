// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Bounded hardware-neutral waveform and edge-capture contracts.
//!
//! Backends provide the electrical timing. This module validates requests and
//! capture results; it does not claim timing accuracy or select GPIO hardware.
//!
//! The NEC encoder below implements the legacy 8-bit-address NEC frame described
//! in ad notam's *DFU IR Protocol Description*, revision 4.0 (2014-06-18),
//! section 2.1 and figures 1–2: 38 kHz carrier, 9 ms / 4.5 ms leader, bytes
//! address, !address, command, !command transmitted LSB first, and a 9 ms /
//! 2.25 ms / 560 us hold-repeat frame. See
//! <https://configurator.ad-notam.com/attachment/742/download/td_dfu_ir-protocol_v4-0_nec-format_20140618.pdf>.
//! Fractional 562.5 us bit marks/spaces in the text are rounded to 560 us, as
//! also specified there; 1-bit spaces use 1,690 us (rounded from 1,687.5 us).

use std::sync::atomic::{AtomicBool, Ordering};
use thiserror::Error;

pub const MAX_WAVEFORM_SEGMENTS: usize = 1024;
pub const MAX_SEGMENT_US: u32 = 1_000_000;
pub const MAX_WAVEFORM_TOTAL_US: u64 = 60_000_000;
pub const MAX_REPEATS: u16 = 32;
pub const MAX_CAPTURE_EDGES: usize = 65_536;

const NEC_CARRIER_HZ: u32 = 38_000;
const NEC_LEADER_MARK_US: u32 = 9_000;
const NEC_LEADER_SPACE_US: u32 = 4_500;
const NEC_REPEAT_SPACE_US: u32 = 2_250;
const NEC_BIT_MARK_US: u32 = 560;
const NEC_ZERO_SPACE_US: u32 = 560;
const NEC_ONE_SPACE_US: u32 = 1_690;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WaveSegment {
    pub mark: bool,
    pub duration_us: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Waveform {
    pub carrier_hz: Option<u32>,
    pub repeats: u16,
    pub segments: Vec<WaveSegment>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Edge {
    pub timestamp_us: u64,
    pub high: bool,
}

#[derive(Debug, Error, PartialEq, Eq)]
pub enum TimedIoError {
    #[error("waveform has no segments or exceeds segment limit")]
    SegmentCount,
    #[error("segment duration is zero or exceeds limit")]
    SegmentDuration,
    #[error("repeat count exceeds limit")]
    Repeats,
    #[error("carrier frequency is outside 1..=500000 Hz")]
    Carrier,
    #[error("waveform total duration exceeds limit")]
    TotalDuration,
    #[error("operation cancelled")]
    Cancelled,
    #[error("capture edge limit exceeded")]
    CaptureOverflow,
    #[error("capture timestamps are not strictly increasing")]
    TimestampOrder,
    #[error("timed I/O backend failed: {0}")]
    Backend(String),
}

impl Waveform {
    pub fn validate(&self) -> Result<(), TimedIoError> {
        if self.segments.is_empty() || self.segments.len() > MAX_WAVEFORM_SEGMENTS {
            return Err(TimedIoError::SegmentCount);
        }
        if self.repeats == 0 || self.repeats > MAX_REPEATS {
            return Err(TimedIoError::Repeats);
        }
        if self
            .carrier_hz
            .is_some_and(|hz| !(1..=500_000).contains(&hz))
        {
            return Err(TimedIoError::Carrier);
        }
        let mut total = 0u64;
        for segment in &self.segments {
            if segment.duration_us == 0 || segment.duration_us > MAX_SEGMENT_US {
                return Err(TimedIoError::SegmentDuration);
            }
            total = total.saturating_add(u64::from(segment.duration_us));
        }
        if total.saturating_mul(u64::from(self.repeats)) > MAX_WAVEFORM_TOTAL_US {
            return Err(TimedIoError::TotalDuration);
        }
        Ok(())
    }
}

/// A backend must stop output and leave the pin in its documented safe state
/// when cancellation or an error occurs.
pub trait TimedIoBackend {
    fn transmit(&mut self, waveform: &Waveform, cancelled: &AtomicBool) -> Result<(), String>;
    fn capture(&mut self, timeout_us: u64, max_edges: usize) -> Result<Vec<Edge>, String>;
}

pub fn transmit<B: TimedIoBackend>(
    backend: &mut B,
    waveform: &Waveform,
    cancelled: &AtomicBool,
) -> Result<(), TimedIoError> {
    waveform.validate()?;
    if cancelled.load(Ordering::Acquire) {
        return Err(TimedIoError::Cancelled);
    }
    backend
        .transmit(waveform, cancelled)
        .map_err(TimedIoError::Backend)?;
    if cancelled.load(Ordering::Acquire) {
        return Err(TimedIoError::Cancelled);
    }
    Ok(())
}

pub fn capture<B: TimedIoBackend>(
    backend: &mut B,
    timeout_us: u64,
    max_edges: usize,
) -> Result<Vec<Edge>, TimedIoError> {
    if timeout_us == 0 || timeout_us > MAX_WAVEFORM_TOTAL_US {
        return Err(TimedIoError::TotalDuration);
    }
    if max_edges == 0 || max_edges > MAX_CAPTURE_EDGES {
        return Err(TimedIoError::CaptureOverflow);
    }
    let edges = backend
        .capture(timeout_us, max_edges)
        .map_err(TimedIoError::Backend)?;
    if edges.len() > max_edges {
        return Err(TimedIoError::CaptureOverflow);
    }
    if edges
        .windows(2)
        .any(|pair| pair[0].timestamp_us >= pair[1].timestamp_us)
    {
        return Err(TimedIoError::TimestampOrder);
    }
    Ok(edges)
}

/// Encode one complete, legacy 8-bit-address NEC frame.
///
/// The returned frame has one play-through. Holding a key is represented by
/// separately transmitting [`nec_repeat_frame`], not replaying this full frame.
/// `Waveform` durations are requested envelope timings; carrier generation and
/// real GPIO timing remain backend responsibilities.
pub fn nec_frame(address: u8, command: u8) -> Waveform {
    let mut segments = Vec::with_capacity(67);
    segments.push(WaveSegment {
        mark: true,
        duration_us: NEC_LEADER_MARK_US,
    });
    segments.push(WaveSegment {
        mark: false,
        duration_us: NEC_LEADER_SPACE_US,
    });
    for byte in [address, !address, command, !command] {
        for bit in 0..8 {
            segments.push(WaveSegment {
                mark: true,
                duration_us: NEC_BIT_MARK_US,
            });
            segments.push(WaveSegment {
                mark: false,
                duration_us: if byte & (1 << bit) == 0 {
                    NEC_ZERO_SPACE_US
                } else {
                    NEC_ONE_SPACE_US
                },
            });
        }
    }
    segments.push(WaveSegment {
        mark: true,
        duration_us: NEC_BIT_MARK_US,
    });
    Waveform {
        carrier_hz: Some(NEC_CARRIER_HZ),
        repeats: 1,
        segments,
    }
}

/// Encode the NEC hold-repeat burst (leader mark, short space, final mark).
pub fn nec_repeat_frame() -> Waveform {
    Waveform {
        carrier_hz: Some(NEC_CARRIER_HZ),
        repeats: 1,
        segments: vec![
            WaveSegment {
                mark: true,
                duration_us: NEC_LEADER_MARK_US,
            },
            WaveSegment {
                mark: false,
                duration_us: NEC_REPEAT_SPACE_US,
            },
            WaveSegment {
                mark: true,
                duration_us: NEC_BIT_MARK_US,
            },
        ],
    }
}

/// Count high-going pulse runs in a bounded, ordered timestamped edge slice.
///
/// An initial high edge counts as a pulse start. Repeated samples at the same
/// level do not add pulses. A capture ending high still counts that pulse; its
/// width cannot be known until a falling edge arrives.
pub fn count_mark_pulses(edges: &[Edge]) -> Result<usize, TimedIoError> {
    if edges.len() > MAX_CAPTURE_EDGES {
        return Err(TimedIoError::CaptureOverflow);
    }
    if edges
        .windows(2)
        .any(|pair| pair[0].timestamp_us >= pair[1].timestamp_us)
    {
        return Err(TimedIoError::TimestampOrder);
    }
    Ok(edges
        .iter()
        .enumerate()
        .filter(|(i, edge)| edge.high && (*i == 0 || !edges[*i - 1].high))
        .count())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Default)]
    struct Fake {
        edges: Vec<Edge>,
        fail: bool,
        cancelled_during_tx: bool,
    }
    impl TimedIoBackend for Fake {
        fn transmit(&mut self, _: &Waveform, cancelled: &AtomicBool) -> Result<(), String> {
            if self.cancelled_during_tx {
                cancelled.store(true, Ordering::Release);
            }
            if self.fail {
                Err("backend fault".into())
            } else {
                Ok(())
            }
        }
        fn capture(&mut self, _: u64, _: usize) -> Result<Vec<Edge>, String> {
            if self.fail {
                Err("capture fault".into())
            } else {
                Ok(self.edges.clone())
            }
        }
    }
    fn wave() -> Waveform {
        Waveform {
            carrier_hz: Some(38_000),
            repeats: 1,
            segments: vec![WaveSegment {
                mark: true,
                duration_us: 900,
            }],
        }
    }

    #[test]
    fn validates_wave_limits_and_rejects_oversized_train() {
        assert_eq!(wave().validate(), Ok(()));
        let mut w = wave();
        w.repeats = MAX_REPEATS + 1;
        assert_eq!(w.validate(), Err(TimedIoError::Repeats));
        let mut w = wave();
        w.segments = vec![
            WaveSegment {
                mark: true,
                duration_us: 1_000_000
            };
            MAX_WAVEFORM_SEGMENTS
        ];
        assert_eq!(w.validate(), Err(TimedIoError::TotalDuration));
    }

    #[test]
    fn cancellation_and_backend_failure_are_reported() {
        let mut backend = Fake::default();
        let cancel = AtomicBool::new(true);
        assert_eq!(
            transmit(&mut backend, &wave(), &cancel),
            Err(TimedIoError::Cancelled)
        );
        let mut backend = Fake {
            fail: true,
            ..Fake::default()
        };
        assert_eq!(
            transmit(&mut backend, &wave(), &AtomicBool::new(false)),
            Err(TimedIoError::Backend("backend fault".into()))
        );
        let mut backend = Fake {
            cancelled_during_tx: true,
            ..Fake::default()
        };
        assert_eq!(
            transmit(&mut backend, &wave(), &AtomicBool::new(false)),
            Err(TimedIoError::Cancelled)
        );
    }

    #[test]
    fn capture_is_bounded_ordered_and_surfaces_backend_errors() {
        let mut backend = Fake {
            edges: vec![
                Edge {
                    timestamp_us: 1,
                    high: true,
                },
                Edge {
                    timestamp_us: 3,
                    high: false,
                },
            ],
            ..Fake::default()
        };
        assert_eq!(capture(&mut backend, 10, 2).unwrap().len(), 2);
        assert_eq!(
            capture(&mut backend, 10, 1),
            Err(TimedIoError::CaptureOverflow)
        );
        backend.edges[1].timestamp_us = 1;
        assert_eq!(
            capture(&mut backend, 10, 2),
            Err(TimedIoError::TimestampOrder)
        );
        let mut backend = Fake {
            fail: true,
            ..Fake::default()
        };
        assert_eq!(
            capture(&mut backend, 10, 2),
            Err(TimedIoError::Backend("capture fault".into()))
        );
    }

    #[test]
    fn nec_frame_matches_known_32_bit_vector_and_waveform_bounds() {
        // Address 0x59, command 0x16 -> bytes 59 A6 16 E9, each LSB first.
        let frame = nec_frame(0x59, 0x16);
        assert_eq!(frame.carrier_hz, Some(38_000));
        assert_eq!(frame.repeats, 1);
        assert_eq!(frame.segments.len(), 67);
        assert_eq!(
            frame.segments[0],
            WaveSegment {
                mark: true,
                duration_us: 9_000
            }
        );
        assert_eq!(
            frame.segments[1],
            WaveSegment {
                mark: false,
                duration_us: 4_500
            }
        );
        let bytes = [0x59u8, 0xA6, 0x16, 0xE9];
        let spaces: Vec<u32> = frame.segments[3..66]
            .iter()
            .step_by(2)
            .map(|segment| segment.duration_us)
            .collect();
        let expected: Vec<u32> = bytes
            .iter()
            .flat_map(|byte| {
                (0..8).map(move |bit| {
                    if byte & (1 << bit) == 0 {
                        NEC_ZERO_SPACE_US
                    } else {
                        NEC_ONE_SPACE_US
                    }
                })
            })
            .collect();
        assert_eq!(spaces, expected);
        assert_eq!(
            frame.segments[66],
            WaveSegment {
                mark: true,
                duration_us: 560
            }
        );
        assert_eq!(frame.validate(), Ok(()));
        assert!(frame.segments.len() <= MAX_WAVEFORM_SEGMENTS);
        assert!(
            frame
                .segments
                .iter()
                .map(|s| u64::from(s.duration_us))
                .sum::<u64>()
                <= MAX_WAVEFORM_TOTAL_US
        );
    }

    #[test]
    fn nec_hold_repeat_is_short_repeat_code_not_full_frame_replay() {
        let repeat = nec_repeat_frame();
        assert_eq!(
            repeat.segments,
            vec![
                WaveSegment {
                    mark: true,
                    duration_us: 9_000
                },
                WaveSegment {
                    mark: false,
                    duration_us: 2_250
                },
                WaveSegment {
                    mark: true,
                    duration_us: 560
                },
            ]
        );
        assert_eq!(repeat.validate(), Ok(()));
        assert_eq!(nec_frame(0, 0).repeats, 1);
    }

    #[test]
    fn pulse_count_is_timestamped_bounded_and_counts_high_runs() {
        let edges = [
            Edge {
                timestamp_us: 2,
                high: true,
            },
            Edge {
                timestamp_us: 3,
                high: true,
            },
            Edge {
                timestamp_us: 4,
                high: false,
            },
            Edge {
                timestamp_us: 7,
                high: true,
            },
            Edge {
                timestamp_us: 8,
                high: false,
            },
        ];
        assert_eq!(count_mark_pulses(&edges), Ok(2));
        assert_eq!(count_mark_pulses(&[]), Ok(0));
        assert_eq!(
            count_mark_pulses(&[edges[0], edges[0]]),
            Err(TimedIoError::TimestampOrder)
        );
        let too_many = vec![
            Edge {
                timestamp_us: 1,
                high: true
            };
            MAX_CAPTURE_EDGES + 1
        ];
        assert_eq!(
            count_mark_pulses(&too_many),
            Err(TimedIoError::CaptureOverflow)
        );
    }
}
