// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Bounded uncertainty-aware observations for calibration experiments.
//!
//! This is a data/refinement primitive, not a camera reconstruction or device
//! identification algorithm. Values use caller-defined units and are combined
//! by inverse-variance weighting only when explicitly submitted by callers.

use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ObservationSource {
    Camera,
    Device,
    Human,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CalibrationObservation {
    pub source: ObservationSource,
    pub target: String,
    /// Caller-defined scalar value and its standard uncertainty in the same units.
    pub value: f64,
    pub standard_uncertainty: f64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Refinement {
    pub estimate: f64,
    /// Standard uncertainty of the weighted mean.
    pub standard_uncertainty: f64,
    pub observation_count: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RefinementError {
    Empty,
    InvalidObservation(usize),
    TargetMismatch,
}

/// Combine independent scalar observations of one target. This does not infer
/// independence, uncertainty, coordinate frames, or source reliability.
pub fn refine_scalar(
    observations: &[CalibrationObservation],
) -> Result<Refinement, RefinementError> {
    let first = observations.first().ok_or(RefinementError::Empty)?;
    let target = &first.target;
    let mut weighted_sum = 0.0;
    let mut total_weight = 0.0;
    for (index, observation) in observations.iter().enumerate() {
        if &observation.target != target {
            return Err(RefinementError::TargetMismatch);
        }
        let sigma = observation.standard_uncertainty;
        if !observation.value.is_finite() || !sigma.is_finite() || sigma <= 0.0 {
            return Err(RefinementError::InvalidObservation(index));
        }
        let weight = 1.0 / (sigma * sigma);
        weighted_sum += observation.value * weight;
        total_weight += weight;
    }
    let estimate = weighted_sum / total_weight;
    let standard_uncertainty = (1.0 / total_weight).sqrt();
    if !estimate.is_finite() || !standard_uncertainty.is_finite() {
        return Err(RefinementError::InvalidObservation(observations.len() - 1));
    }
    Ok(Refinement {
        estimate,
        standard_uncertainty,
        observation_count: observations.len(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn obs(
        source: ObservationSource,
        target: &str,
        value: f64,
        sigma: f64,
    ) -> CalibrationObservation {
        CalibrationObservation {
            source,
            target: target.into(),
            value,
            standard_uncertainty: sigma,
        }
    }

    #[test]
    fn combines_sources_by_inverse_variance_and_reduces_uncertainty() {
        let result = refine_scalar(&[
            obs(ObservationSource::Camera, "led-1.x", 10.0, 2.0),
            obs(ObservationSource::Device, "led-1.x", 14.0, 1.0),
            obs(ObservationSource::Human, "led-1.x", 12.0, 2.0),
        ])
        .unwrap();
        assert!((result.estimate - 13.0).abs() < 1e-12);
        assert!((result.standard_uncertainty - (2.0_f64 / 3.0).sqrt()).abs() < 1e-12);
        assert_eq!(result.observation_count, 3);
    }

    #[test]
    fn rejects_empty_invalid_and_mixed_target_inputs() {
        assert_eq!(refine_scalar(&[]), Err(RefinementError::Empty));
        assert_eq!(
            refine_scalar(&[obs(ObservationSource::Camera, "x", 1.0, 0.0)]),
            Err(RefinementError::InvalidObservation(0))
        );
        assert_eq!(
            refine_scalar(&[
                obs(ObservationSource::Camera, "x", 1.0, 1.0),
                obs(ObservationSource::Device, "y", 2.0, 1.0)
            ]),
            Err(RefinementError::TargetMismatch)
        );
    }

    #[test]
    fn rejects_non_finite_values() {
        assert_eq!(
            refine_scalar(&[obs(ObservationSource::Human, "x", f64::NAN, 1.0)]),
            Err(RefinementError::InvalidObservation(0))
        );
    }
}
