# B1 media handoff review packet

**Pending review.** This packet identifies the inputs and decisions for the
[B1 handoff](../controller-capability-migration-plan.md#lane-d-one-sub-lane-per-capability). It does not
record acceptance by either owner. Python remains the sole production writer.

## Inputs to compare

Use Ozma commit `fa9acc3a6fb60b15e6dc4264628e2c550f227df4` for the following
files. The hashes are SHA-256 digests of file contents at that revision.

| Input | File | SHA-256 |
|---|---|---|
| B1 wire | `ozma-capability/src/protocol.rs` | `03f497ab3760001e1b98d90e21df3f2db823ef1eaba69d67124fabe2a7d9bb76` |
| K-core | `capabilities/core/contract.schema.json` | `dbef479883ae7142b686235ec2c1be36a15453d92cb57db83b85668a625b8174` |
| K-video-streams | `capabilities/video-streams/manifest.json` | `d2b84ad37a755990cbec57293ba1fa0e6337abb913185f06da87011416ef30a5` |
| K-media | `capabilities/media/manifest.json` | `185b2ca413594fd92856b73312bcb4ba6ba8879ef8c719a31668cd3662996ae5` |

The checked-in core contract is version 1.6 on **ABI 1.5**. The video-streams
manifest requests 1.5; the media manifest requests 1.2. The [isolated
candidate](candidate.md) generates a different core and media pair on ABI 1.6.
Its 133-route default and 136-route receiver variant must be reviewed separately.
Do not mix generated candidate files with the checked-in fixture provenance.

The [runtime descriptor preflight](descriptor.md) rejects both candidate
tables: they reserve 38 additional routes, add nine topics and omit the
runtime's `mdns.service_changed` topic. Confirm which handlers will actually
serve each reservation before changing the default descriptor. Matching the
core contract version alone does not establish routing compatibility.

The [inventory comparison](inventory-review.md) expands routes into individual
HTTP methods and checks both candidates against the tracked manifest. It
identifies five additions in the default variant and three more for receivers.
No existing operation changed scope or credential order. The comparison
also lists the four additional GPU helpers and stale checklist claims.
This evidence is tied to the reviewed inventory and sign-off file digests.

## Decisions before implementation ownership transfers

1. **Core and host owners:** agree the exact ABI 1.6 revisions and review the
   candidate-only mapping of three `state.nodes.get` edges to `nodes.get`.
   This registry lookup does not confer credential access. Verify ordered
   credentials for canonical and `/emby` routes using the intended worker.
   The host and test workers already exercise negotiation and fixture framing.
2. **Media and video-streams owners:** confirm the `ozma-media-probe` library
   API, including GPU ordering, and validate the port against Python probe and
   format fixtures. Confirm the [candidate-only callback repairs](candidate.md#candidate-only-patch-decisions-to-review-before-promotion)
   before regenerating tracked manifests.
3. **Media owner:** record the exact accepted inventory, settings and secrets,
   resource leases and provider methods. Resolve the [implementation questions](implementation-review.md)
   and review each line of [SIGNOFF.md](../../capabilities/media/SIGNOFF.md).
   A qualifying local test cannot provide a reviewer identity or date.
4. **Receiving implementer:** confirm the worker can use these contracts
   without core changes, or return a specific missing operation to the owner.
   Record the accepted revisions and exceptions in the plan only after that
   confirmation. Keep bytes off capability IPC and keep controller signing
   keys out of the worker.

## Evidence limits

Run `make media-parity-test` with the [external SDK inputs](../media-intent.md#local-acceptance-evidence-2026-12-24)
and regenerate both isolated candidates as described in `candidate.md`.
The Unix worker projects Continue Watching, playback and progress. These reads cannot qualify
provider writes, ownership of the compatibility database, package storage,
or live Jellyfin rollback. A production change also requires G-core,
complete worker parity and an exercised stop-then-start transfer under load.
