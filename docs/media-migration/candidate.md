# Isolated media contract candidate (reviewed-input derivation)

This note records an isolated candidate prepared from one observed snapshot of
the integrated working tree. It does not overwrite generated artifacts,
sign-offs, or contract outputs in the repository, and it makes no commit,
approval, cutover, live-provider, or network claim. The candidate is produced
only under a fresh temporary output directory.

## Reproducible command

```sh
OUT="$(mktemp -d "${TMPDIR:-/tmp}/media-contract-candidate.XXXXXX")"
../ozma/.venv/bin/python scripts/prepare_media_contract.py \
  --out "$OUT" \
  --as-of 2026-12-24 \
  --recapture-m0 \
  --media-abi16-candidate
```

Use a fresh `mktemp -d` path for every run; do not delete or overwrite earlier
candidate outputs. `--out` must be outside the repository and absent or empty.

Options:

- `--media-abi16-candidate` invokes the generator's candidate-only
  `manifest_gen.py --cap media --media-abi16-candidate --out <temp-empty-dir>`
  in the isolated copies and captures candidate **core + media** artifacts
  together (`capabilities/core/*`, `capabilities/media/*`, `index.json`,
  `local-policy.json`); the default repository ABI is unchanged.
- `--recapture-m0` runs `capture.py` and `capture.py --check` inside each
  isolated candidate copy before manifest generation, so the generated
  candidate indexes/provenance use the recaptured candidate fixtures.
- `--receiver-device-id` (default `ozma-candidate-kodi-receiver`) is the
  synthetic `OZMA_MEDIA_KODI_DEVICE_ID` used only in the opt-in receiver
  workdir; all ambient media/Kodi/provider env vars are stripped.

Outputs below `$OUT`: `report.json` / `report.md`, `candidate/` (default),
`candidate/opt-in/` (conditional receiver), `candidate/recaptured-m0/`
(`default` and `opt-in`), `candidate/patches/`, and command logs under
`logs/`, `logs/opt-in/`, `logs/recapture-<variant>/`.

## Verified snapshot and source hashes

Verified run generated at `2026-12-24T03:28:52.317319+00:00` (as-of
`2026-12-24`). The snapshot was pinned at run start; a 379-file controller
inventory hash was computed from those exact bytes:

| Item | Observed value |
|---|---|
| Git HEAD | `74ecd54ca63182e8124352dd22a2689365e53ea3` |
| Controller inventory (`controller/**/*.py`, 379 files) | `73c6ad72ec0253fe5f39d6c7b5067f02d18121cf4cf88f485955b7e7935ba8c0` |
| Default candidate A3 inventory | `73c6ad72ec0253fe5f39d6c7b5067f02d18121cf4cf88f485955b7e7935ba8c0` |
| Opt-in candidate A3 inventory | `73c6ad72ec0253fe5f39d6c7b5067f02d18121cf4cf88f485955b7e7935ba8c0` |
| Source `controller/api.py` | `b397d4a8aa5f71c0c943646f6fdf8ffa0788da450454c3c4eaacdb4643d42f9f` |
| Source `controller/graphql_api.py` | `3c66d80e14f48513968fc0d1652807e3aa0bc7ea18d026fe4aca2a7fdf444662` |
| Source `controller/gql/subscriptions.py` | `3f64168abd66fcaa4cebc80b23dff9dc481ecc8471d52d03946518073d598e81` |
| Source `controller/media_playback_config.py` | `3b56c4e1ca7fb99a0662abc666643618cb8471d83a5456d94cc74d6c7e9fb32d` |
| Source `controller/media_receiver_api.py` | `bd820bcafa035835a644bfc8a92734463869a11be1ac8aef8def0065c9d37197` |
| Source `controller/media_receiver_owner.py` | `2ef3d940932696bed7d80b0725d03d2791e6ca695f0c68decfe6e42f1b59424d` |
| Source `controller/media_playback.py` | `94f1793d6a6a645564597cf01cd697ec2bf28488b47d06fd7fc167d1cd77266c` |
| Source `controller/media_playback_sqlite.py` | `3ae20fa001d203f0656ad12858b42fb823583da9e5f994e741c542fc7dfc7162` |
| Source `controller/media_discovery_config.py` | `2ef1a39cb4642989736f568fb59b90b0b79a127c2a3c46843490b608116ff267` |
| Source `controller/media_hls_jobs.py` | `333f87956349cf9303f8776e929298742a803bf37181751cccc8aefc95161be5` |
| Source M0 `capture.py` | `474ef97b9b8b69b28692901d97f3a6ade5f573873583887fff474cfedb516458` |
| Source M0 `README.md` | `2b7e551d7df8cdd13d2dd7652ca767c4ba36e03bdaa54b9b6d1d91aab3c61bec` |
| Source `manifest_gen.py` | `e56e90ca9367ba5fa659f7fe13371352a5d8e7c97207eb226cfb03798f69adc7` |
| Source `capability_map.py` | `efd5542ae44d23de3c35c2c5432bf7996571bbaecfd805a0f1d2d712f5ab5969` |
| Existing repo `capabilities/media/fixtures/PROVENANCE.json` | `14240e385194b35b5d6172a8523666133c9765b05f68682e30c8dea59b42c4cc` |
| Existing repo `capabilities/media/manifest.json` | `185b2ca413594fd92856b73312bcb4ba6ba8879ef8c719a31668cd3662996ae5` |
| Existing repo `capabilities/media/SIGNOFF.md` | `e0d7fbef626b6a753386679bd30a2069d03cc3a9f79715bd96c9710f61718980` |

