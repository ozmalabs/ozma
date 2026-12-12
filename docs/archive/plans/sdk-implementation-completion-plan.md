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
| Core Setup and app handoff | Versioned draft for [C1](../../core-plan-contract-c1.md) plan, admission and effect feedback; instance, window and presentation identities alongside the existing Application Graph. | Separate two instances and rebinding; preserve legacy documents; reject stale/changed plans and out-of-scope alternatives; distinguish acknowledgement from observed effect. Verify C2 through the current Setup and node admission entry points. |
| Graph Control, incident response and Home Assistant | Executable Control and direct-owner incident cases; shared scoped entity observation records and fixtures. | Reject stale authority and prohibited fallback; preserve a recovery path; prove incident deduplication and ack/resolve/recurrence; distinguish unavailable, stale, missing and renamed entities across reconnect without disclosing private fields. Then qualify actual mesh ingestion and provider grants. |
| Network IR | Exercise a common read-only Linux and RouterOS evidence boundary before extracting the shared Network IR and device capability/deviation records. | Explain the declared display flow and blocked management flow with explicit evidence scope; return indeterminate on stale, absent or opaque critical evidence. Live reads and managed writes have separate acceptance gates. |
| Public HTTP | Publish a generated, versioned SDK OpenAPI snapshot from the controller's canonical generator. | Reproduce byte-for-byte from its named source; check drift and version provenance while preserving current routes. |
| MQTT | Draft bidirectional mapping and provider conformance limited to the first state/operation slice. | Exercise retained and duplicated events, direction and ownership, loop suppression, uncertainty and independent reporting. Record broker qualification separately. |
| Spatial presentation | Narrow world-coordinate sampling draft joining effect, frames and emitter bindings; keep device placement out of Widget IR. | Deterministic vectors cover units, interpolation, orientation/response, heterogeneous targets, and missing geometry. Real calibration needs measured device evidence. |
| Firmware C5b | Consume the existing SDK firmware composition and HAL contracts; build the smallest reusable feature on a named target. | Same declared observable result on host and board, with distinct incompatible/missing/denied cases. Record programming and recovery only when actually exercised on authorized hardware. |

## Qualification: `v0.1.0-dev.12`

The integration branch pins `608f725b5e8ae972baa03741bd6a935ab9ae1e2a`.
SDK core conformance (153 tests), TypeScript (21 tests and build), the SDK
release-floor check and runtime Buf lint/breaking checks passed. Runtime checks
passed for Core plan and Device/Display IR (14 tests), the unchanged signed
Device IR artifact, QUIC and Setup/scene integration (13 tests, 3 live tests
ignored), and the focused controller suites (40 tests, plus 15 selected Setup
proxy and application tests). The normal Setup handoff exercised decoded
picture and exclusive input using fixture I/O.

One successful [C4 live window trial](../../core-c4-handoff.md#live-native-focus-evidence)
with Chromium 159 in an isolated X11/network environment also exercised picture
and target-observed input in both handoff directions. Measured overlap gave a
0 ms observed gap in both directions. The run observed 66.9/78.4 ms from
browser keydown/keyup to the matching canvas and 97.7/103.2 ms from the return
receiver's input to the matching composite. The trial does not establish a p95
latency or physical display/USB evidence. Two launcher attempts before the
successful run failed during setup (a Chromium GPU crash and a fullscreen
timeout before providing Openbox's data/config paths).

The [isolated C6 mesh fixture](../../core-c6-offline.md#commands) also passed with
both bidirectional packet loss and carrier down/up. With the fixture's
four-second QUIC idle timeout, held input was released after about 4.14 s in
each run and both peer processes passed their recovery checks.

## Implemented draft slices

- Core: the SDK now defines portable plan, admission, and effective feedback
  records with checks against Setup and the Rust C1 fixture. A separate live
  identity document covers running instances, windows, and presentation bindings
  alongside the existing Application Graph. Runtime Setup currently selects
  `direct-native`; the node reports accepted input at the authorized target
  sink as acknowledgement. Trusted receiver picture and target-application
  input observers are still needed for verified effect outcomes.
- Network: both provider imports pass the same [offline flow fixture](../../network-flow-fixture-encoding.md)
  through the normal controller API; the SDK draft records the scoped finding
  and evidence coverage. A separate [Linux namespace lab](../../network-linux-flow-lab-evidence.md)
  independently verified one allowed datagram and one bounded management drop.
  RouterOS flow evidence, reviewed graph bindings, and NetworkDeviceSpec
  applicability are still required for stable publication.
- Graph: SDK Control and direct-owner incident cases are runnable. The Home
  Assistant observer can emit the scoped SDK draft record via
  `--format sdk-draft`, with schema-checked generation changes on reconnect.
  The runtime also has a local SQLite incident and scoped inbox slice with
  restart, retry and uncertain-delivery handling. Live mesh ingestion,
  authenticated observer and owner actions, recipient-bound paging, and
  production enforcement still require runtime evidence.
- HTTP: the SDK draft projects 15 reviewed operations from a pinned controller
  export. OpenAPI 3.1 validation, reproduction and TypeScript generation pass.
- MQTT: a draft mapping and runnable vectors cover one lighting power interface,
  including a reporting-only projection, retained/replayed messages and uncertain
  effects. Mosquitto loopback checks pass for retain handling, PUBACK versus
  delivery, and session replay. An Ozma adapter and broker ACL qualification are
  still needed.
- Spatial: the SDK draft samples a shared effect over heterogeneous emitter
  layouts. The optional Ozma witness feeds resolved positions from the nested
  frame resolver into the SDK oracle. Real geometry authority, distributed
  execution and physical calibration remain open.
- Firmware: the [BeagleBone Black Rev C ADC preflight](../../core-c5b-portable-conformance.md)
  has a reproducible cross-build, matching native and Cortex-A8 QEMU results,
  and a manifest validated against `dev.12`. Physical board proof is still open.

## Next SDK tag qualification

An isolated Ozma checkout against the SDK integration draft passes Buf and 72
focused Python app, display and routing checks. It exposed a firmware consumer
mismatch: the draft HAL schema adds explicit CAN frame-format information, but
the previous Rust codec rejects the field. The updated codec accepts both
formats, preserves the serialized shape of legacy requests, and uses explicit
frame format for new requests. Its 25 tests pass against both SDK revisions.
The wider candidate Rust run passed 255 tests with three optional tests
ignored. Update external HAL consumers before sending them explicitly formatted
requests; the released `dev.12` schema does not accept the new field. The
integration gitlink stays on `dev.12` until the new SDK is reviewed and tagged.

The integrated SDK ran 222 Core tests with the runtime mapping, spatial, and
separate repository-context provider witnesses enabled. The TypeScript build,
generator and package checks, 13 Node vectors, 47 other Python conformance
tests, the OpenAPI drift/validation checks, and three MQTT loopback checks also
passed.
