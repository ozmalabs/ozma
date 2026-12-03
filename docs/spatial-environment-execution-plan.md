# Spatial Environment, Device Geometry, and Distributed Presentation — Execution Plan

## Goal and constraints

Implement persistent, general physical-world descriptions and capability-driven spatial presentation in Ozma. Device categories are data, not architectural boundaries. Preserve the existing `WorldObject3d`/`WorldFrameEdge`, Device IR, display IR and application/presentation abstractions; extend them instead of creating a parallel RGB system. Keep geometry, logical addressing, execution placement and presentation bindings distinct. Do not claim physical validation without hardware evidence.

## Baseline recovered

- Commits `edbeb46e6` and `6ff15acc1` introduced composable keycap/device geometry and optical diffusion.
- `b809fb323`, `33827cda6`, and `0098d7d2f` moved geometry into general world objects and introduced hierarchical/cross-system frame edges.
- `docs/spatial-presentation-ir-gap-analysis.md` inventories the present Display IR/world model boundary and finds no continuous-world-coordinate effect-to-emitter sampling contract.
- `docs/spatial-overlay-boundary.md` and the `SceneReceiver` replacement test show overlay revisions can replace/clear presentation state, but do not provide a general effect/lifecycle owner.
- `docs/calibration-observation-model-gap.md` finds the existing calibration wizard lacks explicit uncertainty/provenance semantics.
- `docs/device-ir-stage5-audit.md` distinguishes the Q3 Max software profile from verified device facts; no primary hardware evidence or physical validation is present.
- `docs/display-platform/README.md` describes SignalRGB importer preservation of raw JSON/unknown fields and HTML metadata/shader extraction, not execution or verified native config compatibility.
- `origin/main` currently includes these implementations. The controller has older RGB graph/importer surfaces, which must be assessed for reuse rather than treated as the canonical model.
- Known code gap: frame transforms are translation plus Euler rotation without scale/parent orientation semantics; diffusion currently needed orientation/beam handling. General world state persistence, confidence/provenance, calibration observations, and cross-device continuous presentation need acceptance-level proof.
- Main repository working tree has unrelated uncommitted edits; do not touch or clean them.
- Integration target was the current `origin/main` tip, not the older base from which the recovered spatial commits were authored. During merge review, unrelated historical changes were detected in hardware/audio parity files and explicitly kept at their current `origin/main` versions.

## Stages

### 0. Recovery and baseline verification
**Work:** inventory relevant commits, schemas, APIs, importer formats, tests, and execution-status docs. Establish toolchain/build availability and record unavailable physical tests.
**Acceptance:** concise inventory with source-of-truth files, known defects, and runnable command list; no unrelated worktree changes.

### 1. General geometry and optical math
**Work:** correct pose/frame composition for arbitrary XYZ rotations; make emitter direction and beam characteristics affect illumination; add bounded/defined handling for invalid vectors, zero-distance samples, and finite numeric inputs. Keep logical emitter-to-device mapping separate.
**Acceptance:** tests for nested rotated frames, orientation-aware emitter positions/normals, beam direction/angle, zero-distance behavior and stable edge resolution. Optical tests demonstrate computed samples, not schema-only coverage.

### 2. World model integrity and evidence
**Work:** represent observed/inferred/assumed values with provenance, confidence and uncertainty; validate graph uniqueness/cycles/parent references; persist installation placements independently of catalogue descriptions. Reuse current world graph/controller storage if fit.
**Acceptance:** round-trip and update tests; unknowns remain unknown; changing placement does not mutate catalogue geometry; conflicting/cyclic graphs fail clearly.

### 3. Spatial sampling and presentation execution
**Work:** bind arbitrary physical emitters/surfaces to existing display IR; provide continuous-coordinate sampling/interpolation and composition/lifecycle hooks using existing presentation IR, not a new renderer. Keep rendering target-specific and support local evaluation or sampled/native execution.
**Acceptance:** heterogeneous virtual targets (line, irregular keyboard, rectangle, 3D emitters) consume one effect definition; repositioning changes samples without editing the effect; overlay expiry restores underlying state.