At the time this note was refreshed, the working-tree controller inventory was
recomputed and matched the run snapshot exactly (`73c6ad72...`, 379 files; 0
changed, added, or removed controller files). This snapshot includes the final
GraphQL bridge edits in `controller/graphql_api.py` and
`controller/gql/subscriptions.py`. The GraphQL bridge or other controller edits
made after this snapshot change the inventory hash; rerun into a fresh
`mktemp` directory and refresh this note rather than reusing earlier output.

## Included modules

`media_playback_config.py` and `media_receiver_api.py` are present in this
snapshot and included as explicit candidate reviewed-input module rows in the
isolated copy only (no repo A3 table edited):

| Module | Candidate owner | Source |
|---|---|---|
| `media_playback_config.py` | `media` | explicit candidate review |
| `media_receiver_api.py` | `media` | explicit candidate review |
| `core_node_http` | `core` | explicit candidate review |
| `media_owner_trace` | `media` | explicit candidate review |
| `media_playback` | `media` | explicit candidate review |
| `media_playback_sqlite` | `media` | explicit candidate review |
| `media_receiver_owner` | `media` | explicit candidate review |
| `media_discovery_config.py` | `media` | explicit candidate review: media-owned Seerr discovery settings and principal binding |
| `media_hls_jobs.py` | `media` | explicit candidate review: media-owned asynchronous HLS preparation job queue |

Both receiver modules were present (`receiver_modules.all_present=true`,
`final_run_required=false`) and no module rows were unresolved
(`unresolved_missing_modules=[]`). If either receiver module is absent, the
script reports `final_run_required=true` with the missing names and skips
opt-in capture (`not_run_missing_modules`) while still producing the default
candidate.

## Default vs opt-in receiver scopes

Default runs with all `OZMA_MEDIA_*` / Kodi / provider env stripped. Opt-in
runs in a separate workdir with synthetic
`OZMA_MEDIA_KODI_DEVICE_ID=ozma-candidate-kodi-receiver`; no provider/network
calls were made. Because `ownership_map.py` at this snapshot statically scanned
`media_receiver_api.py` even with env unset, the candidate applies and saves an
isolated-only patch
`candidate/patches/ownership_map.conditional_receiver.patch` skipping that
route file when the env var is unset (repo generator untouched). This keeps
the default and opt-in route sets distinct:

