# Mesh vault controller policy prototype (V5 / V7)

Standalone dependency-free Rust simulation for the proposed controller integration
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

## Assumptions and limits

- All identifiers and times are synthetic. The harness supplies authenticated
  identities, live authority reachability (`None` models a partition), current
  policy, trusted time, unlock state, accepted delegations and verified writer
  commits. Never deserialize those observations from an untrusted caller.
  There is no networking, cryptography, key material or credential storage.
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
  apply models local acceptance only; no deletion acknowledgement protocol,
  guaranteed remote wipe, purge, backup expiry or upstream rotation is modeled.
- After each accepted change the harness must retain the latest `Checkpoint`
  independently before treating the change as durable. It copies the full
  metadata state for equality checks, with memory proportional to item count.
  Restore requires exact agreement, including destination and tombstones;
  an older policy epoch in that trusted state can resume under current approval.
  Missing evidence requires recovery approval outside this prototype. Initial
  provisioning must never substitute for restore. There is no persistent or
  atomic storage, witness authentication, recovery workflow or protection if
  both copies or the controller policy roll back together. This does not meet
  the production V5/V7 deployment gates.
