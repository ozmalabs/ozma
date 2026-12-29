# Local OVO1 archive and replay

Run here with Python 3 and its standard `sqlite3` module:

```sh
python3 -B test_archive.py -v
python3 -B verify.py tiles.bin
python3 -B verify.py < tiles.bin
```

`verify.verify(binary_stream)` returns the record count. Each record is a
big-endian u32 length **including** the four-byte big-endian tile ID but
excluding the length field, followed by that tile ID and one OVO1 packet.
The verifier checks live delivery, closes SQLite, reopens it, then compares
ordered tile IDs and every packet byte against an independent temporary copy.
It rejects empty, truncated, discontinuous and over-budget streams. Adjust
`--max-bytes`, `--max-records` or `--max-tiles` for larger full replay tests.

## Contract

* One trusted owner, one publication per SQLite file. Serialize all calls on
  one thread; keep the file and Python objects private to the owner. Authenticate
  upstream and bind the publisher to the current `archive.revision` at grant
  time. `archive.append(revision, tile, packet)` commits the original immutable
  bytes once. `False` indicates stale input or a dependency gap. Request a
  fresh seed on gaps. A forward gap blocks that tile's deltas across restart.
  Epochs and sequences are unsigned and increasing lexicographically per tile.
* `archive.subscribe(revision, consumer, authorize, live=True)` starts at the
  tail. Omit `live` for retained replay through the current tail; `after` is
  an exclusive log ID (see `reader.offset`). `reader.pull()` returns one
  `(tile, packet)` or `None` when caught up. Pull again for new live records.
  Each candidate requires `authorize(consumer, revision, tile, mode)` to
  return exactly `True`; modes are `live` and `replay`. Exceptions deny.
  Use a trusted policy callback and discard handles when a grant ends.
  Denied records, late joins, seeks and missing dependencies require another
  seed for the affected tile. Call `reader.reset(tile)` on decoder failure or
  downstream loss. Validation covers OVO1 framing, geometry and dependencies;
  OVD1 reference and edit verification belongs to the endpoint decoder.
* `archive.withdraw(revision)` removes retained rows and heads and advances
  the persisted revision atomically. Old readers and writes fail. This cannot
  recall delivered bytes or guarantee forensic erasure. Call `archive.close()`
  on shutdown.
* Defaults: 128 MiB of packet bytes, 65,536 records, 4,096 tile heads per
  revision. Reopen with the same limits. Oldest packets expire first, including
  during replay; readers never pin rows. Frequent seeds bound recovery time.
  SQLite pages, free space and rollback journal add storage overhead. Reader
  state scales with tiles per consumer; the host limits concurrent consumers.