| Route | Default candidate | Opt-in scope | Opt-in route ID | Opt-in handler / location |
|---|---|---|---|---|
| `GET /api/v1/media/receiver` | absent | `read` | `media.receiver.read` | `receiver_info` / `controller/media_receiver_api.py:528` |
| `POST /api/v1/media/receiver/play` | absent | `write` | `media.receiver.play.write` | `receiver_play` / `controller/media_receiver_api.py:536` |
| `POST /api/v1/media/receiver/control` | absent | `write` | `media.receiver.control.write` | `receiver_control` / `controller/media_receiver_api.py:611` |

Default manifest has **133** routes, adding the five playback/HLS routes:

| Route | Scope | Handler | Location |
|---|---|---|---|
| `GET /api/v1/media/continue-watching` | `read` | `list_media_continue_watching` | `controller/api.py:3428` |
| `GET /api/v1/media/hls-jobs/{job_id}` | `read` | `get_media_hls_job` | `controller/api.py:3689` |
| `GET /api/v1/media/playback` | `read` | `read_media_playback_session` | `controller/api.py:3378` |
| `POST /api/v1/media/playback/open` | `write` | `open_media_playback_session` | `controller/api.py:3230` |
| `POST /api/v1/media/playback/event` | `write` | `record_media_playback_event` | `controller/api.py:3310` |

All five new routes are present with matching scope and handler. Opt-in
manifest has **136** routes = default 133 + the 3 receiver routes. Its
route-scope delta from the previous manifest is the 5 playback/HLS routes + 3
receiver routes. Legacy `/play`, `/control`, and `/offers/{offer_id}/play`
retain `write` in both candidates.

## Candidate core + media artifacts and counts

`--media-abi16-candidate` generated both `core` and `media` into one isolated
empty directory, then merged them into the candidate's `capabilities/`. Each
candidate `capabilities/index.json` lists `["core", "media"]`; core+media
outputs are captured together:

| Candidate | Core routes/ops/issues | Media routes/ops/issues | Combined routes/ops/issues | Contract |
|---|---|---|---|---|
| Default | `68 / 78 / 3` | `133 / 135 / 12` | `201 / 213 / 15` | manifest ABI `1.6`, core ABI `1.6`, contract.md ABI `1.6` |
| Receiver opt-in | `68 / 78 / 3` | `136 / 138 / 12` | `204 / 216 / 15` | manifest ABI `1.6`, core ABI `1.6`, contract.md ABI `1.6` |

Core generator issues (3) are unmapped A2 edges:
`core -> home-iot rpc state.nodes.get`, `core -> media rpc state.nodes.get`,
and `core -> msp-it rpc state.nodes.get`. Media issues (12) are the open
issues listed below. Combined issues are 15.

Candidate output hashes from this run:

| Candidate output | Default | Opt-in |
|---|---|---|
| `docs/controller-migration/openapi-working-tree.json` | `705b709625d04a868997a98f65471a9e0479b2f9df0e0dc56c13454111390201` | `6978e81aa6ddc110ac8b0fa02a2a21b0e19a071d391fd67465e871259c1915ed` |
| `docs/controller-migration/ownership-map.json` | `36dde9643186dd9ca364684bcd1988a6cd5b98c5f323ad12dfc4b51c1bd72354` | `154c981ba7b676b9581dec5e5509904145913bfc0aaad2aa18cf41c76fcd3b56` |
| `docs/controller-migration/ownership-map.md` | `1d52016ea63e67ea3ecf1d09063340b475b8d889d42de1b6391de3b4ecb32fd1` | `17a07bd8b095c55248777f1cda3a142435737e0a9d21ca9abcd265f87825ec20` |
| `docs/controller-migration/capability-map.json` | `6398f6e49ab79eaa02879be3fea1eb88f5646cb2bf4dd435395c2f2e2835b2a4` | `6e0a4e2592c526b7fbd266e54eb42e19f1e198ed7f312bc88c77c44c772935a6` |
| `docs/controller-migration/capability-map.md` | `71ccd0152cdfe143b86a738291b25f9f1344ca8ad15a82f06d2ed2a4c768b11d` | `dee12c351286705c2a53676577b196b27f5c58df5aebfbde0798fd54a0e70a63` |
| `docs/controller-migration/callback-graph.json` | `42e8c9c725d0bca3d646518a49dff461d932d42888cf9740506c9c8a9b02193c` | `1aef3696692b17f11e5453be3b68e1fbae77fa98ef326585f769ec59b4a8c6a9` |
| `docs/controller-migration/callback-graph.md` | `17562b9c8d34461165dcbd10732d30c2ac6bc2b1ca64f580e1b8e8cdeb63b760` | `17562b9c8d34461165dcbd10732d30c2ac6bc2b1ca64f580e1b8e8cdeb63b760` |
| `capabilities/media/manifest.json` | `7bcbdcbcd7dc6c96bf34acae8aa8e54549bd9dfacefc909e1e905400fd9d987e` | `c9cb3b49d8bd82613fe5de99d5d09854fdb0d83d80e0055d85816a6abd26bffa` |
| `capabilities/media/contract.md` | `22f4ab72ccf3d989771532cafdaa62e1219c092a936433c2177e0fdcdc98cb2e` | `fecb2a6d0954149062a4dc9ce0551237f9622d1eabf7ea718277d46923cc3b1c` |
| `capabilities/media/contract.schema.json` | `0ecb550943324729e0ddec4863d00283595c610f3018ece4f7002d7a6591dfa8` | `ab0ad47c7e92dfbfc5a40844a8a5da1c1d57fa5d84ccd84fcc882efd6d64461a` |
| `capabilities/media/inventory.json` | `12b4f9494fda4bdf0cc4ba05ac98f00585da9c8560f285882aaf799c7080ee0b` | `525829725959bd2047f608f14d872d1b4bace23c3cc9a3d26d7b632cc9a8b25a` |
| `capabilities/media/fixtures/PROVENANCE.json` | `3b86db68d6d475581e6fe01f067f4c5b2ef25c2000e74990d393e317f8d24632` | `84ea2d1573890ccc8eac316af71b90bc714a01353f5184eaf3ac389a9a5a5893` |
| `capabilities/index.json` | `6959d0bd014971707ddc28bcdbd2000328bcbf413f93a47a71df31fe9b18f3af` | `744f73ccf48706e0c9a7f8a628c0e3494b2da307e6f758475cf79ef97a23af74` |
| `capabilities/core/core.json` | `efd26deaa2905c6a3e62b2652b6c15691ff277ad4ef2a941e0aca1f0d1895bd2` | `efd26deaa2905c6a3e62b2652b6c15691ff277ad4ef2a941e0aca1f0d1895bd2` |
| `capabilities/core/contract.md` | `edd8e7ff1fd3a2d51e4230ecf6566c522e38eb5e0e6704a8324e8e8841699e16` | `edd8e7ff1fd3a2d51e4230ecf6566c522e38eb5e0e6704a8324e8e8841699e16` |
| `capabilities/core/contract.schema.json` | `6c794b605bcaadac5ffb91d38c4e912dc4ee721cec31f3ca80218a08282d409d` | `6c794b605bcaadac5ffb91d38c4e912dc4ee721cec31f3ca80218a08282d409d` |

## M0 provenance and isolated recapture

Without `--recapture-m0`, the candidate copies all 14 current M0 source
fixtures and refreshes candidate provenance from those bytes; observed repo
gaps remain missing `m0/provider-rpc.json`, 10 differing copied fixtures, and
stale repo `PROVENANCE.json` capture/readme/inventory hashes. In this run
`--recapture-m0` was enabled and ran before manifest generation in both
isolated candidate copies:

| Variant | Capture rc | `--check` rc | Verified | Final provenance SHA-256 | Inventory matches candidate A3 |
|---|---|---|---|---|---|
| `default` | `0` | `0` | `true` | `3b86db68d6d475581e6fe01f067f4c5b2ef25c2000e74990d393e317f8d24632` | `true` (`73c6ad72...`) |
| `opt-in` | `0` | `0` | `true` | `84ea2d1573890ccc8eac316af71b90bc714a01353f5184eaf3ac389a9a5a5893` | `true` (`73c6ad72...`) |

Both `--check` runs printed `M0 fixtures up to date`. Default and opt-in
recapture differ as expected in `coverage.json` / `inventory.json` route
coverage (133 vs 136 routes); recaptured copies are under
`candidate/recaptured-m0/{default,opt-in}/`. Original repository fixtures and
provenance were untouched.

## Diagnostics, guard correction, library edge, A3 ownership

Observed generator return codes in the default isolated copy: baseline checks
1; OpenAPI regeneration 0 (candidate 968 paths / 1163 operations; five added
media paths, after `--check` still reported `stale` in the isolated copy);
`ownership_map.py` 0 (gate pass); `callback_graph.py` 0 (gate pass);
`capability_map.py` 0 (gate pass, 0 mutual-owner paths, 0 cycles, 0 core rpc);
candidate `manifest_gen.py` (core+media ABI 1.6) 0; generic `manifest_gen.py
--all` first 2 then repair retry 0; candidate `check_media_cutover.py` 1
(blocked). Opt-in matches on its own workdir.

- OpenAPI was stale before regeneration; candidate default adds
  `/api/v1/media/continue-watching`, `/api/v1/media/hls-jobs/{job_id}`,
  `/api/v1/media/playback`, `/api/v1/media/playback/event`, and
  `/api/v1/media/playback/open`.
- **Guard correction checked:** the observed `manifest_gen.py` treats
  `_require_node_use` and `_require_legacy_receiver_mode` as additive guards.
  Legacy `/play`, `/control`, and `/offers/{offer_id}/play` stay `write` in
  both default and opt-in candidates; no guard unresolved-scope issue remains.
  Media manifest issues are exactly the 12 open issues (`MEDIA-SIGNOFF`,
  `MEDIA-BYTES`, `MEDIA-CONTENT-COOKIE`, `MEDIA-JF-STREAM-CRED`,
  `MEDIA-JF-OZMA-FALLBACK`, `MEDIA-HLS-PACKAGING`,
  `MEDIA-VOICE-PRINCIPAL`, `MEDIA-RADARR-METHOD`, `MEDIA-SHARE-TOKEN`,
  `MEDIA-STORAGE-LEASES`, `MEDIA-SEERR-CONFIG`, `MEDIA-TIMEOUTS`).
- **Library edge checked:** media requires only `org.ozma.controller.core`;
  `org.ozma.controller.video-streams` is no longer required
  (`video_streams_contract_required=false`,
  `library_edge_contract_requirement_dropped=true`). Callback graph imports
  match `ozma-media-probe` API (`probe_local_file`, `gpu_order`,
  `routing.formats`, `routing.ffmpeg_provider`, `routing.probe`); the contract
  no longer says video-streams is required and has the
  `gpu_order.nvenc_child_environment` row.
- **ABI:** with `--media-abi16-candidate`, candidate manifest/contract and core
  contract are ABI **1.6** and the candidate `manifest_abi` gate **passes**
  (ordered direct-stream credentials match M0 vectors). Repository generator
  default `ABI_SERVED` minor remains 5; this is a candidate-only result, not a
  live overwrite.
- **A3 ownership finding (separate): core node-list routes and
  video-streams.** In an earlier snapshot of this task, capability-map and
  ownership-map gates failed for exactly `/api/v1/nodes` and
  `/api/v1/nodes/{node_id}`: those core-owned handlers called
  `streams.stream_url` / `streams.stream_type` in capability mode, resolving
  the `stream` module to video-streams as a real synchronous core →
  video-streams rpc (not an event, hook, or aggregator). The current verified
  snapshot uses the core-local `_core_proxy_stream_url` projection instead;
  both A3 gates now pass with
  `core_owned_paths_with_rpc_to_capability=[]` and no exception or suppression
  was added. Any later controller/GraphQL-bridge edit can change this; rerun A3
  and refresh the snapshot.