### 4. Discovery and calibration observations
**Work:** model camera, device and human measurements as observations; implement a simulation/reference flow for matching known device capabilities and emitter patterns; retain confidence and incrementally refine placement. Investigate actual supported SignalRGB configuration/effect formats and import representative fixtures without asserting unsupported semantics.
**Acceptance:** deterministic simulated multi-view/Gray-code or binary-pattern calibration; ambiguous identical devices remain ambiguous until discriminating observation; representative real config fixtures and documented import coverage/limitations.

### 5. Device IR and execution placement
**Work:** reconcile Q3 Max/device description with generic Device IR and existing build/artifact lifecycle. Verify MCU/peripheral/radio/power/recovery facts from sources; model capabilities declaratively. No QMK runtime assumption. Reuse target-specific compilers/programmers and mesh resource grants.
**Acceptance:** validated hardware description fixture, capability/resource checks and build artifact lifecycle test; unsupported concurrent links/recovery remain explicitly unclaimed.

### 6. End-to-end intent scenarios
**Work:** implement demonstrations on shared primitives: volume overlay with timeout/resume; event-driven door notification; desk-wide continuous spatial effect; small continuous-coordinate Breakout with independent encoder interaction and multiple presentation bindings.
**Acceptance:** tests/simulations prove no category-specific integration, state/application survives binding changes, encoder routing is independent, low-resolution targets interpolate subpixel intensity. Physical acceptance remains open unless hardware tested.

### 7. Compatibility, evidence, and release hygiene
**Work:** document intent parity vs SignalRGB/OpenRGB/WLED/xLights/LedFx, import coverage, security/power constraints, evidence and remaining gaps. Update implementation/status documents and commit coherent work through existing branch workflow.
**Acceptance:** tests and docs agree; no parity claims beyond verified behaviors; build/clippy where toolchain allows; worktree clean and commits scoped.

## Dependency order and parallelism

Stages 0–1 are prerequisites. Stages 2–5 can proceed independently after interfaces are inventoried, but must avoid overlapping files and reconcile before stage 6. Stage 7 follows all implementation. Agents must use separate worktrees and report commits/tests; integration owner reviews each diff before cherry-pick. Do not delete any pre-existing worktree or discard pre-existing WIP.

## Plan review

- **Dependency review:** world integrity (2) and presentation (3) depend on the math/API baseline (1); calibration (4) consumes both the world model and capability descriptions; end-to-end scenarios (6) consume stages 2–5. Order is valid.
- **Scope review:** the full request exceeds one safe implementation slice. Each stage has executable acceptance, allowing useful progress without pretending unavailable physical tests passed.
- **Architecture review:** explicitly reuses World Model, Device IR, Display IR, and existing app/presentation IR; avoids keyboard/mouse silos and does not make one renderer/compiler mandatory.
- **Risk review:** current in-memory API and lack of persistent environment storage may require a separate backend choice. Prefer existing controller/world storage; ask only if no suitable persistence primitive exists. Import compatibility requires actual representative fixtures.
- **Concurrency review:** independent tracks (world/evidence, presentation, calibration/import, hardware description) can be delegated in isolated worktrees after inventory. Shared schema/API changes require owner integration.

## Execution status

