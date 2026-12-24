# Isolated media contract candidate (reviewed-input derivation)

This note records an isolated candidate prepared from one observed snapshot of
the integrated working tree. It does not overwrite generated artifacts,
sign-offs, or contract outputs in the repository, and it makes no commit,
approval, cutover, live-provider, or network claim. The candidate is produced
only under a fresh temporary output directory.

## Reproducible command

From the integration checkout, `TMPDIR=/tmp/opencode PATH=$PWD/../ozma/.venv/bin:$PATH make media-contract-review`
creates a fresh directory and runs the equivalent of:

```sh
OUT="$(mktemp -d /tmp/opencode/ozma-media-review.XXXXXXXX)"
../ozma/.venv/bin/python -B scripts/prepare_media_contract.py \
  --out "$OUT" \
  --as-of 2026-12-24 \
  --recapture-m0 \
  --media-abi16-candidate
../ozma/.venv/bin/python -B scripts/review_media_inventory.py "$OUT" > "$OUT/inventory-review.json"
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

Verified run generated at `2026-12-24T10:01:18.732253+00:00` (as-of
`2026-12-24`). The snapshot was pinned at run start; a 379-file controller
inventory hash was computed from those exact bytes:

| Item | Observed value |
|---|---|
| Git HEAD | `624b0b66fbbbfb380d1c27a9fb1806f1a3abf380` |
| Source `scripts/check_media_cutover.py` | `5f18396b1e0b065558196e3ef6cb35b123c14a41c47ad729460cf97e2812ced3` |
| Controller inventory (`controller/**/*.py`, 379 files) | `347d84d1fcb8550812efa90cd06bbecd45fd7f64dfd4d764fbb92c28c7cd7a05` |
| Default candidate A3 inventory | `347d84d1fcb8550812efa90cd06bbecd45fd7f64dfd4d764fbb92c28c7cd7a05` |
| Opt-in candidate A3 inventory | `347d84d1fcb8550812efa90cd06bbecd45fd7f64dfd4d764fbb92c28c7cd7a05` |
| Source `controller/api.py` | `ff7aa43595bb7093b695c0758ef37e1afdae3143535fcc3c34356e7d8ff14b13` |
| Source `controller/auth.py` | `8c47272242a138bb06054dbec1adc809fae136bc22d8f1163e0bbb5ec775ec97` |
| Source `controller/media_delivery.py` | `e2a32a451d35ac260406d6c3d750c01bbe6ac9f5b303cac57e65284087482d05` |
| Source `controller/graphql_api.py` | `5896d62158adfb1cc3a6df586dd25137bb242cc408c99212f87d73211144f78b` |
| Source `controller/gql/subscriptions.py` | `3f64168abd66fcaa4cebc80b23dff9dc481ecc8471d52d03946518073d598e81` |
| Source `controller/media_playback_config.py` | `534f5fd9088e598029bb4b791226395a53de4e1dc7d35aac5b987056f92e1ef7` |
| Source `controller/media_receiver_api.py` | `bd820bcafa035835a644bfc8a92734463869a11be1ac8aef8def0065c9d37197` |
| Source `controller/media_receiver_owner.py` | `2ef3d940932696bed7d80b0725d03d2791e6ca695f0c68decfe6e42f1b59424d` |
| Source `controller/media_playback.py` | `94f1793d6a6a645564597cf01cd697ec2bf28488b47d06fd7fc167d1cd77266c` |
| Source `controller/media_playback_sqlite.py` | `ee17753fdf3d2c23be5f94817bf2cefdeff3456b736b51d5dfa64286ca10559d` |
| Source `controller/media_discovery_config.py` | `2ef1a39cb4642989736f568fb59b90b0b79a127c2a3c46843490b608116ff267` |
| Source `controller/media_hls_jobs.py` | `333f87956349cf9303f8776e929298742a803bf37181751cccc8aefc95161be5` |
| Source M0 `capture.py` | `474ef97b9b8b69b28692901d97f3a6ade5f573873583887fff474cfedb516458` |
| Source M0 `README.md` | `2b7e551d7df8cdd13d2dd7652ca767c4ba36e03bdaa54b9b6d1d91aab3c61bec` |
| Source `manifest_gen.py` | `e56e90ca9367ba5fa659f7fe13371352a5d8e7c97207eb226cfb03798f69adc7` |
| Source `capability_map.py` | `efd5542ae44d23de3c35c2c5432bf7996571bbaecfd805a0f1d2d712f5ab5969` |
| Working-tree `scripts/gen-controller-openapi.py` | `a478971a396e2b79e8e59743f3aec42b4153318501377f938d8a812df4af2d93` |
| Source `tools/controller_migration/openapi_working_tree.py` | `02375317914e66f6164962396d8e607a6d1efbf7e129fba27fdff44668a2663a` |
| Pinned `docs/openapi-controller.json` | `c5c530a77fd24a69d7e3b4e0e5ecb2f0cf3f62b34da4603cbfe94ea8ef067c5b` |
| Existing repo `capabilities/media/fixtures/PROVENANCE.json` | `14240e385194b35b5d6172a8523666133c9765b05f68682e30c8dea59b42c4cc` |
| Existing repo `capabilities/media/manifest.json` | `185b2ca413594fd92856b73312bcb4ba6ba8879ef8c719a31668cd3662996ae5` |
| Existing repo `capabilities/media/SIGNOFF.md` | `e0d7fbef626b6a753386679bd30a2069d03cc3a9f79715bd96c9710f61718980` |

`git diff 01d941707..624b0b66f -- controller/api.py controller/auth.py` shows
`MediaTicketAuthority` selecting the signer for native and receiver tickets
and verifying media-audience cookies with the current or previous public key.
With no media keys configured it retains the controller key; verification-only
configuration leaves issuance unavailable. The only controller change since
`5cbea6700` adds `load_jwt_keypair(create_if_missing=False)`: a missing key
raises `KeyAtRestError` before generation. The default still permits creation.
This review does not establish key provisioning or close `MEDIA-CONTENT-COOKIE`.

The source of `_require_scope`, `_require_node_use`, `_require_esphome_scope`,
`_media_playback_context`, `_media_router_for_user` and `_require_node_component_admin`
matches both `01d941707` and the prior capture revision `2866c3ebf` exactly.
The lookup remains at line 1324. The other five `_NODE_LOOKUP_INPUTS` pins
still match. After any controller edit, review the diff and repeat the capture
in a fresh directory before updating pins and evidence.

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
| `GET /api/v1/media/continue-watching` | `read` | `list_media_continue_watching` | `controller/api.py:3437` |
| `GET /api/v1/media/hls-jobs/{job_id}` | `read` | `get_media_hls_job` | `controller/api.py:3698` |
| `GET /api/v1/media/playback` | `read` | `read_media_playback_session` | `controller/api.py:3387` |
| `POST /api/v1/media/playback/open` | `write` | `open_media_playback_session` | `controller/api.py:3239` |
| `POST /api/v1/media/playback/event` | `write` | `record_media_playback_event` | `controller/api.py:3319` |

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
| Default | `68 / 78 / 0` | `133 / 135 / 12` | `201 / 213 / 12` | manifest ABI `1.6`, core ABI `1.6`, contract.md ABI `1.6` |
| Receiver opt-in | `68 / 78 / 0` | `136 / 138 / 12` | `204 / 216 / 12` | manifest ABI `1.6`, core ABI `1.6`, contract.md ABI `1.6` |

### Registry lookup behind the scope guard

All three A2 `core` RPC records at `controller/api.py:1324` describe the
conditional `state.nodes.get(node_id)` in `_require_scope`. The candidate
adds this legacy name beside `state.get_node` on K-core `nodes.get` after
the generic run. The callback graph retains all three rows:

| Consumer | Registration | When the lookup runs |
|---|---|---|
| home-iot | `esphome_bridge_api`: `_require_esphome_scope` | ESPHome paths use `device_id` / `entity_key`, never `node_id`. |
| media | `media_receiver_api`: `_media_playback_context` and `_media_router_for_user` (two occurrences) | None of the three receiver paths binds `node_id`. Both graphs include the static wiring. |
| msp-it | `node_component_distribution`: `_require_node_component_admin` | Admin status, assignment and credential management routes with `{node_id}` reach the guard. The lookup reads no credential. |

Compared with `2866c3ebf`, both graphs retain these exact records with
occurrence counts 1/2/1. Elsewhere, the `key_store.<reference>` injection into
`workflow_host` moved from `controller/api.py:713` to `:712`. A new static
mesh-connect → core RPC record at `:740` traces `pairing.controller_keypair`
to the first argument of `MediaTicketAuthority` (`RES-09`). This records the
signing-key fallback path. It does not establish which key a deployment uses.

`nodes.get({node_id})` returns `nodeView`. For a known owned node with the
gateway active, `_require_node_use` uses `owner_id` and, for a named user,
`check_node_permission(..., "use", state)` consults `parent_node_id`, the
parent's `owner_id` via a second lookup, and `share_permissions`. K-core's
`NodeInfo::view` inherits the owner when set and supplies the latter two
fields from minor 4. The optional owner still has an `A4-QREF` marker.
Unknown IDs return `not_found` (the dictionary miss); a missing parent
confers no grant. Other faults must not be treated as absent or unowned.
Request identity, scope, the unnamed caller's admin check and grant
enforcement remain separate. The view excludes `api_token`; this mapping
neither releases credentials nor implements authorization or runtime parity.

The alias applies globally, so preparation checks the exact three core
records, including occurrence counts, and pins the guard, permission helper,
router files and core override bytes. Drift requires fresh review, even for
unrelated edits in those files. The reverse `power-devices` event is separate.
Review `patches/core.nodes.get.patch` in each candidate before any promotion.
Patch SHA-256: `1e6bbd996c086f04a7522910084072bb00865fa32435aa269ff29039a2013580`.
Tracked core overrides SHA-256: `52cfd70f857036d6c63d52703e21b0d04d340a42f178dc3369a71b4ac762d7d9`;
isolated generator input: `0f9d9317c938c651d5687071a515e8c42225feae6d238455a2c0f8d7f07bba84`.

### Candidate digests

Candidate output hashes from this run:

| Candidate output | Default | Opt-in |
|---|---|---|
| `docs/controller-migration/openapi-working-tree.json` | `8badfd43a82740a4b2d872d1f56708dd95517f106834176fe83271d168164a82` | `acf82ad110f1bd18989814e8c45e072336a7303f9f98b1effd43436b4c46d20c` |
| `docs/controller-migration/ownership-map.json` | `d08176885bdde71a63b1b7c92c1f327f528947de3f950764858c7c922a24ae8a` | `446a479327f56726dd22e80352c37b62fb5c8061ca38706baf11693db73a5918` |
| `docs/controller-migration/ownership-map.md` | `a888af6ea58ede70738af6a3f52873b336b0804456af9ea4153733ef1143e604` | `064d689dbdc65c6ba0df975087a09680527e176524675f75a39f0738f34e765f` |
| `docs/controller-migration/capability-map.json` | `8ccf463260ec0e19a1a673d7c6bc09e2e979dcebe05195f25cbecd8e84f37d51` | `a52848324094c532179b760f48f61d6efc6d78463b7784c12b9951531969ac14` |
| `docs/controller-migration/capability-map.md` | `63cac0f3328a9fbd807e7b611ed785aad3aae24e87f864f866168b5e2b2ba2e3` | `512b491e218ccc14a8fe3e14532e104a6b15f62cc0f131058e2b9d6ace480399` |
| `docs/controller-migration/callback-graph.json` | `2868bc25c2328838f49a8bc8ac23b07a9cdc217c410a7727874bcf6623a27df2` | `ec46b6a0597ba32f281378228aa0bdab58d5e7b7afdeaf2da1b266f6d678f375` |
| `docs/controller-migration/callback-graph.md` | `d3f580ddc19f2e0b28245ed16f0ba3bb25d26d3d01adf9d3f115336b0afb53f9` | `d3f580ddc19f2e0b28245ed16f0ba3bb25d26d3d01adf9d3f115336b0afb53f9` |
| `capabilities/media/manifest.json` | `7bcbdcbcd7dc6c96bf34acae8aa8e54549bd9dfacefc909e1e905400fd9d987e` | `c9cb3b49d8bd82613fe5de99d5d09854fdb0d83d80e0055d85816a6abd26bffa` |
| `capabilities/media/contract.md` | `1cdf99782aa34e2441850641784c8c0c73920b2110b9ba7a7aac1a277ad979bf` | `0f2102276890baf2660f055fbf86eaff08c91f19518ed5b6c34a11390f9dcd51` |
| `capabilities/media/contract.schema.json` | `a993b9322a7ae848ba60b208c0bcd0f7462650f10b86e912201dd6b0ac4b28c5` | `5b4c09834091fb4af11da338648ab7da2fba8a92054c3008decff5a1b9175bbb` |
| `capabilities/media/inventory.json` | `21271a3e4c5177a3dabf5c2271fb9a80d0427f4836cecc9c2be7ccfa1d25bfef` | `a65af1f7dd81864a55d1ebde24ed6da0a464e3804b9b196bcdcc72bdb7c300f0` |
| `capabilities/media/fixtures/PROVENANCE.json` | `59673445488ddfc349d2367d55caf0221c1d7310c4d92128ca15dd1889599d4b` | `39921245a024c6743b74db83fdfb03a5856496f6e455cbd732e90a1ff6a6c019` |
| `capabilities/index.json` | `c7884d90b5e3f1ac3c1892a7a8dcf922bbfb35046563aa0bef038b9934fe9536` | `473cad865ffa245acd869f07557db8aa3a597684cf6dd8501e20753a32e74f09` |
| `capabilities/core/core.json` | `623c277655fc13ee72ed3d9c3cd06299e4bf37c05f5f4f78370c7ab08bee9d7d` | `623c277655fc13ee72ed3d9c3cd06299e4bf37c05f5f4f78370c7ab08bee9d7d` |
| `capabilities/core/contract.md` | `6b6ed08e9c12ba403d65225979d9370e679bca99dea651be272be26293342685` | `6b6ed08e9c12ba403d65225979d9370e679bca99dea651be272be26293342685` |
| `capabilities/core/contract.schema.json` | `3f971c217a7bed7bb6260365a70daffad4c9c0bb9e9ff61d4bcfc6e282f0a81b` | `3f971c217a7bed7bb6260365a70daffad4c9c0bb9e9ff61d4bcfc6e282f0a81b` |

## M0 provenance and isolated recapture

Without `--recapture-m0`, the candidate copies all 14 current M0 source
fixtures and refreshes candidate provenance from those bytes; observed repo
gaps remain missing `m0/provider-rpc.json`, 10 differing copied fixtures, and
stale repo `PROVENANCE.json` capture/readme/inventory hashes. In this run
`--recapture-m0` was enabled and ran before manifest generation in both
isolated candidate copies:

| Variant | Capture rc | `--check` rc | Verified | Final provenance SHA-256 | Inventory matches candidate A3 |
|---|---|---|---|---|---|
| `default` | `0` | `0` | `true` | `59673445488ddfc349d2367d55caf0221c1d7310c4d92128ca15dd1889599d4b` | `true` (`347d84d1…`) |
| `opt-in` | `0` | `0` | `true` | `39921245a024c6743b74db83fdfb03a5856496f6e455cbd732e90a1ff6a6c019` | `true` (`347d84d1…`) |

Both M0 `--check` runs printed `M0 fixtures up to date`. Compared with
`/tmp/opencode/ozma-media-review.iaDL2F3s` (`2866c3ebf`), only `controller/api.py`
and `controller/auth.py` changed among the 440 inputs. In each variant, 13
fixtures changed only in their embedded `controller_inventory_sha256`;
`rust-wire-parity.json` was byte-identical. Of the 16 outputs per variant,
14 changed. The media manifest and working-tree OpenAPI document matched
byte-for-byte. The cutover results also matched the previous pair exactly.
Default and opt-in recaptures differ in `coverage.json` / `inventory.json` route
coverage (133 vs 136 routes); recaptured copies are under
`candidate/recaptured-m0/{default,opt-in}/`. Original repository fixtures and
provenance were untouched.

## Diagnostics, guard correction, library edge, A3 ownership

Observed generator return codes in the default isolated copy: baseline checks
1; OpenAPI regeneration 0 (candidate 968 paths / 1163 operations; five added
media paths, subsequent `--check` returned 0, `up to date`);
`ownership_map.py` 0 (gate pass); `callback_graph.py` 0 (gate pass);
`capability_map.py` 0 (gate pass, 0 mutual-owner paths, 0 cycles, 0 core rpc);
candidate `manifest_gen.py` (core+media ABI 1.6) 0; generic `manifest_gen.py
--all` first 2 then repair retry 0; candidate `check_media_cutover.py` 1
(blocked). Opt-in generated 971 paths / 1166 operations. Its OpenAPI
`--check` also returned 0 (`up to date`). The other generation and cutover
return codes matched default.
These operation counts include two HEAD and one OPTIONS operation omitted
from the generator's console totals of 1160 and 1163 respectively.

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

### OpenAPI reproducibility

With FastAPI 0.165.2, `app.routes` contains lazy included routers. The shared
generator's ID stabilizer visited only top-level `APIRoute` instances, leaving
FastAPI to derive included multi-method IDs from the first member of an
unordered method set. In isolated renders, `PYTHONHASHSEED=1` versus `2`
changed exactly eight `operationId` values in **each** variant: GET, PUT,
POST and DELETE on `/api/v1/components/ext/{component_id}` and its `/{subpath}`
child. The shared ID stem ended in `get` versus `post`. Receiver configuration
was constant within each comparison. With seed 1 fixed, changing local dates
from December 23 to 24 (`Etc/GMT+12` to `Pacific/Kiritimati`) changed no bytes.

The shared `scripts/gen-controller-openapi.py` now traverses effective included
routes before applying the existing sorted-method rule. Explicit IDs and
include prefixes are preserved. The working-tree wrapper is unchanged. Both
entry points produced identical bytes for each variant with seeds 1 and 2
across those dates. Appending one space to either isolated file still made
`--check` fail.

An isolated replay of `.github/workflows/controller-openapi.yml` used Python
3.13.16, FastAPI 0.135.3 and Pydantic 2.12.5. With these pins, FastAPI
flattens included routers. Both seeds regenerated the tracked
`docs/openapi-controller.json` byte-for-byte. The candidate toolchain uses
FastAPI 0.165.2; its working-tree digests are listed separately above.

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
`d1c64a8e1d49fb0626c63cc868f3d7310714b7fae36391c9ece6c292d4f475e1` (default)
and `b0f8f47b10939ba48060c5ff26aef685ae8db7836e11de214efbff81c3164330`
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
| `signoff.unsigned` | fail | The checker requires `media Codex` and a valid `YYYY-MM-DD` date in `capabilities/media/SIGNOFF.md` (currently blank date). |
| `signoff.stale_abi` | fail | Updated sign-off reviewing ABI **1.6**, not ABI 1.4. |
| `signoff.stale_revision` | fail | Updated sign-off reviewing A4.9 / SDK revision **9**, not A4.7 / lower revision. |
| `signoff.credential_blocker_still_open` | fail | Record resolution of the direct-stream singular-credential blocker (ordered multi-source `context.credentials` correction with canonical and `/emby` vectors) or explicitly accepted narrower behavior. |
| `manual.formal_b1_required` (`formal_b1`) | manual_required | Completed B1 handoff artifact/row for Kiro → media Codex covering `ozma-capability`, K-core, K-video-streams, K-media with revisions/gaps and ABI 1.6 host/worker interop; plan row must record completion, not only a handoff condition. |
| `manual.g_core_unverified` (`g_core`) | manual_required | Differential synthetic lifecycle replay on Rust core plus legacy (register, heartbeat, focus, token rotation, restart), remaining C6/contract cutovers complete, and plan G-core recorded passed; C0 Python baseline alone is insufficient. |
| `manual.rust_parity_required` (`rust_parity`) | manual_required | Rust media worker implementation/parity, shadow reads, and Rust native/WASM owner-trace acceptance trace; update `rust-wire-parity.json` from `acceptance-vectors-pending-rust-implementation` and accept I5 readiness vectors (currently reference-only). |
| `manual.single_owner_rollback_required` (`single_owner_rollback`) | manual_required | Rehearsed single-owner media rollback under load (Python selectable; one owner; storage fencing and stop-then-start handoff) and a rehearsed live-Jellyfin client rollback artifact; no live calls were made by this candidate. |

After the other sign-off findings clear, the checker requires the reviewed A3
inventory SHA-256 to match the generated inventory. A matching checklist still
requires manual owner verification (`manual.signoff_required`).

### Generator open issues (candidate-only; not promoted)

| Finding | Evidence required before closure |
|---|---|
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

- `make media-contract-review` returned 0 in `/tmp/opencode/ozma-media-review.1FFgZfA8`.
  SHA-256 of `report.json`: `d22c91a56db1a9a0f84670cd38c1549811608a9dac0755fc6fd8250dd2ee14b0`;
  `inventory-review.json`: `ca6206c9b3729ce627288542ae8e29e869a19be7b2feb7a7cefd0aa05979df2e`.
  `inventory-review.json` reported `unexpected=[]`. All 440 recorded digests
  (379 controller and 61 other inputs) matched the checkout on rehash. The
  reviewer verified all 32 output digests (16 per variant), including all six
  JSON maps, and both recaptured ownership copies.

- `TMPDIR=/tmp/opencode PATH=$PWD/../ozma/.venv/bin:$PATH python -m pytest -q tests/unit/test_{prepare_media_contract,review_media_inventory,media_cutover,manifest_gen_guard_scope}.py` → **179 passed** in 35.79s.

Earlier validation:

- `../ozma/.venv/bin/python -B -m pytest -q -p no:cacheprovider tests/unit/controller/test_playback_fencing.py tests/unit/controller/test_shared_playback_api.py` → **40 passed**; one Starlette TestClient deprecation warning.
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
  untouched. The mapping lives in the preparation script and its tests;
  see also [inventory-review.md](inventory-review.md).
  The verified artifacts are preserved in a unique
  `mktemp` output directory; the reusable command above always creates a new
  one.
