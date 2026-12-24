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

Verified run generated at `2026-12-24T04:10:38.656834+00:00` (as-of
`2026-12-24`). The snapshot was pinned at run start; a 379-file controller
inventory hash was computed from those exact bytes:

| Item | Observed value |
|---|---|
| Git HEAD | `93347de39f2779624e0264cce11cbde1d118eeed` |
| Controller inventory (`controller/**/*.py`, 379 files) | `a28e885b0c1e5c8b5741d8c5cbed55c34920ee5ea7c15918b0138c0e73513d81` |
| Default candidate A3 inventory | `a28e885b0c1e5c8b5741d8c5cbed55c34920ee5ea7c15918b0138c0e73513d81` |
| Opt-in candidate A3 inventory | `a28e885b0c1e5c8b5741d8c5cbed55c34920ee5ea7c15918b0138c0e73513d81` |
| Source `controller/api.py` | `685022d45ddd906bf6ce0a34bbbd29952be36fa712b1490cebf1aa7d629ca95c` |
| Source `controller/graphql_api.py` | `5896d62158adfb1cc3a6df586dd25137bb242cc408c99212f87d73211144f78b` |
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
recomputed and matched the run snapshot exactly (`a28e885b...`, 379 files; 0
changed, added, or removed controller files). This snapshot includes the final
GraphQL bridge edits in `controller/graphql_api.py` and
`controller/gql/subscriptions.py`, plus the completed controller event pump
wiring in `controller/api.py`. Any later controller or GraphQL-bridge edit
changes the inventory hash; rerun into a fresh `mktemp` directory and refresh
this note rather than reusing earlier output.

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
| `docs/controller-migration/openapi-working-tree.json` | `6c690d8b830a30afa4b7b6f9f9a0b7944dd13ffa2af0ca8523ee6952209edc80` | `6978e81aa6ddc110ac8b0fa02a2a21b0e19a071d391fd67465e871259c1915ed` |
| `docs/controller-migration/ownership-map.json` | `d85e53c09957fb735c6999e30009508475b7de0039edf83e211e3ef4ab8eea01` | `a403be5c97f5d19d7124eedd38e5194db2ae6b03428d5e38ce62277f33121d7a` |
| `docs/controller-migration/ownership-map.md` | `c22fe458ccf88383952f13feef48e277eba4f679eae5a7bb2cd85b0b606fc603` | `28a548a338199dcd6f6ae94059b49680daf135d1debd6bf6b57208de350e1950` |
| `docs/controller-migration/capability-map.json` | `5d9a08996780998c9fa170807ce654bddaac95ebaceca6a44074cc9077d86118` | `1acdb1e3a826d2060362103b7dadedb5eca8edc9fb87e3433e20036a7336bab0` |
| `docs/controller-migration/capability-map.md` | `7aca59fa71f4e2388958f70ba3fd00c9d4a6afcee289ac3272125e7898edd396` | `49766f15b518327c4c9ade243e65150d71aae69d01f96c4cb7c5b08245bbcc3a` |
| `docs/controller-migration/callback-graph.json` | `98a57e82522a51019145da835ce3a74b707cf4234036f68ed6fee28f28e1c97f` | `1019a0b9c17e3c8de83da7f98039bfb2537a752f89e5b839512cba70462965ec` |
| `docs/controller-migration/callback-graph.md` | `20843251463747fc794ab24ca81ff8d04ec7109eb99c4ee60aba9c7d262b56d2` | `20843251463747fc794ab24ca81ff8d04ec7109eb99c4ee60aba9c7d262b56d2` |
| `capabilities/media/manifest.json` | `7bcbdcbcd7dc6c96bf34acae8aa8e54549bd9dfacefc909e1e905400fd9d987e` | `c9cb3b49d8bd82613fe5de99d5d09854fdb0d83d80e0055d85816a6abd26bffa` |
| `capabilities/media/contract.md` | `386f19ed1d4ba4cc1b5c2a8b412f5bf6b6c085fc7800c1ff5f8e70caa6630678` | `95262c64258b3250a2019f1c2ee55f7713cde94294728f30e8545d073ee92869` |
| `capabilities/media/contract.schema.json` | `2ccb2e198bb1dbe4fecfd300b1c262502904a0007a3e90633f215d9289090f67` | `f0d9c7e4fc46a38a7b7a6735cb25e85c21b120d70b704502cd7c4fafb8447a34` |
| `capabilities/media/inventory.json` | `c51bb072bf5098dab365528acfe657b27514f78e311e3f65907c7b476796d825` | `55246249b0fcee98c9cf586b87a00329c685c2b17d824ac95ddb93f27dbdf7e6` |
| `capabilities/media/fixtures/PROVENANCE.json` | `9a933b7507368f5789ac146ef21f55c526efde4d6bb62e0acba7e9511553ea8b` | `1c80787a1a3b3bd35e762d4561f1064fe78a9887efc030b76f9c4b33825e46c2` |
| `capabilities/index.json` | `e19da329e0d60f55033c4d162aefd0a0983ce3e136846735b2ceb6f6395af568` | `33d8b9ca4b4063d1f9aa36641d159b86770c7986c591695dae79c4785401119b` |
| `capabilities/core/core.json` | `7a86bc07addbd54ccbaf0fcd5e8dd95b67cc5b74a759dcf9057cd66119a151e4` | `7a86bc07addbd54ccbaf0fcd5e8dd95b67cc5b74a759dcf9057cd66119a151e4` |
| `capabilities/core/contract.md` | `d9ab7e972982418bedf084a612bd19697a78e947285c6e90e083180d56a4e5c1` | `d9ab7e972982418bedf084a612bd19697a78e947285c6e90e083180d56a4e5c1` |
| `capabilities/core/contract.schema.json` | `0da55a74a8a74e53d51a1f0e9f22900f5781084fb712c6bcae5f2c5cfc22669e` | `0da55a74a8a74e53d51a1f0e9f22900f5781084fb712c6bcae5f2c5cfc22669e` |

## M0 provenance and isolated recapture

Without `--recapture-m0`, the candidate copies all 14 current M0 source
fixtures and refreshes candidate provenance from those bytes; observed repo
gaps remain missing `m0/provider-rpc.json`, 10 differing copied fixtures, and
stale repo `PROVENANCE.json` capture/readme/inventory hashes. In this run
`--recapture-m0` was enabled and ran before manifest generation in both
isolated candidate copies:

| Variant | Capture rc | `--check` rc | Verified | Final provenance SHA-256 | Inventory matches candidate A3 |
|---|---|---|---|---|---|
| `default` | `0` | `0` | `true` | `9a933b7507368f5789ac146ef21f55c526efde4d6bb62e0acba7e9511553ea8b` | `true` (`a28e885b...`) |
| `opt-in` | `0` | `0` | `true` | `1c80787a1a3b3bd35e762d4561f1064fe78a9887efc030b76f9c4b33825e46c2` | `true` (`a28e885b...`) |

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
  was added. Any later controller or GraphQL-bridge edit can change this;
  rerun A3 and refresh the snapshot.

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
`af195a2001615f672f26865e5d2e58c30b65e5d5da78ae8cf92f5a110a26b81c` (default)
and `724f621e80585e9f4b10130a9c3257352c4e04040271c1a33479433412915835`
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
