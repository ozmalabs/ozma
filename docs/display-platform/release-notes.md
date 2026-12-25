# Display platform release notes

**Status:** Fabric implements slices of M0–M7, including the default-on `local` rollout profile:
IR, fonts, and the local repository are on, while importers and network sync
remain off. For milestone definitions see the
[original task ledger](../archive/plans/display-platform-execution-plan.md) (§6.1, §7 and §13).
For current checks see [cross-client comparisons](../display-platform-execution-plan.md).
Read the limitations below before relying on a milestone label.

## Milestone status

| Milestone | State | Release summary |
|---|---|---|
| M0 — Contracts and fixtures | **Done** | Lossless Widget IR, canonical hashing, JSON Schemas, and golden fixtures are shared by Rust and Python. |
| M1 — Local asset repository | **Done** | Local index/cache, install/update/rollback, hash and signature verification, safe archive handling, offline sync policy, and the asset-db router. `retro-gauges` loads unchanged. |
| M2 — Widget repository and Connect boundary | **Client support done; hosted service private** | Local signed-index verification and offline repository client remain public; hosted metadata, object storage, submission/review API, and cloud bootstrap live in private `ozmaconnect`. |
| M3 — IR and translation core | **Done** | IR ↔ `ScreenLayout`/`DisplayDefinition`, semantic adapters, SVG previews, LVGL export/reports, PNG render planning, and a fake-canvas-tested canvas path. Real raster output needs the optional `@napi-rs/canvas` dependency. |
| M3b — Vibe/shape/coherence | **Done** | Versioned taxonomy, shape extraction, source/user/derived keyword separation, advisory coherence reports, repository filtering, Rust/Python parity. |
| M4 — Font subsystem | **Done** | Font metadata, shape/intent matching, TTF/OTF/WOFF2 subsetting, BDF/LVGL export, previews, `fsType`/OFL licence checks, and a Latin/CJK/Arabic/Indic/icon golden corpus. WOFF2 uses Python brotli or a system-lib fallback. |
| M5 — Render adapters and themes | **Done** | Five original themes, SVG gauge/bar/dual/threshold, VU ballistics, sparkline/history and multi-series chart widgets, grid editor, sandboxed third-party widgets, real PNG/JPEG raster, LVGL C/JSON, Adaptive Cards export, and AIDA64 `/panel` generated from `WidgetIR` plus an opt-in Windows shared-memory/registry bridge. |
| M6 — Importers | **Done** | AIDA64/SensorPanel, Rainmeter, Home Assistant, MagicMirror, Grafana, and Adaptive Cards import/export with lossless capture and private-by-default storage. |
| M7 — Hardening and rollout | **Local profile implemented; qualification open** | Licence/checksum/sandbox gate, Ed25519 trust store and signing CLI, browser sandbox/CSP, bounded fuzz regression, migration tooling, performance benchmarks, targeted CI, local repository support and operator docs, and these release notes. The default-on `local` rollout profile is shipped: IR, fonts, and the local repository are on; importers and network sync remain opt-in. Hosted submission/review remains private Connect service work; community widgets use the free Git repository. |

Treat “mostly done” as usable contracts and foundations, not a finished
end-user workflow. See the execution plan §6.1 for the live gap list.

## Feature flags and rollout profile

The default-on `local` profile is shipped. A profile selects defaults; explicit
`OZMA_DISPLAY_*` flags override it. Flags are read by
`controller/display_config.py`.

| Profile | IR | Font translation | Local repository | Importers | Sync |
|---|---|---|---|---|---|
| `off` | off | off | off | off | `offline` |
| `local` (default) | on | on | on | off | `offline` |
| `full` | on | on | on | on | `offline` unless explicitly set |

`local` enables IR, font translation, and the local asset repository without
network access or importer endpoints. `full` adds importers but still leaves
sync at `offline`; select `OZMA_DISPLAY_SYNC_MODE` explicitly to opt into
network sync. `off` preserves the previous all-off behaviour.

| Plan flag | Environment variable | Default |
|---|---|---|
| `display.profile` | `OZMA_DISPLAY_PROFILE` (`off`, `local`, `full`) | `local` |
| `display.ir.enabled` | `OZMA_DISPLAY_IR_ENABLED` | on under `local`/`full` |
| `display.asset_repository.enabled` | `OZMA_DISPLAY_ASSET_REPOSITORY_ENABLED` | on under `local`/`full` |
| `display.asset_sync.mode` | `OZMA_DISPLAY_SYNC_MODE` (`offline`, `installed`, `manual`, `full`) | `offline` for every profile |
| `display.fonts.translation` | `OZMA_DISPLAY_FONTS_TRANSLATION_ENABLED` | on under `local`/`full` |
| `display.importers.enabled` | `OZMA_DISPLAY_IMPORTERS_ENABLED` | on only under `full` |

