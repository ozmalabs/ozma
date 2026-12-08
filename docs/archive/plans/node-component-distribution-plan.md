# Node Component Distribution Plan

## Goal

Allow an Ozma node to discover, download, verify, stage, activate, and roll back
versioned `ozma-component` packages published by its configured controller.
The node initiates all network requests, so this works behind NAT and does not
require an inbound connection, root, a kernel module, or a privileged service.

This plan is for Rust components loaded by the node. It is separate from the
controller's Python component manager and from the free `ozma-widgets` UI/IR
repository. Widget packages are declarative UI assets and should use their own
repository/distribution path; they must not be treated as native libraries.

## Current state

- `ozma-component` has manifests, ABI/dependency checks, a runtime registry,
  dynamic-library loading, and in-process update rollback.
- The crate is not a dependency of `ozma-node`; nodes do not load or manage these
  components.
- The controller's Python `component_manager.py` loads Python plugins from local
  paths. Its local update endpoint is not a node artifact service.
- Node registration and heartbeat are outbound, but there is no component
  catalog polling, package transfer, persistent install store, or update status.
- A SHA-256 digest detects corruption only when the expected digest is trusted.
  Manifest fields such as `origin` or `verified` are not signatures.

## Alpha architecture

1. **Controller publisher and package store**
   - Add a node-component service, separate from the Python plugin manager.
   - Publish immutable package files plus a canonical manifest and signed
     release record. The release record binds package ID/version, target OS and
     architecture, core ABI/version range, dependencies, capabilities, size,
     digest, and signing-key ID.
   - Store artifacts in the controller's configured local/object storage. Add
     authenticated admin operations to upload, list, promote, and revoke
     releases. Alpha promotion can be manual; no public marketplace is implied.
   - Return only releases explicitly assigned to a node or its rollout group.

2. **Outbound node update client**
   - Derive the service origin from the configured controller registration URL
     or accept an explicit component-service URL. Do not reuse `api_token`: it
     authenticates requests *to the node*, not node requests to the controller.
     For alpha, provision a separate, revocable, read-only component-update
     credential only to selected devices, or use a paired node identity if the
     pairing flow can supply one. Send it only to the configured controller
     origin over TLS; do not add a public node listener.
   - Poll a small versioned catalog with the node's ID, current core version,
     ABI, target triple, installed component versions, and last-seen cursor.
   - Support bounded polling/backoff, ETag or cursor-based incremental results,
     request timeouts, download-size limits, and resumable/retryable downloads.
   - Permit administrators to disable updates, pin a component, or select
     manual approval. Default alpha behavior should download and stage, then
     activate only controller-assigned releases under an explicit policy.

3. **Trust and package validation**
   - Verify the schema 2 signed release record against a configured,
     algorithm-tagged trusted release key before trusting its digest or
     metadata. Ed25519 and ML-DSA-65 profiles are supported; schema 1 is
     Ed25519-only behind the explicit legacy flag. Reuse `ozma-component`
     signing/trust-store primitives.
   - Verify package size and SHA-256, archive paths, manifest identity, target,
     ABI, core version range, dependency constraints, and requested capabilities
     before loading any code.
   - Reject unsigned, revoked, incompatible, over-limit, or policy-disallowed
     packages. Never trust a client-supplied filesystem path as an update.
   - Treat native components as trusted code with the node process's privileges;
     signature verification provides publisher authenticity, not sandboxing.
     Third-party native execution stays opt-in for alpha.

4. **Userspace install and activation**
   - Keep cache/state under a configurable node data directory (XDG state on
     Linux, platform app-data elsewhere); operate without root or system-wide
     writes. Use a per-component versioned layout and atomic rename for staging.
   - Add `ozma-component` to the node runtime behind an explicit component
     policy. Load only after validation, initialize and health-check, then swap
     through the registry lifecycle. Preserve the last known-good package for
     rollback and restart recovery.
   - Persist desired, staged, active, failed, and rolled-back states atomically.
     A process crash during activation must recover to a known-good version.
   - Do not hot-replace a dynamic library while executing its code unless the
     loader/runtime can safely guarantee that; alpha may restart the node after
     staging if safe unload is unavailable. The registry's in-process swap is
     not by itself proof that OS library unloading is safe.

5. **Status, rollout, and operations**
   - Report per-node installed version, desired version, last check, result,
     failure category, and rollback result. Exclude credentials and secrets.
   - Add controller rollout controls: assign, pause, pin, revoke, and staged
     cohorts. Keep an audit trail for publisher, approver, artifact digest, and
     affected nodes.
   - Provide CLI commands for status, check, stage, activate, rollback, and
     disable, plus offline import/export for isolated devices.

## Phases and acceptance gates

### D0 — Contracts and threat model

- Define the signed release/catalog schema, canonical serialization, signing
  keys and rotation, target naming, and API versioning.
- Decide whether alpha artifacts are only first-party and make that trust policy
  explicit in config and UI.
- Gate: signature test vectors pass in Rust and Python; tampering, key mismatch,
  revoked release, path traversal, incompatible ABI, and oversized package are
  rejected before dynamic loading.

### D1 — Local node lifecycle

- Wire the registry into `ozma-node` behind disabled-by-default policy.
- Implement persistent state, staging, restart recovery, status/CLI, and rollback
  using local package files before adding networking.
- Gate: userspace-only lifecycle tests cover install, update, failed health
  check, crash recovery, rollback, and no-write-outside-data-dir behavior.

### D2 — Controller distribution API

