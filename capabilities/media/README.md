# Media capability migration evidence

**Status: M0 partial; K-media and Rust implementation blocked.** Python remains
the reference implementation. No Rust media code, Kiro-generated manifest, or
cutover has started.

## Inventory snapshot

[`inventory.json`](inventory.json) records the A3 working-tree inventory at
controller inventory SHA-256
`5b504329d0912e4873310925a8513af1de88dab55656b89b7a00d068fad3839e`.
Its canonical snapshot SHA-256 is
`83bb529d8e6b29afb589e998f1f3da548d22022afc990fa8efc63d2ee7652e21`.
It includes 38 A3 media-owned paths, all 87 Jellyfin-compatible handlers that
are absent from both OpenAPI documents, and 47 video-streams dependency paths.
Refresh with `python3 tools/controller_migration/ownership_map.py` and
`python3 tools/controller_migration/openapi_working_tree.py` after route or
handler changes; regenerate the snapshot from the ownership map and replace
the hashes in this record. Do not use the separate A4 report's 128 media route
entries as a substitute for the A3 product inventory: the two reports cover
different generated route sets.

## Parity scenarios

[`fixtures/scenarios.json`](fixtures/scenarios.json) maps sanitized parity
cases to the Python reference behavior for scoped catalog reads, provider
failures, ambiguous playback, receiver receipts, lost replies, recovery, and
range delivery. The referenced Python cases are useful current evidence, but
this scenario index is not itself a captured request/response fixture set.
M0 remains open until the cases are replayable from sanitized fixture files at
the recorded inventory hash, with denied-scope and fault outcomes included.

## Blockers and handoff

- A3 is current. A4's current media report has 10 literal/parameter prefix
  ambiguities (`Filters`, `Filters2`, `Latest`, `Me`, and `Public`, including
  `/emby` aliases). Resolve them in the contract before any port.
- The A3 inventory includes all 87 Jellyfin-compatible handlers missing from
  both OpenAPI documents. K-media must represent them explicitly with scopes;
  the shared manifest generator currently does not capture this handler set.
- `docs/media-provider-contract-inventory.md` is an unreviewed working-tree
  artifact. Provider adapters, emitted/consumed events, RPCs, and durable
  resources still need an owned coverage matrix and fixture mapping.
- K-core and B1 are not passed. K-video-streams and K-media do not yet have
  contracts or manifests. Kiro has proposed the fixture layout and the
  revision/hash handoff; its live task state was not visible during this
  coordination check.
- Keep stream bytes on `ozma-transport`; the media capability owns policy and
  control only. Do not add a second playback route or parallel controller
  core.

Implementation gate: start isolated `R-media.impl` only after B1, K-media,
K-video-streams, and their dependency contracts pass. Cutover remains gated on
`G-core`, P1, and a served video-streams implementation, followed by parity,
shadow-read, and single-owner rollback evidence.
