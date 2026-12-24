# Host storage-lease handoff qualification (MEDIA-STORAGE-LEASES)

## Scope

`ozma-capability/tests/media_storage_handoff.rs` exercises the actual Rust
capability host (`Host`), the actual capability client (`CapabilityRuntime`
over a private Unix socket) and `CoreClient::leases()` with a temporary,
synthetic media-shaped storage manifest. Hand-off and orderly restart run at
negotiated ABI 1.2 and 1.6. Host SIGKILL and readmission run at ABI 1.6.
It covers the three storage resources named in
`capabilities/media/contract.md` (`media-index`, `jellyfin-compat-state` and
`hls-packages`), but not the media worker, its SQLite or HLS package stores,
the production manifest, or any live controller state.

All paths are under `tempfile::tempdir()`. The test creates no production
paths, makes no network or provider calls, and uses no operator secrets or
live storage. The opt-in Rust provider API changes no wire contract,
production configuration, manifest, signer or registration.

## Reproduce

Run from the repository root (`ozma-integration-20261218`):

```sh
cargo test --locked --offline -p ozma-capability --test media_storage_handoff
```

Result: `11 passed; 0 failed`:

- `exact_register_grant_handoff_rejects_rival_and_stale_marker_abi_1_2`
- `exact_register_grant_handoff_rejects_rival_and_stale_marker_abi_1_6`
- `restart_continues_epoch_on_disposable_storage_and_refuses_old_writer_abi_1_2`
- `restart_continues_epoch_on_disposable_storage_and_refuses_old_writer_abi_1_6`
- `killed_host_readmits_survivor_then_refuses_stale_epoch_abi_1_6`
- `failed_readmission_preserves_incumbent_abi_1_6`
- `verified_restore_requires_exact_records_and_is_atomic` (direct provider test)
- `failed_publication_never_registers_or_displaces_ownership`
- `corruption_during_health_rolls_back_before_serve`
- `retirement_failure_blocks_handoff_and_retains_reservations`
- `fenced_owner_requires_retired_restart_and_new_epochs`

The ABI tests set the synthetic manifest contract minor and host core
descriptor to the target minor (`2` or `6`) and then assert
`connection.core.minor() == target` and
`host.negotiated_minor(capability, generation) == Some(target)`. The 1.2
case preserves the legacy negotiated path; the 1.6 case exercises the
candidate ABI 1.6 path with the same lifecycle assertions.

## What the tests exercise

### Exact registration grant and stop-then-start hand-off

The synthetic manifest has three exclusive read-write storage resources:

| ID | Kind | Name | Use | Access |
|---|---|---|---|---|
| `media-index` | storage | `media/index` | exclusive | read-write |
| `jellyfin-compat-state` | storage | `media/jellyfin-compat` | exclusive | read-write |
| `hls-packages` | storage | `media/hls` | exclusive | read-write |

The test attaches a fresh `TableLeases`/`LeaseTable` as the host lease
provider with a test-local resolver mapping each storage resource name to a
directory under the private temporary root. It then verifies, at both
negotiated ABI 1.2 and ABI 1.6:

- **Exact delivery through the client API.** During lifecycle `register`,
  the worker captures `cx.core.leases()`. It equals the external
  `connection.core.leases()` and the exact expected three `LeaseGrant`
  records (storage kind, exclusive epoch `1`, temporary path, no extra
  fields). `check_lease_grants_at` accepts the set at the negotiated ABI
  minor. A route served by generation 1 reports its worker tag and the three
  lease IDs.
- **Generation hand-off.** An update from generation 1 to generation 2 is a
  hand-off because exclusive storage forbids overlap. `Host::activate`
  returns `Serving { generation: 2, replaced: Some(1), unavailable_ms: Some(..) }`.
  The recorded lifecycle order for the old worker is `serve -> drain ->
  unregister`, strictly before the new worker's `register`. The old
  connection closes; old generation phase is `Unregistered`; generation 2 is
  `Serving` and its grants carry epoch `2`. The host lease table has only
  `g2` as holder for all three keys.
- **Exclusive conflict for another capability.** A second synthetic
  capability whose manifest requests storage with the same resource names
  cannot activate while the first capability holds them: `Host::activate`
  returns `conflict` from the grant before the rival reaches `register`.
  The incumbent stays active and the rival has no grant or route.
- **Explicit host gap.** Immediately after activation the host has not
  created any granted directory and has not written `.ozma-lease.json` or
  `.ozma-lease-epoch`. `TableLeases::placeholder` and this resolver only
  return paths and epochs.

### Lease-table checks and cooperative stale rejection

