# Mesh vault controller policy prototype (V5 / V7)

Standalone Rust simulation for the proposed controller integration
and OzmaOS mesh distribution design. No installed profile or controller uses it.

```sh
cargo test --offline --locked
cargo clippy --offline --locked --all-targets -- -D warnings
cargo fmt --all --check
```

`fixture::Scenario::personal()` provisions node 1 as writer and enrolls node 2
as client. `Scenario::service()` reverses those roles in a separate vault with
a workload principal and delegation-only item operation. Both registrations
are hidden by default. Example using the public fixture:

```rust
use mesh_vault_policy::{fixture::Scenario, Change, Operation, Replica};

let mut s = Scenario::personal();
assert_eq!(s.decide(), Ok(Operation::Use));
let mut replica = s.approve_and_provision().unwrap();
let commit = s.commit(1, Change::Put(s.request.item));
replica.apply(&s.policy, s.context, commit).unwrap();
let trusted = replica.checkpoint(); // simulate separate protected storage
let restored = Replica::restore(&s.policy, s.context, replica.snapshot(), Some(&trusted)).unwrap();
assert_eq!(restored.sequence(), 1);
```

## Durable controller policy

`controller::PolicyStore` uses a dedicated directory outside both nodes and
their metadata witness. Its `policy-v1.json` contains the complete registration
(including epoch), enrolled devices, approved replicas, permanent removals and
canonical directory binding. The **expected checkpoint** is an independent
full byte copy, including changes that leave the epoch unchanged. Protect the
latest copy and its deployment association outside all four directories.
The caller supplies it on every restart and update. Never obtain it by reading
the policy file or the node witness.

```rust
use mesh_vault_policy::{controller::{Action, PolicyStore}, fixture::Scenario, Error};
let root = tempfile::tempdir().unwrap();
let store = PolicyStore::new(root.path().join("controller"));
let s = Scenario::personal();
// One-time administrative provisioning. This variable models independent storage.
let mut expected = store.provision(s.policy).unwrap();
expected = store.update(&expected, Action::ApproveReplica(2)).unwrap();
expected = store.update(&expected, Action::Revoke(2)).unwrap();
let reopened = PolicyStore::new(root.path().join("controller"));
let policy = reopened.restart(&expected).unwrap();
assert_eq!(policy.epoch(), s.grant.epoch + 1);
assert_eq!(policy.capability(s.context, s.request, Some(s.grant)), Err(Error::Denied));
assert_eq!(reopened.update(&expected, Action::Enroll(2)), Err(Error::Denied));
```

Use a new directory with an existing trusted parent for `provision`. Serialize
all operations. After each successful provision or update, durably replace the
independent checkpoint **before** acknowledging the operation or serving any
decisions. External checkpoint persistence is the harness's responsibility.
`restart` returns an ordinary in-memory `Policy` for immediate use with existing
APIs. Discard it after use; direct mutations are volatile. Use `update` for
administration. Obtain fresh verifier observations separately on each decision.

Publication syncs an `uncertain` marker, writes and syncs `pending`, renames it,
syncs the directory, removes the marker and syncs again. Missing or mismatched
evidence, markers, invalid records and uncertain writes require stopping for
external review. A crash between policy publication and checkpoint replacement
can leave mismatched copies. Never bootstrap on restart failure or reuse a
cached policy. Suspend service if revocation fails, including epoch exhaustion.
The same trusted filesystem assumptions as below apply. Matching rollback of
both policy and checkpoint remains undetectable with unsigned `restart`.
There is no atomic cross-store update or automatic recovery.

### Signed controller restart

`PolicyStore::restart_signed(pin, Some(evidence))` accepts a `controller::CheckpointPin`
from independent trusted configuration and a `controller::SignedCheckpoint`
containing the exact checkpoint bytes and a detached 64-byte Ed25519 signature.
Pin the 32-byte public key, complete `Scope` and exact latest nonzero generation
outside the rollback domain. Never infer them from the evidence. Missing pins
must stop the caller before restart. Missing evidence, invalid signatures and
scope mismatches return `RecoveryRequired`. Verification uses `ed25519-dalek`
strict verification and then `restart`, including marker and directory checks.

An external signer signs `controller::checkpoint_message(scope, generation, checkpoint)`:
ASCII `mesh-vault-policy/checkpoint/v1` followed by one zero byte, then mesh,
tenant, vault, authority and generation as big-endian u64s, then the raw SHA-256
digest of the full checkpoint. Sign only approved provision/update results.
Allocate a unique generation starting at one for each publication, including
same-epoch changes. Never reuse or wrap it. Durably advance the independent
monotonic pin and publish matching evidence before serving decisions. Stop for
review on partial publication or exhaustion. Rolling back the pin together with
the policy and evidence defeats freshness checks.

