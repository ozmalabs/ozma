# Spatial presentation IR gap analysis

## Existing contracts

- `ozma-display-ir/src/model.rs` defines lossless widget intent, bindings,
  domains, and source/assets. It is presentation content, not physical geometry.
- `ozma-display-ir/src/scene.rs` defines `PhysicalScene`, with 2D scene objects
  and spatial grouping. It does not bind those objects to world-frame IDs or
  describe 3D sample coordinates.
- `ozma-display-ir/src/effects.rs` provides declarative modifiers and shader
  passes. These can express visual transformations, but do not define a
  target-independent spatial field or emitter response.
- `ozma-display-ir/src/application_graph.rs` models applications/windows and
  logical display targets; it does not represent physical emitter placement.
- `ozma-node/src/display_driver_ir.rs` owns node-side display-driver topology,
  pixel bindings, `WorldObject3d`, `WorldDeviceEdge`, and frame edges. This is
  the closest existing home for physical emitter geometry and output mapping.

The existing split is useful: keep visual intent/effects in Display IR, physical
placement in the world model, and hardware addressing in device/display edges.
Avoid adding device categories or physical placements to `WidgetIR`.

## Identified sampling gap

No current contract connects a target-independent effect value at a continuous
world coordinate to a physical emitter sample. In particular, the display IR
does not specify coordinate units/frame, interpolation semantics, or how a
physical emitter's orientation and beam response shape samples. Existing node
diffusion helpers are simulation utilities rather than a general effect-binding
contract. Stage 3 should define the narrow bridge between an effect evaluator,
world coordinates/frame resolution, and emitter/device bindings, then test a
single effect against heterogeneous target geometries.

## Scope and evidence

This is repository/code-contract inventory only; it makes no claim of hardware
sampling accuracy or cross-device execution. Revisit the gap after Stage 1's
frame transform and optical behavior are covered by executable tests.
