# Local storage evidence for TableLeases

`ozma_capability::leases::StorageEvidence` is an opt-in source for one
capability with a fixed, nonempty set of exclusive, overlap-forbidden storage
leases. The disposable test uses `media-index`, `jellyfin-compat-state` and
`hls-packages`. There is no default registration or live media configuration.
Shared, mixed-kind and overlapping manifests fail closed.

## Who establishes ownership

The caller holds the workload manager's `StateDir` lock and serializes all
grant, marker, snapshot, release, fence and readmission operations for the
resources, including operations within the process. Supply a dedicated,
already durable 0700 directory under that private state, separate from all
worker storage. Use the same deterministic, trusted `LeaseResolver` policy
for evidence and `TableLeases`. Only resolve approved directories. Paths must
be absolute and canonical, with stable, trusted ancestors and mounts. The
core must prevent directory replacement, mount aliases and concurrent mutation.
The source rejects two roots with the same device and inode, and rejects a
root nested under another resource root in either manifest order. A parent
lease would otherwise expose the child's writable subtree.

1. On **first provisioning only**, obtain real `TableLeases` grants. Install
   `StorageMarker` for each manifest resource ID, capability, `g<generation>`
   and granted epoch using `StorageMarker::write`. Call `initialize(&table,
   &holder)` before allowing the worker to serve. It verifies sole table
   ownership and both marker files. Never initialize to repair lost history.
2. On restart, independently verify the still-live workload, launch handle,
   signed manifest and non-reused generation against the workload journal.
   Construct `StorageEvidence::new(private_dir, capability, resolver)` and
   install `TableLeases::new(table, policy).with_restore_source(evidence.restore_source(live_generation))`.
   The pinned generation must come from that trusted workload decision.
   `LeaseHolder` alone cannot authenticate a process. The source rereads the
   snapshot on every restore. `TableLeases` rechecks the complete resolved set
   and atomically restores it at the original epochs, rejecting conflicts
   with current or retired table ownership. No new grant is delivered.
3. Before release or fencing, durably `retire(generation)` and prevent further
   admission. Drain and fence the predecessor before granting the successor.
   Preserve epoch high-water marks across restarts before any new grant.
   Install the new markers and call `record(&table, &holder)` before service.
   Replacement requires a retired snapshot, unchanged bindings, a higher
   generation and a strictly higher epoch on **each** resource. Before
   replacement, each retired marker must still name its snapshot capability,
   request ID and `g<generation>` holder and carry an in-range positive epoch.
   The on-disk markers at this point belong to the successor; the private
   snapshot is the trusted source of the predecessor's epochs. An identical
   active record can be retried. On any error stop the transition, keep
   writers out and reconcile under the lock. Never fall back to empty state.

These lifecycle steps are explicit. The restore hook cannot intercept grant
or release, and the provider's release callback cannot report persistence
failure. `ControllerLeases` in the controller delivers manager-planned
implementation leases. The manager owns its switch sequence, markers and
fencing. Do not install this provider alongside it for the same resources or
translate implementation holders such as `rust` into generation holders.

## Failure and trust boundaries

`storage-leases.json` is a versioned snapshot of the whole set, including
each exact manifest request, storage key name, resolved directory, device and
inode, and marker. The storage kind is mandatory. Recovery opens paths from
current policy only. Both `.ozma-lease.json` and the exact decimal bytes of
`.ozma-lease-epoch` must agree with the private record; epochs and generations
are positive and bounded by `MAX_GENERATION`. Missing, malformed, mismatched,
duplicate, partial or retired evidence returns `conflict` without table changes.

Directories must be core-owned and deny group/other writes. Files must be
core-owned, single-link regular files with mode 0600, at most 1 MiB each;
reads reject final symlinks. The snapshot uses the existing same-directory
0600 temporary file, file sync, rename and directory sync sequence. Readers
ignore temporary files. A pre-rename interruption leaves the previous commit
or no commit. A sync error after rename leaves durability uncertain. Snapshot,
workload journal and individual marker renames are separate transactions;
an interrupted update can require operator reconciliation.

This assumes a trusted local filesystem and exclusive core control. Unix modes
cannot isolate a malicious same-UID worker. A coordinated rollback of trusted
state and markers, generation reuse or hostile path races defeat these checks.
The snapshot supplies readmission evidence only. It does not revoke file
descriptors, kill old processes, seed future grants or serialize a worker's
check with its write. Writers must honor fencing before writes; the owner must
quiesce or isolate stale writers before handoff.

The [ABI 1.6 SIGKILL test](storage-handoff.md) reopens evidence created by
the killed host process. The fixture publishes after activation and before
the first storage write; it does not enforce a production pre-serve barrier.
Separate recovery tests simulate interrupted publication, corrupt retired
markers and incompatible directory layouts on temporary storage.

Run `CARGO_BUILD_JOBS=2 cargo test --locked --offline -p ozma-capability --test media_storage_recovery --test media_storage_handoff --lib`.