This is an opt-in restart API. Existing `update` and `Recovery::open` still
require independently trusted bytes; verify the current signed checkpoint first
under the same serialization lock if using those APIs with detached evidence.
Never fall back to unsigned operation after failure. The crate provides no
signing service. Tests generate ephemeral signing keys in memory.

### Optional local generation store

`controller::GenerationStore::new(path, public_key, scope)` takes a separately
protected directory and an externally pinned Ed25519 verifier and full scope.
Supply these from trusted configuration on every process start. Use a dedicated
new directory with an existing trusted parent outside the policy, nodes and
witness. Protect its contents against replacement, deletion and rollback
independently of those stores. Directory checks cannot enforce storage isolation.

1. Once, immediately after `PolicyStore::provision`, call
   `generations.provision(&store, &checkpoint, sign)` with its trusted result.
   The callback signs the supplied `checkpoint_message` bytes and returns
   `Result<[u8; 64], Error>`. Keep private keys outside the store. Generation
   one and its verified signed checkpoint are published in `generation-v1.json`.
2. In a fresh process call `let current = generations.restart(&store)?;`.
   This rereads and verifies the stored generation, detached signature, exact
   policy and directory bindings. Use `current.policy()` immediately, or pass
   `current.pin()` and `Some(current.evidence())` to `Recovery::open_signed`.
3. For administration use only `generations.update(&store, current.pin().generation,
   action, sign)`. It verifies the current state again and requires the exact
   expected generation. Each successful update advances by one, including
   same-epoch changes. Exhaustion stops updates. Discard prior snapshots and
   recovery handles on change. Serialize all access across processes and stores,
   including the signer callback; the generation check provides no locking.

Before writing an update the controller syncs `uncertain` and its directory.
It publishes policy, obtains and verifies the signature, then syncs and renames
the pending generation record before clearing the marker and syncing again.
Missing or invalid records, mismatches, `pending` or `uncertain` block restart.
Stop for independent review after any uncertain write or signing error. Never
clear markers, rebootstrap or use the unsigned APIs to bypass failure. A crash
after marker removal can lose the acknowledgement of a committed operation.
There is no atomic transaction across directories. The Linux filesystem and
trusted path assumptions below apply.

Monotonicity depends on protection of the local generation directory. A coordinated
rollback of policy and generation record to matching signed copies at the same
paths passes verification. Even restoring the generation record alone can pass
if policy bytes recur. Stronger freshness requires independent rollback-resistant
storage. `tests/generation.rs` exercises process restarts and an exit during
signing; it does not simulate power loss.

## Combined recovery

Use `recovery::Recovery` after provisioning the policy and durable nodes below.
Supply the independently protected checkpoint and paths for the same deployment.
Every call reloads the exact policy, checks the live identity against the full
identity pinned at provisioning, and verifies the witness and both node files.
Supply fresh `Context` observations each time. As with direct replication,
metadata operations can run while locked.

```rust
use mesh_vault_policy::{controller::PolicyStore, fixture::Scenario, local::Nodes,
    recovery::Recovery, Change, Outcome};
let root = tempfile::tempdir().unwrap();
let store = || PolicyStore::new(root.path().join("policy"));
let nodes = || Nodes::new(root.path().join("writer"), root.path().join("replica"));
let trusted = root.path().join("trusted");
let mut s = Scenario::personal();
s.policy.approve_replica(2).unwrap();
let deletion = s.commit(1, Change::Delete(9));
let expected = store().provision(s.policy).unwrap(); // protect separately
nodes().provision_trusted(&store().restart(&expected).unwrap(), s.context, 2, &trusted).unwrap();
let reopen = || Recovery::open(store(), nodes(), &trusted, &expected, s.context).unwrap();
let mut session = reopen();
session.append(s.context, deletion).unwrap();
assert_eq!(session.replicate_next(s.context), Ok(Some(1)));
drop(session);
assert_eq!(reopen().acknowledge_deletion(s.context, deletion), Ok(Outcome::Applied));
assert_eq!(reopen().deletion_acknowledged(s.context, deletion), Ok(true));
```

Serialize all operations across stores. A handle tracks its own successful node
writes. A different handle's write, including an acknowledgement with unchanged
sequences, or a policy change even within an epoch invalidates the old handle.
Stop on mismatch. After independently confirming the current deployment state,
reopen with its latest checkpoint. This adds no cross-store transaction or
protection against joint rollback of data and trusted evidence.

