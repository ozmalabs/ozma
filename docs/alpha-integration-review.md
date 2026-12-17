# Alpha integration review and acceptance checklist

Reviewed 2026-12-12 at Ozma `1d7665c`. The [project plan](project-plan.md)
owns sequencing. This checklist breaks its work packages into reviewable
changes. The [execution record](plan-execution-status.md#december-12-integration-review)
captures local observations. No new release or hardware claims follow.

## R1 and M0. Reproduce the shipped combination

First reconcile the runtime, SDK and generated clients. The runtime gitlink
selects SDK `549db9b`, four commits beyond `v0.1.0-dev.12` in the commit graph.
Both advertise the same VERSION. A version-string check misses the difference.

- On clean checkout initialize only required submodules. Compare the SDK
  checkout to the gitlink and record full revisions, exact tag if any, schema
  and vector digests, compiler versions, dependency locks and generated outputs.
  Report an untagged development pin explicitly. Require a reviewed tag for
  release and inventory the dispatch, detection and Zigbee consumers before
  changing the pin. Preserve tests for the previous released combination.
- Compare runtime and OzmaOS contract inputs by path. Against SDK `0dfbc50`
  the portable-app prose and golden file match, but the schema differs around
  `value_digest` exclusions. Run the same valid and invalid operations through
  both validators before inferring a behavior change. The OzmaFS profile at
  `spec/prose/profiles/ozmafs.md` is absent from `549db9b`. Keep S1 provider
  experiments explicitly pinned to their own inputs.
- For W2 follow the [SDK delivery plan](https://github.com/ozmalabs/ozma-sdk/blob/86be6a6/docs/portable-app-roadmap.md)
  and [OzmaOS acceptance plan](https://github.com/ozmalabs/ozmaos/blob/e17baf4/docs/portable-core-delivery.md).
  Use the real Dashboard through authoring, package verification, grants,
  settings replay, log quotas, upgrades and uninstall on Core and Windows.
  Keep portable app identity separate from Fabric session authority.
- For R2 generate one external client from the reviewed controller OpenAPI
  projection. Diff operation IDs, errors, auth and response shapes. Replay a
  previous client before regenerating mobile bindings or removing legacy paths.

## F1, F2 and M1. Prove one ordinary session

Use two named endpoints, an authorized test application and normal Setup.
Preserve the permanent USB attachment. Start with the existing C4 fixture,
then repeat through the product UI.

| Step | Evidence and failure case |
|---|---|
| Preview | Bind target, principal, choices, expiry and observed capabilities. Confirm preview causes no routing or input. |
| Consent | Revalidate the reviewed alternative and target registration. Exercise refusal, ownership change and expiry. |
| Admission | Correlate plan, node decision, session and transport attempt. Lose the reply and retry the identical plan. Require one admitted session or an explicit unresolved outcome. |
| Presentation | Observe a decoded test frame at the receiver and an independent test action in the target application. Keep sink acknowledgement and each observed effect separate. |
| Recovery | Interrupt transport, revoke access and restart the controller separately. Verify cleanup, residuals and explicit reapproval where required. |

[Setup handlers](../controller/api.py) keep up to 256 candidate plans in a
process-local dictionary. Acceptance reuses a reviewed plan on retry. Test two
workers, restart between preview and accept, concurrent retries, expiry under
load and a full cache. First document single-worker behavior and a clear
re-preview path. For multi-worker support evaluate a bounded shared store with
per-principal quotas, atomic reservations, expiry and node-side deduplication.
Recheck authority on each attempt. Never reconstruct consent from telemetry.

Instrument preview to decision, decision to first decoded frame, first input
to observed application effect and disconnect to cleanup. Report p50/p95/p99,
timeouts, fallback count and missing observations by host and transport. Use
opaque correlation IDs and bounded retention. Exclude content, credentials
and raw input. Compare loopback, LAN and relay on the same fixture.

For F3 move the same window desktop to browser and back. Check instance,
unsaved state, old-sink teardown and focus independently. Pause on ambiguity
and restore the previous presentation when allowed. Test offline recovery
before pursuing workload migration.

## Controller and node boundaries

Keep Python as the operating controller while Rust nodes deliver native
effects. At review, [api.py](../controller/api.py) exceeded 16,000 lines.
Extract Setup first, behind the existing routes. Move validation and lifecycle
rules into testable services, inject clock, candidate store and node proxy,
and keep transport serialization in the router. Compare OpenAPI and request
traces before and after each extraction. Reuse existing identity and policy
checks. Repeat for media only when that boundary needs change.

Publish small shared fixtures for revisions, duplicate requests, cancellation,
authority loss and uncertain provider effects. Give each provider a capability
and evidence matrix. Test read-only discovery independently of mutations.
Keep the Python rollback paths until the existing cutover audit passes.
Evaluate Rust controller replacements per operation using shadow reads,
response parity, latency and rollback. Never replay live mutations in shadow.

## P4 and S3. Make media decisions measurable

Separate the dependency between S3 and P4 into independently testable steps.
S3 provides scoped catalog identity and freshness. P4 provides representation
offers and receiver measurements using a fixed asset. Join them only for
catalog playback. Start with delegated Jellyfin delivery and verify time to
first frame, audio drift, seek, resume and cleanup before native transcoding.

1. FFmpeg discovery compatibility is implemented in
   [ffmpeg_provider.py](../controller/routing/ffmpeg_provider.py). Captured
   listings cover two- through seven-position codec flags, two/three-position
   filter flags, headers, malformed and empty output, and an installed build.
   Inventory remains discovery evidence, not proof that every listed filter
   works. Before broadening support, capture a real build for each supported
   family and validate a selected transform with a short sample on the actual
   receiver.
2. Staged provider/principal generations are implemented in
   [JellyfinCatalogAdapter](../controller/jellyfin_catalog.py) and
   [MediaIndex](../controller/media_index.py). Pages are staged idempotently,
   expected item counts are checked, and publication atomically switches the
   complete view and marks missing items stale. Abandoned generations preserve
   the last complete view. Revocation updates sync status without erasing the
   prior snapshot. The optional controller poller verifies `/Users/Me` against
   the configured Jellyfin viewer; named-user API search is now wired to the
   configured principal scope. Live provider sync and deployed
   `MinDateLastSaved` overlap/outage behavior still need qualification.
3. Signed keyset pages are implemented with casefolded title ordering and
   cursors bound to principal scope, filters and snapshot revision. Prefix
   search uses the title range index and is the only mode exposed by the
   authenticated catalog API. Internal substring search still uses a leading
   wildcard and scans the scoped catalog, so API substring mode stays disabled
   until database work is bounded. Fixtures cover duplicates, escaped
   wildcards, Unicode, scope/filter binding and stale cursors.
4. The repeatable benchmark covers 1k, 10k and 100k synthetic records, with
   foreground searches during staged sync, query p95, estimated rows visited,
   stage/publish duration, peak RSS, page-size comparisons and process-restart
   recovery. Local synthetic results do not establish production targets.
   Set and verify page size, maximum query latency, full-scan cadence and
   catalog limits against deployed sizes before lifting operational bounds.

## D2, I1 and M2. Expand one verified provider at a time

Start with one allowlisted Home Assistant observation across reconnect and
rename. Then compare a single Zigbee observation across ZHA snapshots and
the [Ziggurat client](../ozma-zigbee/src/ziggurat_client.rs). Preserve
provider identity, unknown data and scope. Record protocol revision, frame
bounds and unsupported fields. Test replay, disconnect, corrupted snapshots,
counter continuity and restart using disposable fixtures. Keep coordinator
ownership, durable persistence, ZCL translation, live hardware readback and
restore as separate prerequisites for any migration claim.

Next combine a portable Dashboard, scoped media search and window handoff on
two hosts. Demonstrate disconnected operation, reconciliation and revocation.
Defer broader provider parity, native media replacement and managed operations
until their individual M2/M3 evidence exists.

## Development workflow

- Make controller dependency installation fail visibly in
  [CI](../.github/workflows/ci.yml). Replace suppressed install errors with
  a constrained required set and explicit optional profiles. Keep a tested
  Python version and lock per job. Give ignored suites an owner, reason and
  scheduled run with their dependencies.
- Move active routing tests out of the optional legacy Python job. Run
  `node --test web/session-candidates.test.mjs` alongside required session
  checks. Include matching runtime, SDK, workflow and fixture changes.
  Keep browser selection, native transport and live fallback evidence distinct.
- Publish a test inventory across workflows. Fail on zero selected tests for
  required paths. Ratchet Ruff, type checks and Clippy on changed shipping
  code while tracking existing findings separately. Keep rollback tests visible.
- Run fast contract and affected-unit checks first, native integration on
  relevant platforms, and full compatibility, recovery and lab suites on a
  schedule and before release. Share immutable fixtures and cache dependencies
  by toolchain, platform, SDK revision and lockfile. Track cold/warm duration,
  queue delay, redundant builds and flaky retries before dropping any checks.
- Keep one integration outcome per change. Track package ID, owner, dependency,
  target, command, expected effect, evidence level, residual and rollback in
  a machine-readable record. Generate status and blocked-work views from it.
  Distinguish fixture prerequisites from qualification dependencies and detect
  cycles at the operation level. Preserve the existing plan and report archive.