- Implement immutable signed release publishing, per-node assignments, catalog
  response, bounded authenticated download, revocation, and audit records.
- Gate: authorization, object-size limits, content digest, assignment isolation,
  and signing-key rotation are tested.

### D3 — Outbound node delivery

- Add polling, conditional catalog requests, download retry, signature/digest
  verification, staging, and status reporting.
- Gate: end-to-end test with a node behind NAT, transient disconnects, bad
  signature, interrupted download, and rollback after activation failure.

### D4 — Selected-user alpha rollout

- Enable only for explicitly selected devices/users and first-party signed
  components. Keep manual activation available and have a fleet-wide pause and
  revocation path.
- Gate: documented recovery and offline update procedure; upgrade/rollback
  demonstrated on at least one unprivileged Linux device and one other supported
  target.

## Explicit non-goals for alpha

- Public component marketplace, payments, billing, or arbitrary publisher
  self-service.
- Treating the existing inbound node API token as node-to-controller
  authentication.
- Automatically executing untrusted third-party native libraries.
- Requiring WireGuard, a privileged daemon, inbound ports, kernel modules, or a
  central tunnel for updates.
- Using the native component package mechanism for widget IR or other
  declarative assets.

## Relationship to existing component architecture

`component-architecture.md` describes the controller's Python plugin lifecycle
and remains useful for that system. Its local `{"path": ...}` load/update API
is not a distribution protocol. The Rust node framework should get its own
manifest/release compatibility rules and signed artifact service rather than
sharing that Python manager's implementation.

## Implemented foundation and current gate

The repository now contains the schema 2 release/catalog contract with signed
Ed25519 or ML-DSA-65 algorithm tags, controller publishing/assignment/revocation
endpoints, a one-time issued node-scoped pull credential, and an opt-in node
poller that verifies signatures and stages bounded artifacts in the per-user
component store.
`ozma-node --component-store-status` reports the persisted staged state. The node poller
uses `OZMA_COMPONENT_UPDATE_TOKEN`, `OZMA_COMPONENT_TARGET`, and
`OZMA_COMPONENT_RELEASE_KEYS`; release key entries use
`key-id=64-hex-character-public-key` for Ed25519 or
`key-id=ml-dsa-65-v1:3904-hex-character-public-key`. The list must trust both
the controller's catalog signing key and the component publisher key. Schema 1
signatures are accepted only with `--component-allow-legacy-v1` /
`OZMA_COMPONENT_ALLOW_LEGACY_V1=true` during the migration window. The update
URL defaults to `--register-url` and must be an origin; remote update requests
require HTTPS.
Artifacts are capped at 128 MiB each; the userspace store retains at most 512 MiB
of active and rollback artifacts and prunes unreferenced versions.

Native execution remains disabled unless the operator sets
`--component-execute-first-party` (or `OZMA_COMPONENT_EXECUTE_FIRST_PARTY=true`)
and supplies the same target and trusted keys. Startup activation re-verifies
the persisted release signature, digest, target, ABI, core version, and declared
capabilities. Every requested capability must also appear in the explicit
`--component-capability` allowlist (or `OZMA_COMPONENT_CAPABILITIES`); an empty
allowlist rejects components declaring capabilities. Only `InTree` components
can load. New downloads remain staged until the node restarts. The runtime does
not hot-unload or replace mapped libraries; failed startup activation restores
the previous known-good package where one is available.
Revocation of an already loaded library is recorded as `revoked_pending_restart`;
the currently mapped library remains until restart because the node does not
hot-unload native code. Status retains the failed release ID, version, digest,
and whether it failed or rolled back.

The controller catalog key is configured with
`OZMA_COMPONENT_CATALOG_SIGNING_KEY` (a file containing the raw 64-byte private
key or its hex encoding) and `OZMA_COMPONENT_CATALOG_KEY_ID`. Print the matching
node trust entry with
`cargo run -p ozma-component --bin component_public_key -- --key /secure/catalog.key --key-id controller`.
An administrator provisions a node token at `POST /api/v1/node-components/credentials/{node_id}`
and assigns published release IDs at
`POST /api/v1/node-components/assignments/{node_id}`. Controller authentication
must be enabled and the operator token must have the admin scope for publishing,
assignment, and credential operations. The release signing helper is
`cargo run -p ozma-component --bin sign_component_release -- ...`; it parses
the typed manifest in Rust so semver requirements use the same canonical
serialization as node verification. For example:

```sh
cargo run -p ozma-component --bin sign_component_release -- \
  --manifest component-manifest.json \
  --artifact target/release/libexample_component.so \
  --target-triple x86_64-unknown-linux-gnu \
  --release-id example-component-1.0.0-linux-x86_64 \
  --key-id example-release --key /secure/example-release.key \
  --algorithm ed25519 \
  --output signed_release.json
```

The signer prints the public key needed in the selected node's
`OZMA_COMPONENT_RELEASE_KEYS`; the catalog signing key's public key must also
be present there. Publishing uses multipart fields
`signed_release` and `artifact` at
`POST /api/v1/node-components/releases`. Admin status is available at
`GET /api/v1/node-components/statuses` and
`GET /api/v1/node-components/statuses/{node_id}`.

This foundation activates native code only under the explicit startup gate
above. It is not yet validated for alpha rollout: dependency recovery,
last-known-good behavior, process restart recovery, and the end-to-end security
gates must be exercised before enabling it on selected devices. Signature and
digest checks have not yet been exercised end-to-end against a live controller
and node.