## Local storage and ordered delivery

`local::Nodes` takes two independent, private directory paths with existing
parents. `provision` requires new directories, a fresh external `local::Witness`
and a currently approved destination. Each directory gets `metadata-v1.json`.
The writer stores an ordered commit journal and its expected destination state;
the replica stores just its own applied snapshot, including tombstones. These
are plaintext synthetic metadata. Never supply real secrets or identifying data.

`append` checks an already verified commit using `Replica::apply` and publishes
only the writer file. `replicate_next` reads the next journal entry, checks it
again under live policy and publishes only the replica file. `Ok(None)` means
caught up. Both nodes must be available even to append. An epoch change can
strand queued entries: stop for external reconciliation; never skip or relabel
them. A partition or removal blocks restart and delivery. See `tests/local.rs`
for both custody scenarios and restarts between individual deliveries.

### Durable node metadata witness for controller restarts

The administrator must independently provision and protect a third storage
location and configure its path outside both nodes. Use three distinct, new
directories with existing trusted parents and UTF-8 paths. Only the controller
should be able to change witness storage. The harness assumes those permissions
and storage independence; it cannot enforce them. Paths are stored in plaintext.

```rust
use mesh_vault_policy::{fixture::Scenario, local::Nodes, Change};
let tmp = tempfile::tempdir().unwrap(); // test only: simulates separate storage
let root = tmp.path();
let trusted = root.join("trusted");
let nodes = Nodes::new(root.join("writer"), root.join("replica"));
let mut s = Scenario::personal();
s.policy.approve_replica(2).unwrap();
// Explicit administrative bootstrap, once per new deployment.
let mut w = nodes.provision_trusted(&s.policy, s.context, 2, &trusted).unwrap();
nodes.append(&s.policy, s.context, s.commit(1, Change::Delete(9)), &mut w).unwrap();
drop(w);
// After restart, independently obtain current policy, context and trusted paths.
let mut w = nodes.open_trusted(&trusted).unwrap();
let (head, replica) = nodes.restart(&s.policy, s.context, &w).unwrap();
assert_eq!((head, replica.sequence()), (1, 0));
assert_eq!(nodes.replicate_next(&s.policy, s.context, &mut w), Ok(Some(1)));
let deletion = s.commit(1, Change::Delete(9));
assert_eq!(nodes.deletion_acknowledged(&s.policy, s.context, deletion, &w), Ok(false));
nodes.acknowledge_deletion(&s.policy, s.context, deletion, &mut w).unwrap();
drop(w);
let w = nodes.open_trusted(&trusted).unwrap();
assert_eq!(nodes.deletion_acknowledged(&s.policy, s.context, deletion, &w), Ok(true));
```

`open_trusted` checks witness format, markers and canonical path bindings.
`restart`, `append` and `replicate_next` recheck the stored witness against the
handle and both node files against its full journal and replica snapshot. Never
derive the trusted path from node data or retry failed recovery with bootstrap.
The original `Witness::default()` and `Nodes::provision` remain memory-only;
losing that controller requires external recovery.

### Explicit deletion acknowledgement

`provision_trusted` pins the destination's full identity (mesh, tenant, device,
principal and generation) in the witnessed writer journal. Delete delivery on
these deployments requires that identity. Memory-only and older journals without
a pinned identity cannot record or report acknowledgements (`RecoveryRequired`).
There is no automatic migration or identity rebinding.

Delivery alone never acknowledges a deletion. Both acknowledgement calls reopen
both nodes against the durable witness and require current replica approval,
the pinned identity, live authority, and the exact current-epoch `Delete` commit
at its original journal sequence. An undelivered delete returns `Gap`. The
replica must retain the item's tombstone at that sequence, even if unrelated
commits have advanced its head. `deletion_acknowledged` returns `Ok(false)` for
a verified tombstone awaiting acknowledgement. `acknowledge_deletion` records
its sequence in the writer journal and durable witness (`Applied`); a verified
retry returns `Duplicate`. Neither operation advances the replication sequence.
Epoch changes invalidate old acknowledgements for current decisions. Never
relabel a deletion or treat an error as confirmation.

This records only the controller's observation of local replica metadata.
It retains the tombstone and history indefinitely, triggers no purge, and
provides no evidence of remote erasure, backup expiry or upstream rotation.

### Crash and recovery contract

- Keep the same independent witness across node restarts. Reconstruct `Nodes`
  from the paths and call `restart` with current trusted observations. It returns
  the writer sequence and restored replica, which can lag. Every operation checks
  both files byte-for-byte against the external state before decoding. Formatting
  or serialization changes also fail closed. Never rebuild evidence from disk.
