# Spatial RGB runtime bridge review

## Finding

The current APIs do not yet define a safe shared controller/Rust runtime or
lifecycle contract. The controller's `controller/rgb.py` `RGBEngine` is a
keyboard-specific evaluator: it owns a fixed ANSI TKL position map, uses
`wave_frame(t_ms, duration_ms, color_from, color_to)`, and returns colors keyed
by keyboard event code. `run_transition` owns a local asyncio clock and pushes
frames to an event queue. It has no graph/device identity or reusable binding
model.

The node's `ozma-node/src/rgb_graph.rs` API is independently spatial. A
`RgbCanvasLayout` contains devices and per-device LED points; each sample
transforms LED coordinates into a normalized 3D canvas position and evaluates
one `RgbCanvasEffect` at that position. Its phase is supplied as effect state,
not calculated from a shared clock. The controller's `/api/v1/node/rgb/graph/*`
client proxies layout/effect/frame operations; it does not adapt controller
`RGBEngine` effects into node effects.

The display IR in `controller/display_ir.py` is not a compatible binding
surface for this purpose. Its widget `DataBinding` binds a metric to a display
widget/value; it says nothing about spatial positions, effect identity, time,
or ownership/cancellation. Treating those bindings as RGB device bindings
would conflate unrelated contracts.

## Safe narrow scope

A future bridge can safely share only a pure evaluation contract after agreeing
on (1) a canonical coordinate frame and units, (2) a serializable effect
definition and position-to-color function, (3) a clock/phase authority, and
(4) lifecycle ownership for start, update, cancellation, and device removal.
Today the Rust sampler already demonstrates position-based sampling for
multiple devices, but that is not proof that the controller's continuous
keyboard wave effect or its lifecycle can be reused by that sampler.

The narrow executable proof supported now is Rust-local: sample one effect at
two explicit positions under two logical device bindings and assert that
identical positions yield identical colors while distinct positions can yield
different colors. This proves spatial sampling is independent of binding
identity, not cross-runtime compatibility or lifecycle integration.

## Conclusion

Do not implement a shared runtime/lifecycle bridge against these APIs yet.
Keep the controller transition runner and node graph sampler separate. First
specify the shared pure effect/clock contract; then add lifecycle integration
around an explicit owner rather than inferring it from display IR or the
controller's current queue runner.
