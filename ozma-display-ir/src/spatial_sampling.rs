// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Small adapter for evaluating a caller-defined continuous field at arbitrary
//! physical sample positions. Coordinates and evaluator semantics belong to
//! the caller; this module deliberately does not render or compose outputs.

/// A point in a caller-defined 3D coordinate frame (for example, millimetres).
pub type SpatialPoint3 = [f64; 3];

/// An evaluator for a target-independent effect at a continuous world point.
pub trait SpatialEvaluator {
    /// The evaluated value may be any application-defined sample payload.
    type Value;

    /// Evaluate the effect at `point` in the evaluator's documented frame.
    fn evaluate(&self, point: SpatialPoint3) -> Self::Value;
}

impl<F, V> SpatialEvaluator for F
where
    F: Fn(SpatialPoint3) -> V,
{
    type Value = V;

    fn evaluate(&self, point: SpatialPoint3) -> Self::Value {
        self(point)
    }
}

/// Evaluate one effect at each supplied position, preserving order and count.
///
/// No assumptions are made about spacing, topology, coordinate units, or the
/// returned payload. This is a sampling bridge, not a renderer or compositor.
pub fn sample_spatial<E: SpatialEvaluator>(
    evaluator: &E,
    positions: &[SpatialPoint3],
) -> Vec<E::Value> {
    positions
        .iter()
        .copied()
        .map(|point| evaluator.evaluate(point))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scalar_samples(points: &[SpatialPoint3]) -> Vec<f64> {
        sample_spatial(&|[x, y, z]: SpatialPoint3| x + 10.0 * y + 100.0 * z, points)
    }

    #[test]
    fn samples_irregular_line_positions_in_input_order() {
        let points = [[0.0, 0.0, 0.0], [0.25, 0.0, 0.0], [2.0, 0.0, 0.0]];
        assert_eq!(scalar_samples(&points), [0.0, 0.25, 2.0]);
    }

    #[test]
    fn samples_irregular_rectangle_positions_without_grid_assumptions() {
        let points = [[0.0, 0.0, 0.0], [4.0, 0.0, 0.0], [1.5, 2.0, 0.0]];
        assert_eq!(scalar_samples(&points), [0.0, 4.0, 21.5]);
    }

    #[test]
    fn samples_arbitrary_3d_points_and_generic_payloads() {
        let points = [[1.0, 2.0, 3.0], [-1.0, 0.5, 2.0]];
        let vectors = sample_spatial(&|[x, y, z]: SpatialPoint3| [x, y, z], &points);
        assert_eq!(vectors, points);
    }

    #[test]
    fn empty_positions_do_not_evaluate() {
        let values: Vec<u8> = sample_spatial(&|_: SpatialPoint3| panic!("must not evaluate"), &[]);
        assert!(values.is_empty());
    }
}
