// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Simulated temporal binary/Gray-code emitter identification.

use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CodeKind {
    Binary,
    Gray,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct EmitterFrame {
    pub emitter_id: String,
    pub code: Vec<bool>,
}

/// An observation is explicitly simulated and retains the frame/source evidence.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct BitObservation {
    pub frame_index: usize,
    pub observed: Option<bool>,
    /// Confidence in [0, 1]; invalid values are rejected by the solver.
    pub confidence: f64,
    pub provenance: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct EmitterObservation {
    pub observations: Vec<BitObservation>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CandidateScore {
    pub emitter_id: String,
    pub confidence: f64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(remote = "Self", tag = "status", rename_all = "snake_case")]
pub enum Discovery {
    Identified { emitter_id: String, confidence: f64 },
    Ambiguous { candidates: Vec<CandidateScore> },
    Unknown,
}

// Deserialized through `serde_json::Value`: serde buffers internally tagged,
// untagged and flattened input, and with serde_json `arbitrary_precision`
// (enabled workspace-wide) buffered floats arrive as maps that no `f32`/`f64`
// field accepts. `remote = "Self"` keeps the derived code as inherent fns.
impl<'de> serde::Deserialize<'de> for Discovery {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = <serde_json::Value as serde::Deserialize>::deserialize(deserializer)?;
        Discovery::deserialize(value).map_err(serde::de::Error::custom)
    }
}

impl serde::Serialize for Discovery {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        Discovery::serialize(self, serializer)
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CalibrationResult {
    pub code_kind: CodeKind,
    pub discovery: Discovery,
    pub provenance: Vec<String>,
}

/// Build a fixed-width temporal code for each emitter. Gray codes are
/// `n ^ (n >> 1)`; width is chosen to represent every emitter index.
pub fn emitters(count: usize, kind: CodeKind) -> Vec<EmitterFrame> {
    let width = (usize::BITS - count.saturating_sub(1).leading_zeros()).max(1) as usize;
    (0..count)
        .map(|index| {
            let value = match kind {
                CodeKind::Binary => index,
                CodeKind::Gray => index ^ (index >> 1),
            };
            EmitterFrame {
                emitter_id: format!("emitter-{index}"),
                code: (0..width)
                    .map(|bit| value & (1 << (width - bit - 1)) != 0)
                    .collect(),
            }
        })
        .collect()
}

/// Compare weighted bit agreement. Missing bits carry no weight. Candidates
/// within `ambiguity_margin` of the best score remain explicitly ambiguous.
pub fn solve(
    kind: CodeKind,
    frames: &[EmitterFrame],
    observation: &EmitterObservation,
    minimum_confidence: f64,
    ambiguity_margin: f64,
) -> Result<CalibrationResult, &'static str> {
    if !(0.0..=1.0).contains(&minimum_confidence)
        || !(0.0..=1.0).contains(&ambiguity_margin)
        || observation
            .observations
            .iter()
            .any(|o| !o.confidence.is_finite() || !(0.0..=1.0).contains(&o.confidence))
    {
        return Err("confidence and ambiguity thresholds must be in [0, 1]");
    }
    let width = frames.first().map_or(0, |f| f.code.len());
    let mut ids = std::collections::HashSet::with_capacity(frames.len());
    if frames
        .iter()
        .any(|f| f.emitter_id.trim().is_empty() || !ids.insert(&f.emitter_id))
    {
        return Err("emitter IDs must be non-empty and unique");
    }
    if frames.iter().any(|f| f.code.len() != width) {
        return Err("emitter codes must have equal width");
    }
    let mut frame_indices =
        std::collections::HashSet::with_capacity(observation.observations.len());
    if observation
        .observations
        .iter()
        .any(|o| o.frame_index >= width || !frame_indices.insert(o.frame_index))
    {
        return Err("observation frame indices must be unique and in range");
    }
    let mut scores: Vec<CandidateScore> = frames
        .iter()
        .map(|frame| {
            let (agree, total) = observation
                .observations
                .iter()
                .filter_map(|o| {
                    let observed = o.observed?;
                    let expected = *frame.code.get(o.frame_index)?;
                    Some((
                        if observed == expected {
                            o.confidence
                        } else {
                            0.0
                        },
                        o.confidence,
                    ))
                })
                .fold((0.0, 0.0), |(a, t), (x, y)| (a + x, t + y));
            CandidateScore {
                emitter_id: frame.emitter_id.clone(),
                confidence: if total == 0.0 { 0.0 } else { agree / total },
            }
        })
        .collect();
    scores.sort_by(|a, b| {
        b.confidence
            .total_cmp(&a.confidence)
            .then_with(|| a.emitter_id.cmp(&b.emitter_id))
    });
    let discovery = match scores.first() {
        None => Discovery::Unknown,
        Some(best) if best.confidence < minimum_confidence => Discovery::Unknown,
        Some(best) => {
            let candidates: Vec<_> = scores
                .iter()
                .filter(|s| best.confidence - s.confidence <= ambiguity_margin)
                .cloned()
                .collect();
            if candidates.len() > 1 {
                Discovery::Ambiguous { candidates }
            } else {
                Discovery::Identified {
                    emitter_id: best.emitter_id.clone(),
                    confidence: best.confidence,
                }
            }
        }
    };
    let mut provenance: Vec<_> = observation
        .observations
        .iter()
        .map(|o| o.provenance.clone())
        .collect();
    provenance.sort();
    provenance.dedup();
    Ok(CalibrationResult {
        code_kind: kind,
        discovery,
        provenance,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn obs(bits: &[bool]) -> EmitterObservation {
        EmitterObservation {
            observations: bits
                .iter()
                .enumerate()
                .map(|(i, b)| BitObservation {
                    frame_index: i,
                    observed: Some(*b),
                    confidence: 1.0,
                    provenance: "sim-camera-1".into(),
                })
                .collect(),
        }
    }

    #[test]
    fn binary_and_gray_decode_round_trip_and_serialize() {
        for kind in [CodeKind::Binary, CodeKind::Gray] {
            let frames = emitters(4, kind);
            let result = solve(kind, &frames, &obs(&frames[2].code), 0.8, 0.0).unwrap();
            assert!(
                matches!(result.discovery, Discovery::Identified { ref emitter_id, confidence } if emitter_id == "emitter-2" && confidence == 1.0)
            );
            assert_eq!(
                serde_json::from_str::<CalibrationResult>(&serde_json::to_string(&result).unwrap())
                    .unwrap(),
                result
            );
            assert_eq!(result.provenance, vec!["sim-camera-1"]);
        }
    }

    #[test]
    fn missing_or_noisy_bits_can_be_ambiguous_or_unknown() {
        let frames = emitters(4, CodeKind::Gray);
        let missing = EmitterObservation {
            observations: vec![BitObservation {
                frame_index: 0,
                observed: None,
                confidence: 1.0,
                provenance: "occluded".into(),
            }],
        };
        assert!(matches!(
            solve(CodeKind::Gray, &frames, &missing, 0.0, 0.0)
                .unwrap()
                .discovery,
            Discovery::Ambiguous { .. }
        ));
        assert_eq!(
            solve(CodeKind::Gray, &frames, &missing, 0.1, 0.0)
                .unwrap()
                .discovery,
            Discovery::Unknown
        );
        let noisy = EmitterObservation {
            observations: vec![BitObservation {
                frame_index: 0,
                observed: Some(true),
                confidence: 1.0,
                provenance: "sim-camera-2".into(),
            }],
        };
        assert!(matches!(
            solve(CodeKind::Gray, &frames, &noisy, 0.0, 0.5)
                .unwrap()
                .discovery,
            Discovery::Ambiguous { .. }
        ));
    }

    #[test]
    fn rejects_invalid_emitter_ids_and_frame_indices() {
        let frames = emitters(4, CodeKind::Gray);
        let good = obs(&frames[1].code);

        let mut duplicate_ids = frames.clone();
        duplicate_ids[1].emitter_id = duplicate_ids[0].emitter_id.clone();
        assert!(solve(CodeKind::Gray, &duplicate_ids, &good, 0.0, 0.0).is_err());

        let mut blank_id = frames.clone();
        blank_id[0].emitter_id = "  ".into();
        assert!(solve(CodeKind::Gray, &blank_id, &good, 0.0, 0.0).is_err());

        let mut out_of_range = good.clone();
        out_of_range.observations[0].frame_index = frames[0].code.len();
        assert!(solve(CodeKind::Gray, &frames, &out_of_range, 0.0, 0.0).is_err());

        let mut repeated = good.clone();
        repeated.observations[1].frame_index = 0;
        assert!(solve(CodeKind::Gray, &frames, &repeated, 0.0, 0.0).is_err());
    }
}