Related settings:

| Environment variable | Meaning | Default |
|---|---|---|
| `OZMA_DISPLAY_ASSET_INDEX_URL` | Remote signed index URL for opt-in sync | empty |
| `OZMA_DISPLAY_CACHE_DIR` | Offline cache directory | empty (repository default) |
| `OZMA_DISPLAY_ALLOW_UNSIGNED_PACKS` | Accept unsigned local packs | `false` |
| `OZMA_DISPLAY_SIGNATURE_REQUIRED` | Require signed indexes/packs | `false` |
| `OZMA_DISPLAY_TRUSTED_KEYS` | Trusted signing keys (JSON) | empty |
| `OZMA_DISPLAY_MAX_PACK_BYTES` | Maximum pack payload | 64 MiB |
| `OZMA_DISPLAY_MAX_IMPORT_BYTES` | Maximum import payload | 32 MiB |

Booleans are strict (`1/0`, `true/false`, `yes/no`, `on/off`); invalid profile or
boolean values raise `DisplayConfigError` instead of falling back silently.

The profile never weakens package trust. Unsigned first-party packs still require
the explicit `OZMA_DISPLAY_ALLOW_UNSIGNED_PACKS=1` opt-in (or a configured
verifier and a signature). Deployments migrating from all-off should set
`OZMA_DISPLAY_PROFILE=off`; deployments that already set individual flags keep
those explicit choices.

## Behavioural and compatibility notes

- **Wire compatibility is unchanged.** Existing `DisplayDefinition`,
  `ScreenLayout`, and installed widgets continue to load. The IR is stored as a
  compact projection where required; raw source and unknown fields stay in the
  pack.
- **Manifest defaults are applied on read.** Missing `type` and `schema` default
  to `widget_pack` and `org.ozma.asset-pack/1` in
  `AssetPackEntry.from_manifest` and the widget-pack loader.
- **Migration rewrites formatting when it changes a manifest.** Migrated
  manifests are canonical JSON (sorted keys, two-space indent, trailing
  newline). Expect key-order-only diffs in the first migration commit.
- **Unknown fields and option values are preserved.** Migration does not drop
  renderer extensions, options, tags, themes, or custom blocks. Do not use that
  tolerance to smuggle renderer state; namespace extensions and document them.
- **Already-extended manifests are skipped.** A manifest that already carries
  licence, provenance, confidence, capabilities, permissions, assets, and
  checksums is left byte-identical. Use `--force` only when you deliberately
  want to re-normalize it.
- **Hashes are computed only for files that exist.** Declarations for missing
  files are retained so the licence gate can report them. Symlinks, absolute
  paths, drive-qualified paths, backslashes, and `..` components are rejected;
  pack code is never imported or executed.
- **Local installs are more permissive than publication.** Local mode permits
  first-party AGPL (`retro-gauges`); published mode enforces the community
  allowlist. Executable assets require a sandbox declaration.
- **The default profile is local and offline.** IR, fonts, and the local asset
  repository are on; importers are off and sync remains `offline`. Use
  `OZMA_DISPLAY_PROFILE=full` for importers, and set a sync mode explicitly
  before enabling network index access.
- **Offline is the default sync mode.** Enabling any other mode opts the
  deployment into index network access. Sync failures fall back to the last
  cached index.
- **Importers remain private-by-default.** Imported material is not published
  automatically and requires explicit attestation before submission.
- **Connect is a service, not a bundled deployment.** Enabling shared assets
  requires a running Connect instance, object storage, and key management.

## Upgrade and migration

No database or wire migration is required for existing controllers. For a
checkout that still has pre-extension manifests:

```bash
# 1. Inspect what would change. This is the default and writes nothing.
python scripts/migrate_display_packs.py --root controller/widget_packs

# 2. Apply with a backup beside each manifest.
python scripts/migrate_display_packs.py \
  --root controller/widget_packs --write --backup

# 3. Verify. The second run must report changed=0 and produce no diff.
python scripts/migrate_display_packs.py \
  --root controller/widget_packs --dry-run
python scripts/check_display_licenses.py --root . --mode local
```

