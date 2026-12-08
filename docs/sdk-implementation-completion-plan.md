# SDK implementation completion plan

The first Core milestone is one reviewed Setup plan carried through target-local
admission to verified picture and input. Continue that runtime path while
qualifying the portable contracts below. Publish draft encodings when an
implementation exercises them; advance support claims only when the applicable
provider and hardware acceptance gates pass.

## Baselines and delivery order

1. Qualify SDK `v0.1.0-dev.12` against Ozma. Preserve existing session clients,
   legacy documents and original signed fixtures. Record the pinned revision,
   generated binding and descriptor checks, and focused runtime regressions.
2. In parallel, develop new SDK drafts from SDK `main` at `f5a6d27`. That base
   already contains the unreleased OzmaFS, scoped-open and repository-context
   work. Keep the runtime pinned to the released SDK until a new tag is qualified.
3. Integrate the drafts, register any new schema identities, link the profile
   index, and run the independent SDK suites. Re-run consumer checks for each
   boundary and record what remains fixture-only.
4. For publication, obtain a reviewed SDK release, advance its Protobuf floor
   as required, then qualify the matching Ozma gitlink update and public
   documentation as described in the [Core release plan](core-build-integration-plan.md#c7--release-the-sdk-and-update-ozmash-and-ozmadev).

## Work packages and exit criteria

| Work package | Deliverable | Exit evidence |
|---|---|---|
| Core Setup and app handoff | Versioned draft for [C1](core-plan-contract-c1.md) plan, admission and effect feedback; instance, window and presentation identities alongside the existing Application Graph. | Separate two instances and rebinding; preserve legacy documents; reject stale/changed plans and out-of-scope alternatives; distinguish acknowledgement from observed effect. Verify C2 through the current Setup and node admission entry points. |
| Graph Control, incident response and Home Assistant | Executable Control and direct-owner incident cases; shared scoped entity observation records and fixtures. | Reject stale authority and prohibited fallback; preserve a recovery path; prove incident deduplication and ack/resolve/recurrence; distinguish unavailable, stale, missing and renamed entities across reconnect without disclosing private fields. Then qualify actual mesh ingestion and provider grants. |
| Network IR | Exercise a common read-only Linux and RouterOS evidence boundary before extracting the shared Network IR and device capability/deviation records. | Explain the declared display flow and blocked management flow with explicit evidence scope; return indeterminate on stale, absent or opaque critical evidence. Live reads and managed writes have separate acceptance gates. |
| Public HTTP | Publish a generated, versioned SDK OpenAPI snapshot from the controller's canonical generator. | Reproduce byte-for-byte from its named source; check drift and version provenance while preserving current routes. |
| MQTT | Draft bidirectional mapping and provider conformance limited to the first state/operation slice. | Exercise retained and duplicated events, direction and ownership, loop suppression, uncertainty and independent reporting. Record broker qualification separately. |
| Spatial presentation | Narrow world-coordinate sampling draft joining effect, frames and emitter bindings; keep device placement out of Widget IR. | Deterministic vectors cover units, interpolation, orientation/response, heterogeneous targets, and missing geometry. Real calibration needs measured device evidence. |
| Firmware C5b | Consume the existing SDK firmware composition and HAL contracts; build the smallest reusable feature on a named target. | Same declared observable result on host and board, with distinct incompatible/missing/denied cases. Record programming and recovery only when actually exercised on authorized hardware. |