- Status note: implementation slices below are integrated on this branch from current `origin/main`; this does not claim full acceptance. Fresh test results and blocked checks are stated explicitly.
- Stage 0: recovered and documented in `docs/spatial-environment-baseline.md` (commit `4feb5a59e`).
- Stage 1 — implemented and previously verified: geometry/frame transform and oriented-emitter work is present (`de88416f5`, `566cc3aab`, `cf9b5bb68`; subsequent geometry integration commit `0098d7d2f`). Earlier focused tests passed (5/5); full `ozma-node` lib suite reported 1193 passed, 2 unrelated config/registration failures, 17 ignored. These results are historical, not freshly rerun on this final combined branch.
- Stage 2 — partial: `try_resolve_frame_origin_mm` validates duplicate IDs/parents, cycles, depth and finite transforms; the frame-edge POST validates the whole candidate graph before persisting it and returns 400 without changing memory or disk on failure (`frame_edge_upsert_rejects_invalid_candidate_atomically`). Node-side edges now persist atomically as JSON at `OZMA_WORLD_FRAME_EDGES_PATH` or `$OZMA_NODE_CONFIG_DIR/world-frame-edges.json`, with restart/save-failure tests. `display_driver_ir::tests` pass 10/10 on `main`. Evidence remains a validated primitive, not attached to individual facts; unreadable store currently starts empty, and durable multi-writer conflict handling/permissions need review.
- Stage 3 — partial: generic `ozma-display-ir::spatial_sampling` applies a caller evaluator to arbitrary 3D points. Rust RGB sampler has a heterogeneous-layout regression test, but this exact test is not yet verified here. Overlay replacement test passes on earlier integration. No shared controller-to-node distributed effect binding/lifecycle bridge exists; effect composition, expiry/restore and native execution remain open. See `docs/spatial-rgb-runtime-bridge-review.md`.
- Stage 4 — partial: scalar uncertainty-aware observation refinement and a simulated binary/Gray-code emitter-identification solver are implemented. The solver rejects blank or duplicate emitter IDs, unequal code widths, and duplicate or out-of-range observation frame indices (`calibration_sim::tests` 4/4). Simulations do not establish real camera/device/human observation coverage, multi-view physical calibration, representative captured SignalRGB configuration compatibility, or physical validation. SignalRGB tests are synthetic; limits are in `docs/calibration-observation-model-gap.md` and `tests/fixtures/display_imports/README.signalrgb.md`.
- Stage 5 — partial/unverified: Device IR and RGB parity/evidence limits are documented in `docs/device-ir-evidence-and-parity.md` (`38e05ef2`). Hardware facts, actual capability/resource checks and artifact lifecycle acceptance remain unverified; Q3 Max claims and physical validation remain open.
- Stage 6 — partial: scenario simulations cover overlay resource-wait/presentation/clear and independent application presentation IDs. A fixture correction now sets the `window_id` consumed by `ApplicationGraph::move_window`; targeted `ozma-display-ir` scenario tests passed 2/2. These do not implement volume timeout/resume, door notification, continuous desk effects or Breakout with independent encoder routing and multiple presentation targets.
- Stage 7 — partial: evidence and parity limitations are documented in `docs/spatial-rgb-runtime-bridge-review.md` (`6278a4a47`), `docs/device-ir-evidence-and-parity.md` (`38e05ef2`), and the SignalRGB fixture README (`986534672`). These documents record boundaries, not completed compatibility or release acceptance.
- Outstanding cross-stage gaps: attach evidence to individual world facts and define durable-store error/recovery/conflict behavior; distributed runtime bridge from shared effects to remote/native targets; lifecycle/expiry/restore behavior; harden calibration inputs; full volume/door/desk/Breakout scenario acceptance; verified hardware facts and physical testing. No physical acceptance is claimed.
- Stage 2 additional evidence: atomic replacement is implemented, but malformed persisted JSON is silently treated as empty and path security/ownership needs follow-up; field-level evidence attachment and multi-writer conflict policy remain unimplemented.
- Stage 3: the bridge review confirms that the controller RGB loop, node sampler and Display IR bindings do not yet share a distributed effect/lifecycle contract.
- Stage 4: calibration primitives preserve explicit unknown/ambiguous results and validate solver inputs; real observations remain required.
- Stage 5: evidence audit in `docs/device-ir-stage5-audit.md`; Q3 Max claims remain unverified and physical validation is open.
- Verification for this combined branch (`581bbd549` plus test fixes): `display_driver_ir::tests` 9/9, `ozma-display-ir` `spatial_sampling` 4/4, and the `rgb_graph` heterogeneous-layout, `calibration_observation`, `calibration_sim` and `scenario_simulation` targets pass. The fixes annotated closure argument types in the sampling tests and pointed the depth-limit test at the deepest frame of its chain.
- Stage 7: importer/evidence boundaries documented; representative captured SignalRGB fixtures and physical/hardware acceptance remain open.
