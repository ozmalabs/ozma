# M0 Jellyfin sync viewer-check reconciliation

## Scope

Reconciled only the M0 source fixture
`docs/media-migration/m0/fixtures/jellyfin-sync.json` against the integrated
commit `74ecd54ca` plus the M0 capture patch that mocks Jellyfin's
`/Users/Me` viewer-identity check before paged `/Items` reads.

No copies under `capabilities/media/`, other M0 fixtures, generated
inventories, or signoffs were modified.

## Provenance

- Controller inventory SHA-256 recorded in the fixture:
  `f1c5021806f7c2fcc98ee5a10deddd07df59c7c36042c3ae66db1ac95d483b07`
- Capture source: `docs/media-migration/m0/capture.py`
- Capture source SHA-256:
  `474ef97b9b8b69b28692901d97f3a6ade5f573873583887fff474cfedb516458`
- Fixture before reconciliation:
  `8e83975b50503bdfa7737fb4d8dedce4d97474d52b9155e8a5a28f1a51c811ad`
- Fixture after reconciliation:
  `245fed18880f45cba8bc77d068b13a0522204c050827b20c8faddea330f85089`

The fixture was rendered twice into temporary files under
`/tmp/opencode/m0-viewer-check/` using only
`capture_jellyfin_catalog_sync()` with the same wrapper, sanitization, and
serialization as `render()`. Both renders produced the same SHA-256
(`245fed18880f45cba8bc77d068b13a0522204c050827b20c8faddea330f85089`).

## Semantic delta

The only semantic change is the production viewer-identity probe now preceding
catalog paging. Every exercised case issues `GET /Users/Me` first:

- Full scan: `/Users/Me`, `/Items` (`StartIndex=0`), `/Items` (`StartIndex=1`).
- Incremental scan: `/Users/Me`, `/Items` (with `MinDateLastSaved`).
- Partial failure: `/Users/Me`, `/Items` (`StartIndex=0`), `/Items`
  (`StartIndex=1`, HTTP 503).
- Changed total: `/Users/Me`, `/Items` (`StartIndex=0`), `/Items`
  (`StartIndex=1`, changed total).
- Malformed page: `/Users/Me`, then malformed `/Items`; the recorded
  `request_count` changes from `1` to `2`.
- Credential rejection, forbidden credential, rate limit, server error,
  connection failure, and transport timeout: only `/Users/Me` is requested
  because viewer validation fails before paging.

All `/Items` request queries, result values, sync states, catalog rows, and
error strings are unchanged. `all_requests_read_only` and
`all_requests_viewer_scoped` remain `true`; the scope assertion now accepts
`/Users/Me` in addition to viewer-scoped `/Items`. No unexpected differences
were found before applying the fixture update.