### Generic `manifest_gen.py --all` attempt (exact semantic line repair + retry)

The candidate ran the real generic command in each isolated variant, separately
from media-only ABI 1.6 generation:

```sh
../ozma/.venv/bin/python tools/controller_migration/manifest_gen.py --all \
  --out <temp-generic-out> \
  --blockers <temp-workdir>/capabilities/BLOCKERS.md
```

Both default and opt-in first attempts **failed with rc 2** (preserved under
`generic_all_evidence.*.first_failure` and
`logs/generic_all_generate_first.txt`):

```text
error: power-devices/overrides.json: dropped_edges match no A2 edge from power-devices: ['rpc bluetooth.on_scenario_switch controller/main.py:328', 'rpc motion.on_scenario_switch controller/main.py:328']
```

Bounded isolated repair inspected the actual A2 callback records using exact
unique semantic matching (`owner/producer`, `kind`, `caller/module`,
`callee/event arguments`, source file + moved line). It repaired **three**
entries in one isolated step, with **zero rejected** and all reasons preserved
byte-for-byte as JSON values; entries are never removed or suppressed:

| Capability | Old key | New key | Matched semantics |
|---|---|---|---|
| `cameras` | `event event_queue=state.events controller/main.py:819` | `event event_queue=state.events controller/main.py:861` | owner `cameras`, kind `event`, caller/module `camera_recording`, event args `event_queue=state.events`, consumer `core`/`state`, topic `*` |
| `power-devices` | `rpc motion.on_scenario_switch controller/main.py:328` | `rpc motion.on_scenario_switch controller/main.py:370` | owner `power-devices`, kind `rpc`, module `motion`, callee `on_scenario_switch`, consumer `automation`/`scenarios` |
| `power-devices` | `rpc bluetooth.on_scenario_switch controller/main.py:328` | `rpc bluetooth.on_scenario_switch controller/main.py:370` | owner `power-devices`, kind `rpc`, module `bluetooth`, callee `on_scenario_switch`, consumer `automation`/`scenarios` |

Ambiguous, malformed, missing-target, or colliding keys are rejected and left
untouched (fail closed). The retry **succeeded with rc 0** in both variants
(`generic_all_evidence.*.attempts[1]` and `logs/generic_all_generate.txt`).
Maximum attempts is bounded at 5 (`MAX_GENERIC_ALL_REPAIR_RETRIES=4`), with all
attempt summaries and intermediate logs/patch evidence preserved.

Review patches emitted in the isolated candidate (SHA-256 of patch files):

- `candidate/patches/cameras.overrides.dropped_edges.patch`:
  `7e8375f5cfe9cacbfa5e4990a34c7d05dbd4a28bdd26f1e17c86b2364348492b`
- `candidate/patches/power-devices.overrides.dropped_edges.patch`:
  `75a95c4ceb3cdef6a9cd7ebe98fb33661fa846009bb2b2f1cad4c7ff3b63aed0`

The patches preserve the original reason text and show only the line coordinate
change; tracked repository overrides were not modified. Generic output uses
media manifest ABI minor `2` and core contract minor `5` versus the separate
candidate ABI `1.6`; no generic ABI claim is made. Fresh blockers rows report
`| ozma-media-probe | ... | yes |` in both variants, so
`establishes_library_edge=true` and `blockers_report_generated=true`; fresh
blockers SHA-256 values are
`c05ac4f33f519a0af016e51bf6c84a02739784b643c32952d7898fd2f069d93b` (default)
and `e39e89bbdc51074bfdbedd387e39c14a7a16e67a121ba93b47b341e6a84321b7`
(opt-in), copied under `candidate/generic-all/` and
`candidate/opt-in/generic-all/`. The temp working copy's original copied
`BLOCKERS.md` was restored unchanged and tracked `capabilities/BLOCKERS.md`
was never modified.

## Handoff mapping: each remaining finding to evidence required