- Before changing node state, durable mode creates and syncs an `uncertain`
  marker and syncs its directory. Publication of each metadata file
  creates `pending` exclusively, writes and syncs it, renames it within the same
  directory and syncs the directory. Bootstrap also syncs parent directories.
  After node sync, it publishes the new witness, removes the marker and syncs
  the witness directory before acknowledging. A surviving marker always blocks
  recovery. A crash after marker removal may leave a committed update whose
  acknowledgement was lost. Recheck state before retrying delivery.
- Missing files, a leftover pending file, mismatched history or snapshot, or a
  missing or uncertain witness block progress. Preserve both directories and
  evidence for independent recovery review. Do not promote a temporary file,
  re-provision, or choose the highest sequence. There is no automated repair.
- A queued old-epoch commit blocks both delivery and further appends. Preserve
  the writer and replica for explicit reconciliation. The controller never
  relabels a stale commit under a new grant. Revocation checks epoch capacity
  before modifying enrollment; an exhausted counter returns an error without
  revoking the device. The caller must suspend service on that failure.
- **No joint rollback detection.** Matching old copies of all three stores at
  the same paths can pass verification. A compromised witness can also authorize
  forged node data. There is no authentication, monotonic hardware counter or
  multi-file transaction. The subprocess tests in `src/local.rs` restart the
  entire simulation between operations and force an exit during publication.
  They do not simulate power cuts or independent network daemons.
- Assumes a single serialized controller, trusted paths without concurrent
  mutation or symlink substitution, and Linux local filesystem rename and sync
  semantics. Full journal rewrites and comparisons cost linear time and space
  per operation. There are no network listeners or background replication tasks.

## Assumptions and limits

`Recovery::open_current` accepts a separately provisioned `GenerationStore`.
It checks the persisted signature, generation and exact policy on every call.
Advancing the generation invalidates existing recovery handles even if an
idempotent administration action leaves all policy bytes unchanged. Reopen
using current evidence. Calls require the same external serialization as the
other recovery APIs. Local generation storage cannot detect coordinated rollback.

`Recovery::open_signed` calls `PolicyStore::restart_signed` before loading the
replica witness. The recovered handle pins the authenticated bytes and checks
them at each operation. A changed public key or external generation requires
the host to close the old handle and reopen with fresh evidence. This entry
point rejects missing signatures without falling back to the unsigned path.
The test reopens a queued deletion, rejects an incorrect generation and checks
that the receipt survives another signed restart. The signature authenticates
policy only; storage and administration of the replica witness remain separate.

`cargo test --offline --locked --test signed_process` runs queueing, delivery,
acknowledgement and retry in fresh OS processes. The parent keeps the ephemeral
signing key in memory and revokes the replica while another deletion is queued.
New processes reject stale evidence and deny recovery under the signed revocation.
The ignored helper runs automatically as a child of the integration test.

- All identifiers and times are synthetic. The harness supplies authenticated
  identities, live authority reachability (`None` models a partition), current
  policy, trusted time, unlock state, accepted delegations and verified writer
  commits. Never deserialize those observations from an untrusted caller.
  Cryptographic verification covers only signed policy checkpoints. There is
  no networking, private key storage or credential storage.
- Each policy instance represents one administratively provisioned vault.
  Enrollment, replica approval and removal are trusted administrative actions.
  Removal permanently blocks that device ID and advances the policy epoch.
  A local authority can remain present without controller connectivity; this
  model has no policy distribution, consensus, automatic failover or cache use.
- Capability is an exact metadata decision only. The authority must separately
  validate live item existence, revision, ACL, consent, session and destination,
  and enforce single use and revocation at dispatch. Replica metadata never
  grants item access. Replication uses separate device approval and can copy
  metadata while locked. No leases, operational audit or real provider adapter.
- Sequence starts at one. Only the latest exact duplicate is idempotent.
  A tombstone permanently reserves its ID, even for an unseen item. A successful
  apply models local acceptance only. Acknowledgement requires the separate
  durable controller operation described above.
- For direct in-memory `Replica` use, retain the latest `Checkpoint`
  independently before treating the change as durable. It copies the full
  metadata state for equality checks, with memory proportional to item count.
  Restore requires exact agreement, including destination and tombstones;
  an older policy epoch in that trusted state can resume under current approval.
  Missing evidence requires recovery approval outside this prototype. Initial
  provisioning must never substitute for restore. Policy rollback detection
  requires the separate current policy checkpoint described above. This does not meet
  the production V5/V7 deployment gates.