The JSON report has the shape
`{"checked": N, "changed": N, "skipped": N, "errors": [...]}` and exits
non-zero on any error. `--backup` writes `.manifest.json.bak` before the atomic
replace. To roll back a pack, restore its `.manifest.json.bak` and reinstall or
reload the pack. A manifest is not overwritten if it changed while the script
was running; re-run after reviewing the diff.

Manifests with a schema other than `org.ozma.asset-pack/1` are refused unless
`--force` is passed. Malformed JSON fails closed unless `--force` is passed;
the forced path infers the pack id from the directory name and writes a minimal
v1 manifest, so prefer restoring valid metadata from version control.

Existing installs upgrade in place: `WidgetPackManager` keeps the
`controller/widget_packs/{id}/` layout, and the repository keeps its cache under
`controller/asset_cache/`. Rollback is per pack (current and previous version)
and does not require the network.

## Verification commands

Run the focused gates locally:

```bash
python -m pytest tests/unit/controller/test_migrate_display_packs.py -q
ruff check scripts/migrate_display_packs.py \
  tests/unit/controller/test_migrate_display_packs.py
python -m py_compile scripts/migrate_display_packs.py
python scripts/migrate_display_packs.py \
  --root controller/widget_packs --dry-run
python scripts/check_display_licenses.py --root . --mode local
```

Published-mode validation is expected to fail for the first-party AGPL packs:

```bash
python scripts/check_display_licenses.py \
  --root . --mode published --json
```

Broader platform checks:

```bash
cargo test -p ozma-display-ir -p ozma-fonts
cargo clippy -p ozma-display-ir -p ozma-fonts --all-targets --no-deps -- -D warnings
cargo fmt -p ozma-display-ir -p ozma-fonts -- --check
node --test web/display/*.test.mjs web/display/widgets/*.test.mjs \
  renderer/display_ir.test.mjs
```

The targeted CI workflow is `.github/workflows/display-platform.yml`. It runs
the Python migration/licence gates, the Rust IR/font checks, and the Node
syntax/tests with `permissions: contents: read`; it has no secrets and no
network services.

## Known caveats

- **AIDA64 is best-effort.** Native `.rslcd` is undocumented and opaque by
  design; the importer supports known ZIP/XML/JSON/HTML shapes and retains raw
  source. AIDA64 panel output from IR is not part of this release.
- **Canvas-backed PNG rendering is optional.** The render-plan adapter is
  landed, but an end-to-end canvas run requires `@napi-rs/canvas`; without it,
  the canvas path is not exercised in this checkout.
- **WOFF2 writing needs optional `brotli`.** Without it, TTF/OTF subsetting and
  other export targets still work; WOFF2 write tests are skipped.
- **Connect deployment is operational work.** Models, storage, signed index,
  and APIs are implemented, but there is no bundled production deployment,
  review UI, or key-distribution process. Use Ed25519 keys in production and
  distribute public keys out of band.
- **Browser isolation needs target checks.** Fabric `web/display/sandbox.js`
  creates an `allow-scripts` iframe and validates channel messages. Its
  `sandbox.test.mjs` uses simulated browser objects. Check the actual host
  page, CSP, target browser and any WASM path separately. Keep third-party
  code out of the main origin. Pack and licence checks never execute it.
- **Golden visual parity and performance budgets are not CI gates yet.**
  Browser/AIDA64/LVGL/Adaptive Cards pixel and semantic parity snapshots, fuzz
  targets, and the §10 budgets remain follow-up work.
- **Signature verification is policy-driven.** The licence gate checks licences,
  hashes, and sandbox declarations only. Deployments that require signatures
  must configure a verifier; a signed manifest without a verifier fails closed.
  The default-on local profile does not set `ALLOW_UNSIGNED_PACKS`, so unsigned
  local packs still need that explicit flag or a verifier.
- **The migration script is metadata-only.** It does not rewrite pack payloads,
  sign manifests, publish to Connect, or validate renderer semantics.

## Related documentation

- [Operations](operations.md): sync, cache, install/update/rollback, API.
- [Publishing](publishing.md): manifest fields, licence allowlist, provenance,
  signing, yanking.
- [Authoring](authoring.md): Widget IR, themes, accessibility, size budgets.
- [Importing](importing.md): supported formats and private imports.
- [Fonts](fonts.md): font intent, embedding licences, substitution reports.
- [original task ledger](../archive/plans/display-platform-execution-plan.md): milestone ledger and
  hardening task definitions (`WGT-080`–`WGT-087`).
