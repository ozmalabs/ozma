# G — Scoped graph snapshots and delta recovery

Proposed read contract for [A](authority.md). Start with one controller's authorized routing graph. Keep the existing session event socket as a wake-up hint for session views: [`events_socket`](../../ozma-api/src/router.rs) filters by session and continues after `Lagged`. [`media_index.py`](../../controller/media_index.py) already binds catalog pagination to scope, filters and snapshot revision. Reuse those validation principles; a catalog page token cannot resume an event stream.

Project [GraphBuilder](../../controller/routing/builder.py) results using [directional port identity](../../controller/routing/core_plan_refs.py): scope, device, connector, port and direction. Key edges by scoped identity and include both endpoints. Publish nodes before dependent edges, remove edges before endpoints and suppress edges to private nodes. Each completed batch carries the resulting opaque graph revision and observations retain source and freshness. A cursor cannot substitute for the [revision checked at admission](../core-plan-contract-c1.md). Until the producer can establish that revision, mark the graph observational only.

## Contract

`read(view, filter, cursor?, limit)` authenticates on every call. Bind an opaque, integrity-protected cursor to issuer, stream epoch, authenticated principal and audience, view/schema version, normalized filter, effective visibility revision, exclusive resume position and expiry. The cursor grants no access. Apply the SDK's [separate disclosure and replay controls](../../sdk/spec/prose/core/control.md) before computing visible changes, counts or continuation hints.

| Result | Required behavior |
| --- | --- |
| `snapshot(items, next)` | With no cursor, read a consistent authorized projection and its watermark together. Stage bounded pages pinned to that cut; page continuations are distinct from the final resume cursor. Replace the old projection only on completion. |
| `delta(from, changes, next, more)` | Return a contiguous interval after `from` through `next`, in issuer order. Each atomic batch carries a stable ID and ordered `put(scopedKey, revision, fullValue)` or `remove(scopedKey)` changes. Remove only previously visible keys, including exits from the filter. Preserve batch boundaries across pages. |
| `reset(reason)` | On lost history, expired cut, changed scope, incompatible schema, unknown epoch or inability to prove continuity, discard the affected view and bootstrap again. Use a generic invalid-cursor error for malformed or foreign tokens. Denied access clears the view and ends reads. |

Positions belong to one visible stream. Keep internal offsets private; hidden writes must not produce observable sequence holes or reveal activity through pagination. Empty reads may refresh a cursor. Never infer continuity from timestamps or compare revisions across issuers.

## Producer and consumer

* Commit state and a bounded change journal together, or invalidate the epoch whenever coverage is uncertain. Retain deletions through the replay floor. If a page, queue or atomic batch exceeds negotiated limits, signal reset or reject the view as too large. Never silently truncate. Until journaling exists, serve snapshots only.
* Persist projection and `next` atomically. Ignore a duplicate already committed batch; reject any other `from` mismatch, missing dependency or unknown operation. Resume from the last durable cursor, then reset if history is unavailable. Poll periodically and on reconnect even without hints. A lagged hint requires a read; a lagged journal producer requires reset.
* Recheck visibility before every page and live delivery. On loss of access or freshness, suppress stale content immediately and purge disallowed cached values. Replay updates read models only; live media, input, commands and credentials stay outside the journal.

**Qualification.** Write during snapshot pagination, drop the final notification, duplicate and reorder pages, and crash before cursor commit. After recovery compare with a fresh snapshot at the same cut. Force overflow, compaction and restart without a journal; require explicit reset. Swap users or filters and revoke between pages; verify no former values, private keys, hidden counts or usable foreign cursors escape.