### Cutover findings and manual gates (both candidate variants)

Current `check_media_cutover` result: `status=blocked_manual_gates`,
`automated_checks_passed=true`, `cutover_ready=false`, summary `blockers=9`
(`passed=3`, `failed=1`, `manual_required=4`). `provenance`, `manifest_abi`,
and `dependency_edge` pass.

| Finding / gate | Status | Evidence required before closure |
|---|---|---|
| `signoff.unchecked_items` (`capabilities/media/SIGNOFF.md`) | fail | Complete all 58 checklist items against the ABI 1.6 inventory/providers/methods/events/resources/library API/open issues. |
| `signoff.unsigned` | fail | Named reviewer and date signed in `capabilities/media/SIGNOFF.md` (currently `media Codex` / blank date). |
| `signoff.stale_abi` | fail | Updated sign-off reviewing ABI **1.6**, not ABI 1.4. |
| `signoff.stale_revision` | fail | Updated sign-off reviewing A4.9 / SDK revision **9**, not A4.7 / lower revision. |
| `signoff.credential_blocker_still_open` | fail | Record resolution of the direct-stream singular-credential blocker (ordered multi-source `context.credentials` correction with canonical and `/emby` vectors) or explicitly accepted narrower behavior. |
| `manual.formal_b1_required` (`formal_b1`) | manual_required | Completed B1 handoff artifact/row for Kiro → media Codex covering `ozma-capability`, K-core, K-video-streams, K-media with revisions/gaps and ABI 1.6 host/worker interop; plan row must record completion, not only a handoff condition. |
| `manual.g_core_unverified` (`g_core`) | manual_required | Differential synthetic lifecycle replay on Rust core plus legacy (register, heartbeat, focus, token rotation, restart), remaining C6/contract cutovers complete, and plan G-core recorded passed; C0 Python baseline alone is insufficient. |
| `manual.rust_parity_required` (`rust_parity`) | manual_required | Rust media worker implementation/parity, shadow reads, and Rust native/WASM owner-trace acceptance trace; update `rust-wire-parity.json` from `acceptance-vectors-pending-rust-implementation` and accept I5 readiness vectors (currently reference-only). |
| `manual.single_owner_rollback_required` (`single_owner_rollback`) | manual_required | Rehearsed single-owner media rollback under load (Python selectable; one owner; storage fencing and stop-then-start handoff) and a rehearsed live-Jellyfin client rollback artifact; no live calls were made by this candidate. |

### Generator open issues (candidate-only; not promoted)

| Finding | Evidence required before closure |
|---|---|
| `core -> home-iot rpc state.nodes.get` unmapped | Map to an existing core operation/topic/SDK type or record a `core/overrides.json` decision, or correct the A2 edge, then regenerate core contract. |
| `core -> media rpc state.nodes.get` unmapped | Same mapping/decision or corrected A2 edge, then regenerate core contract. |
| `core -> msp-it rpc state.nodes.get` unmapped | Same mapping/decision or corrected A2 edge, then regenerate core contract. |
| `MEDIA-SIGNOFF` | Item-by-item signed media inventory/provider/method/event/resource/library/issue review in `capabilities/media/SIGNOFF.md`. |
| `MEDIA-BYTES` | Media data-plane listener and short-lived ticketed reference design/contract evidence for byte-bearing routes (307/reference instead of IPC stream frames) before `R-media.cut`. |
| `MEDIA-CONTENT-COOKIE` | Replace path-scoped `ozma_media_content` cookie with data-plane ticket/signing key evidence and updated contract/route tests. |
| `MEDIA-JF-STREAM-CRED` | Contract correction preserving every present declared credential source in order, plus canonical and `/emby` M0 conformance vectors; otherwise explicit acceptance of narrower behavior. |
| `MEDIA-JF-OZMA-FALLBACK` | Confirm or implement the stricter compatibility-path behavior for non-UUID/unlisted compatibility paths with route/auth evidence. |
| `MEDIA-HLS-PACKAGING` | Package HLS as a media job with `preparing` polling evidence for `POST .../hls` and compatibility `PlaybackInfo` within timeout constraints. |
| `MEDIA-VOICE-PRINCIPAL` | Media-owned movie-watch principal binding/settings and voice-only background caller evidence where no live `on_behalf_of` exists. |
| `MEDIA-RADARR-METHOD` | Confirm `media.radarr.download_status` in the media/provider method table or drop it and adjust callers/tests. |
| `MEDIA-SHARE-TOKEN` | Share-filter replacement that asks media to authorize proxied requests, or a secret-handle release contract; coordinate with `PLUG-DORMANT`. |
| `MEDIA-STORAGE-LEASES` | Fenced exclusive storage evidence (epoch, stop-then-start), formal `CoreClient::leases()` handoff, compatibility-store reopen/handoff M0 fixture, and HLS package/session restart rule. |
| `MEDIA-SEERR-CONFIG` | Media-owned Seerr origin/user/key settings-lease and route evidence fixed in contract/manifest; reading voice config is a dependency cycle and remains open until regenerated/confirmed. |
| `MEDIA-TIMEOUTS` | Measured legacy durations and explicit `timeout_ms` or job conversion for receiver/workflow routes (`/play`, `/control`, `/offers/{offer_id}/play`, `/workflows/jobs/{job_id}/dispatch`, `/resume`). |

