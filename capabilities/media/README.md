# Media capability migration evidence

**Status: K-media generated, awaiting media Codex sign-off.** Python remains
the reference for controller behaviour. The [Rust probe](../../ozma-media-probe/README.md)
and [playback intent core](../../ozma-media-intent/README.md) are separate from
the controller capability port. Before handoff, reconcile the generated inventory,
wire revision and M0 vectors against the [qualification record](../../docs/media-fulfilment-plan.md).
The M0 row records a previous capture. The [generated inventory](inventory.json)
identifies A3 `f1c5021806…`; [the sign-off worksheet](SIGNOFF.md) names
`434842ecd7…`. Resolve that mismatch before accepting the checklist. Do not infer sign-off,
worker readiness or cutover from a generated contract or a client test.

| Gate | State |
|---|---|
| M0 (media Codex) | Fixture criterion met at A3 controller inventory `2932c913…` (media plan, *Rust migration qualification status*). The broader scope/fault, provider-adapter, event/RPC, granted-resource and receiver matrix stays open in `fixtures/m0/coverage.json` (`contract_handoff_open`). |
| K-media (Kiro, media Codex) | Contract generated: [`manifest.json`](manifest.json), [`contract.md`](contract.md), [`contract.schema.json`](contract.schema.json) from [`overrides.json`](overrides.json). Sign-off: [`SIGNOFF.md`](SIGNOFF.md), not yet signed (open issue MEDIA-SIGNOFF). |
| B1 handoff, R-media.impl, R-media.cut | Not started; see `docs/controller-capability-migration-plan.md`, Lane D. |

## Files

| File | Kind | What |
|---|---|---|
| `overrides.json` | handwritten | Route auth (Jellyfin credential routes), RPC methods and schemas, resources, the `ozma-media-probe` library record, precedence review, open issues. The only file to edit; regenerate after. |
| `manifest.json`, `contract.md`, `contract.schema.json` | generated | `python3 tools/controller_migration/manifest_gen.py --cap media` (or `--all`). |
| `inventory.json` | generated | The A3 route snapshot in media Codex's `media-inventory/1` format: 38 media-owned paths, 87 Jellyfin-compatible handlers absent from both OpenAPI documents, 47 video-streams paths, module lists, `snapshot_sha256` (SHA-256 of the canonical JSON without that field). It is now written by the generator with the contract, so `--check` fails when it is stale. |
| `fixtures/m0/*.json` | copied | Byte-for-byte copies of media Codex's M0 capture (`docs/media-migration/m0/fixtures/`). Provenance, digests and the capture command in `fixtures/PROVENANCE.json`; the generator checks each copy against its digest and lists them in `contract.md`, *Fixtures*. Recopy after a new capture; never edit the copies. |
| `fixtures/scenarios.json` | media Codex | The earlier scenario index that maps parity cases to Python tests. It is not a capture. |
| `SIGNOFF.md` | handwritten | The checklist media Codex confirms. |
| `manifest.draft.json` | superseded | The former generator draft. Nothing writes or reads it now; it can be deleted. |

## Verify

```sh
python3 tools/controller_migration/capability_map.py --check
python3 tools/controller_migration/manifest_gen.py --check --cap media
python3 tools/controller_migration/manifest_gen.py --verify --cap media --sdk ../ozma-wt/sdk-a45
python3 docs/media-migration/m0/capture.py --check
```

## Decisions carried from media Codex

- Video-streams exposes no RPC to media.
- Probe, presentation formats and FFmpeg inventory become the standalone
  library `ozma-media-probe`, owned by media, consumable by video-streams, with
  no dependency on `ozma-media` or `ozma-encode`.
- The media → video-streams A3 edge is a library edge. The generator drops the
  contract requirement because every A3 reason for it is a use of the library
  API (evidence table in `contract.md`, *Libraries*). `R-media.cut` then needs
  the qualified library, not video-streams served, once media Codex signs
  SIGNOFF.md.
- Stream and media bytes stay on `ozma-transport`; the media capability owns
  policy and control (MEDIA-BYTES lists the routes that still return bytes).
