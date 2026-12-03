# Device IR release catalog v1

The optional node catalog stores publisher-authenticated Device IR bundles and
records the publishing principal. It is separate from native component
distribution and from node assignment/activation.

## Enablement and authorization

Set `--device-ir-catalog-dir PATH` or `OZMA_DEVICE_IR_CATALOG_DIR=PATH` and
provision v1 Ed25519 publisher public keys with `OZMA_DEVICE_IR_PUBLISHER_KEYS`.
Artifact and embedded-catalog ML-DSA-65 keys use `OZMA_DEVICE_IR_TRUSTED_KEYS`. The node
fails startup if the directory is unsafe, the trust set is empty, or there is
no authenticated principal configuration/API bearer. Catalog routes are
merged into the guarded API router:

- `POST /api/v1/device-ir/releases` accepts a version 1 JSON envelope with a
  `SignedUpdate` and hex-encoded artifact. The caller must have the exact
  `device_ir.publish` grant (or the existing wildcard `*` grant). The publisher
  signature is independently verified against the configured trust keys, the
  signed expiry, metadata, and artifact bytes. A publisher signature does not
  supply the caller's publication grant.
- `GET /api/v1/device-ir/releases` and
  `GET /api/v1/device-ir/releases/{release_id}` require `device_ir.read`.
- `GET /api/v1/device-ir/releases/{release_id}/bundle` requires
  `device_ir.read` and returns the bytes with `X-Ozma-SHA256`.
- `GET /api/v1/device-ir/audit?after=0&limit=100` requires
  `device_ir.audit.read`. `after` is an exclusive event sequence and `limit`
  is bounded to 1–1000. The response reports `next_after` and `has_more` so a
  consumer can page without relying on timestamps.

Release IDs are bounded ASCII identifiers. Re-publishing an identical release
is idempotent. Reusing an ID for different signed metadata or bytes returns a
conflict. The catalog only accepts `DeviceIrBundle` signed releases; it does
not assign, stage, or activate them. Those operations retain their separate
authority checks.

## Durable storage

The catalog root is private (mode 0700 on Unix). Content-addressed bundle
files and the versioned catalog index are mode 0600. Writes use a private
temporary file, `fsync`, atomic rename, and parent-directory `fsync`. A local
process mutex and OS file lock serialize writers. The index commits the release
record and `device_ir.release.published` audit event together; an interrupted
write may leave an unreferenced content-addressed blob, which is not visible in
the catalog. The current cross-process lock uses Unix `flock`; catalog
enablement fails closed on platforms without this lock implementation. Startup
and reads fail closed on malformed indexes, unsafe files,
missing or tampered bundles, and invalid digests. The store has explicit
release, event, metadata, and bundle limits; once a limit is reached, new
publication fails rather than pruning audit history.

## Local audit export

The `ozma-device-ir-audit-export` binary exports one bounded page from a local
catalog into JSONL and returns the durable high-water sequence:

```sh
ozma-device-ir-audit-export \
  --catalog-dir /var/lib/ozma/device-ir \
  --cursor /var/lib/ozma/device-ir-audit/cursor.json \
  --output /var/lib/ozma-device-ir-audit/events.jsonl \
  --limit 100
```

Run it periodically under the node's local service identity. The output and
cursor are local durable files; this command does not send events to a remote
service or reconcile operator assignments. It uses an OS file lock to
serialize concurrent invocations, appends and syncs events before advancing
the cursor, and recovers a cursor that lags the contiguous JSONL sequence after
a crash. A partial final line is truncated before resuming. Keep the cursor
and JSONL sink together as one export state; restoring an older sink while
retaining a newer cursor fails closed. The API and local exporter provide
consumption primitives, while operational alerting/reconciliation and remote
assignment remain separate work.

This catalog remains an opt-in local release store, not an assignment or
activation route.