### Candidate-only patch decisions to review before promotion

- Review/apply the isolated `dropped_edges` line-coordinate patches (or update
  tracked `capabilities/cameras/overrides.json` and
  `capabilities/power-devices/overrides.json` equivalently) so generic `--all`
  also passes from a clean checkout; keep reasons intact and do not suppress
  entries.
- Review/land explicit module rows for `media_discovery_config.py` and
  `media_hls_jobs.py` (plus the existing candidate-reviewed module rows) in the
  repository A3 table; the candidate uses
  `candidate/patches/capability_map.module_rows.patch` only in the isolated
  copy.
- Review the isolated conditional receiver scan patch
  `candidate/patches/ownership_map.conditional_receiver.patch` so default
  service omits receiver routes unless `OZMA_MEDIA_KODI_DEVICE_ID` is set.
  Tracked generators and sign-off files remain untouched by this candidate.

## Validation and overwrite boundaries

- `../ozma/.venv/bin/python -m pytest -q tests/unit/test_prepare_media_contract.py` -> **13 passed**.
- `../ozma/.venv/bin/python -m pytest -q tests/unit/test_prepare_media_contract.py tests/unit/test_media_cutover.py tests/unit/test_manifest_gen_guard_scope.py` -> **38 passed**.
- `../ozma/.venv/bin/python -m py_compile scripts/prepare_media_contract.py tests/unit/test_prepare_media_contract.py` passed.
- Tests cover refusal to write inside the repo/non-empty output, snapshot
  hashing, module-row and conditional receiver scan patches, explicit
  `media_discovery_config` / `media_hls_jobs` rows, default vs opt-in receiver
  scopes, `GET /api/v1/media/hls-jobs/{job_id}` read scope, missing receiver
  modules (`final_run_required`), isolated M0 recapture with originals
  unchanged, candidate core+media ABI 1.6 generation with exact combined
  counts, exact semantic dropped-edge repair (rpc module/callee and event
  arguments, unique-only, fail-closed ambiguity), plain/bold blockers-row
  parsing, preserved first `--all` failure plus isolated bounded retry/review
  patches, and end-to-end generation.
- No repository generated output, `capabilities/` file,
  `docs/controller-migration/` file, fixture copy, `PROVENANCE.json`, or
  sign-off file was overwritten; `capabilities/media/SIGNOFF.md` remains
  untouched. Only `scripts/prepare_media_contract.py`,
  `tests/unit/test_prepare_media_contract.py`, and this note were changed, and
  no commit was made. The verified artifacts are preserved in a unique
  `mktemp` output directory; the reusable command above always creates a new
  one.