- `LeaseTable::write` accepts the current holder and epoch and returns
  `conflict` for another holder, a stale epoch, and (after hand-off) the old
  generation `g1` with epoch `1` or even a forged current epoch `2`, for all
  three storage resources.
- The **fixture/provider** then creates the three private temporary
  directories and writes `StorageMarker` files (`.ozma-lease.json` plus the
  decimal `.ozma-lease-epoch`) from the delivered grants, matching the marker
  format used by the core provider. A fixture worker checks its installed
  marker with `StorageMarker::check` before each write of a disposable
  plain-text file.
- After generation 2 installs its epoch-2 markers, generation 1's checked
  writes are refused with `conflict` for `media-index`,
  `jellyfin-compat-state` and `hls-packages`, and the files still contain
  generation 2's contents. The new marker epochs on disk are all `2`.
- On clean `Host::unload`, all three leases are released from the host table.

### Restart against disposable storage

A second test creates a first host/worker, installs initial marker epoch `1`
and writes disposable plain-text state into all three temporary directories.
After an orderly `Host::unload` and connection close, it creates a brand-new
`Host` and `LeaseTable` against the same temporary root:

- The fixture seeds each lease-table epoch from the on-disk marker/epoch
  record (as the core's `CapabilityManager::new` does) and calls
  `Host::reserve_generations` with the recorded generation.
- The fresh host admits generation 2 and delivers epoch `2` grants with the
  same temporary paths for all three resources.
- The host does **not** rewrite the disk markers on grant; immediately after
  activation the marker/epoch records on disk still say `1`. Only the
  fixture/provider step writes epoch `2`.
- The new cooperative worker reads the surviving v1 state from all three
  disposable directories, writes v2, and the old worker's checked writes
  fail with `conflict`, leaving v2 intact. The new lease table holds only
  `g2` at epoch `2` and refuses the stale `g1`/epoch `1` pair for every
  resource.

### Opt-in publication failures (ABI 1.6)

The dedicated `DurableStorageLeases` provider runs inside `Host::activate`.
With a rival on the final key, epoch exhaustion, or an obstructed temporary
file for the last marker or snapshot, the worker receives no
register, health, serve or grants. The connection closes, no route activates,
and the table retains even an unrelated key held under the candidate's own
holder identity. Disk writes can be partial. In a separate test the worker
verifies the durable set during health and corrupts one epoch. The Host refuses
serve, unregisters the worker, retires the snapshot and releases the grants.
A retirement write failure during handoff stops the transition with the old
reservations intact and neither generation serving.

### Host SIGKILL and surviving worker readmission (ABI 1.6)

The first `Host` runs in a child process. During activation the provider in
`StorageStart::Provision` mode publishes both marker files for each grant and
the private `StorageEvidence` snapshot before register. The child confirms
generation 1 serves a route and signals readiness. The parent caches the
markers and writes disposable state under all three epoch-1 grants.
The parent kills the child, verifies signal 9 and waits for connection loss.
The same `CapabilityRuntime` survives with its original grants and markers.

The parent supplies the recorded generation and launch handle to a fresh
`Host::readmit` with `registered = true`. The table is empty through reconnect.
During activation, before health and serve, the host calls `LeaseProvider::restore`.
The parent opens the child's durable snapshot through a new `StorageEvidence`
and installs `DurableStorageLeases` with `StorageStart::Readmit(1)`.
The source verifies the resolved resources and both disk markers against the
snapshot. The provider restores ownership in one table transaction without
using the worker's cache, seeding epochs or manually inserting holders. See
[local recovery](storage-recovery.md) for its trust and fencing requirements.

The survivor sends `hello.readmit` with phase `serving` over a new private
Unix socket. Both ends confirm minor 6. Health and serve repeat without a
second register. The original grants remain available, the route responds,
and the worker reads and updates each file at epoch 1.

The provider retires generation 1's snapshot during handoff. Generation 2
receives epoch 2 on the same paths after the provider replaces the markers
and records the successor. After replacement, both the table
and the cooperative write helper refuse the old holder and also refuse
epoch 1 with the **current** holder identity. All three files retain the
replacement's bytes. Unload retires generation 2 before clearing the holders.

### Verified restoration and refusal paths

The opt-in source supplies the complete set of resource IDs and persisted
table grants. The backend must verify provenance, workload identity and
freshness: a fresh table cannot detect a replay of an internally consistent
old snapshot. The resolver supplies the expected key only. Neither resolver
delivery fields nor the table's current epoch can supply missing evidence.
`TableLeases` checks capability, generation, resource IDs, unique keys, kind,
use and epoch range. Exclusive epochs must be positive. Different keys may
legitimately have the same epoch.

Under one lock the table checks every grant before applying any. It refuses
older epochs, replay of a released exclusive epoch, conflicting owners and
epoch changes beneath live holders. Exact repeat restoration is idempotent.
The tests check malformed and incomplete sets, a conflict on the last key,
and preservation of an incumbent's grants and route. For the opt-in provider,
readmission requiring a hand-off fails before retiring a serving generation.
Normal updates retain their stop-then-start behavior.

Without a source, `TableLeases` retains its previous no-op restore behavior.
`ControllerLeases` delegates ownership to the controller's switch procedure;
it supplies no verified readmission source and is unchanged.

## Host/crate guarantees versus extra fixture checks

| Area | Driven by the actual host/client in this test | Extra fixture/provider check (not automatic host enforcement) |
|---|---|---|
| Manifest to grant set | ABI 1.1+ `register` carries one record per manifest resource; capability runtime validates the set; `CoreClient::leases()` exposes it | Synthetic manifest (including `hls-packages`), target ABI minor choice, and test-local storage resolver mapping resource `name` to `tempdir` paths |
| Exclusive ownership | `TableLeases`/`LeaseTable` refuses a second holder; rival capability activation returns `conflict` before `register` | The rival is a synthetic second capability; real resource identity depends on core policy mapping names to the same `ResourceKey` |
| Epochs and hand-off | Exclusive grants increment; `Host::activate` stops, drains and unregisters generation N, releases its leases, then grants N+1 with a new epoch | Epoch seeding from disk after restart is done by the fixture via `LeaseTable::seed_epoch`, as the core provider must do |
| Lease-table write check | `LeaseTable::write` accepts only the current holder and epoch (`conflict` otherwise) | A provider/worker must actually call it; the host does not invoke it on file writes |
| Storage directories/markers | Opt-in `DurableStorageLeases` publishes markers and evidence before register; ordinary `TableLeases` leaves paths alone | Fixture provisions private directories, installs markers in the ordinary provider tests and checks markers before writes |
| Stale-writer refusal | Host refuses the stale holder in the lease table; the old connection is closed and unregistered | `StorageMarker::check` in the fixture is cooperative; a stale/inattentive process or direct filesystem write is not intercepted or blocked |
| Orderly restart | Fresh host/table can continue generation numbering via `reserve_generations` and grant the next epoch when the table is seeded | Fixture performs unload/recreate in one process |
| Host SIGKILL | `Host::readmit` and `hello.readmit` resume the registered generation; the opt-in provider restores the whole set during activation without redelivering grants | Parent retains the launch record and reopens the killed child's private `StorageEvidence` snapshot |

## Explicit gaps and non-claims

This **advances** `MEDIA-STORAGE-LEASES` with isolated host-level evidence for
formal ABI 1.1+ `register` lease delivery through `CoreClient::leases()` at
both negotiated ABI 1.2 and candidate ABI 1.6, and stop-then-start exclusive
hand-off. It does **not** close the item or qualify production media storage
fencing.

- **No mandatory storage fencing.** The host grants paths and epochs and
  tracks holders in memory. It does not lock files, open SQLite exclusively,
  check a fence on syscalls, or prevent an uncooperative old worker from
  writing after its lease is handed off. On a conventional host the marker
  check is cooperative, as the existing core/grid implementation documents.
- **No media worker or real stores.** The test does not run the Python or
  Rust media worker, open `OZMA_MEDIA_INDEX_PATH`/`OZMA_JELLYFIN_COMPAT_DB`,
  touch a real HLS package root, exercise SQLite WAL/journal/reopen, or
  implement the compatibility-store hand-off M0 fixture or the HLS
  package/session restart rule. Those remain as recorded in
  [compat-reopen.md](compat-reopen.md), [process-handoff.md](process-handoff.md)
  and the media contract open issue.
- **Limited crash scope.** SIGKILL targets the synthetic host after completed
  writes. Worker death, interrupted writes, production controller recovery,
  production recovery record verification, power loss, network filesystems and mandatory
  cross-process or cross-host fencing remain unqualified. Marker checks and
  file writes are separate operations and can race with ownership changes.
- **No production path or enforcement claim.** The manifest, resolver,
  marker-writing provider step, disposable files and restart seeding are
  synthetic test fixtures. The actual core provider
  (`ozma-controller/src/selection.rs`) writes markers and seeds epochs for
  its configured capabilities, but no production media worker integration or
  live cutover is exercised or changed here.
