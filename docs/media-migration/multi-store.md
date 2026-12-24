# Four-store Host recovery qualification

Run from the workspace root:

```sh
CARGO_BUILD_JOBS=2 cargo test --locked --offline -p ozma-capability --test media_multi_store
```

`ozma-capability/tests/media_multi_store.rs` uses a signed ABI 1.6 test manifest,
Unix sockets, `Host`, `CapabilityRuntime`, and `DurableStorageLeases`. Its four
exclusive read-write directories represent the catalog (`media-index`), playback
registry (`playback-registry`), compatibility state (`jellyfin-compat-state`),
and HLS packages (`hls-packages`). Playback is a separate test binding. Distinct
initial epochs (1, 11, 21, 31) make a mix-up between stores observable.

## What the assertions establish

- **Active recovery:** The durable provider creates generation 7 evidence and
  goes out of scope. Each fresh Host attempts serving-phase readmission with one
  defect: missing catalog marker, internally consistent but stale playback pair,
  malformed compatibility epoch, or missing HLS snapshot entry. Each returns
  `Conflict`, leaves no active generation, sends no `Serve`, preserves the
  snapshot bytes, and leaves every table slot vacant at epoch zero. After the
  fixture restores the original evidence, readmission restores all four exact
  epochs and holders. Unload releases them.
- **Rollback and retired restart:** Generation 1 receives four grants. During
  `Health` the probe deletes the playback epoch and returns ready. Host rejects
  activation before `Serve`, unregisters the worker, retires the snapshot, and
  releases all four holders. A fresh generation 2 attempt with the same damage
  gets only `Unregister`, no grants, and no table epochs. The test recreates
  the playback pair from known fixture values. Generation 3 then registers,
  passes health, and serves with epochs 2, 12, 22, 32. The test checks wire
  grants, disk markers, and table writes for each store, rejects generation 1
  writes through the table, and verifies complete release on unload.

## Evidence limits

The readmission probe declares a surviving phase using a fresh runtime. It
checks Host ownership recovery; it has no surviving client grant cache. See
[storage handoff](storage-handoff.md) for the separate killed-Host scenario.
The tests use private temporary directories and a synthetic worker. They do
not open media databases, produce HLS output, or establish production wiring,
writer termination, external manager locking, or filesystem fencing. Assertions
observe ownership at lifecycle boundaries. They cannot establish atomic disk
updates across directories or prevent writes through existing file descriptors.
Fixture repair assumes known good values and an absent writer; it supplies no
production recovery procedure.
