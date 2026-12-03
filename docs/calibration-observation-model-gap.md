# Calibration observation/refinement boundary

`ozma-node::calibration_observation` provides a small reusable scalar
observation model. Each observation records a caller-provided target, a
camera/device/human source label, a value, and a standard uncertainty. The
`refine_scalar` function combines observations for one target with
inverse-variance weighting and returns the weighted estimate and standard
uncertainty.

This is a bounded mathematical primitive, not a calibration wizard upgrade or
spatial reconstruction system. Callers must provide finite values, positive
uncertainties in the same units, and observations they consider independent.
The module does not validate source quality, infer uncertainty, resolve
coordinate frames, identify devices, or model correlations/outliers. It does
not claim that the existing camera wizard's centroid samples or human answers
are calibrated measurements.

## SignalRGB evidence boundary

The importer coverage and limitation statement in
[`display-platform/README.md`](display-platform/README.md#signalrgb-import-boundary)
remains applicable: repository tests use inline representative payloads, not
captured SignalRGB files. No verified public fixture source was identified for
this change, so no fixture is added. Native configuration compatibility,
arbitrary export support, and theme execution remain unverified/unsupported;
shader content is data and is never executed.
