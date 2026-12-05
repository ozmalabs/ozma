# Device IR update integration status

The node keeps the operator-selected `--device-ir-artifact` /
`OZMA_DEVICE_IR_ARTIFACT` path on its existing `device_registry` trust policy.
Assigned distribution is a separate opt-in path and does not relax local
artifact signature policy or physical bus allowlists.

## Assignment contract and startup

`ozma_node::device_ir_lifecycle::SignedAssignment` is a version 1 JSON
contract. The authority signature covers an assignment ID, node ID, operator
hardware identity, monotonic generation, signed permission set, logical
binding allowlist, publisher-signed `SignedUpdate`, and hex-encoded artifact
bytes. The publisher envelope independently binds target, hardware family,
expiry, permission, artifact type, digest, size, runtime ABI, capabilities,
and exact resource binding IDs. The assignment key and publisher key are
separate trust inputs.

Enable startup distribution with `--device-ir-state-dir PATH` and provide:

- `--device-ir-hardware ID`, provisioned by the operator;
- one or more `--device-ir-assignment-key KEY_ID=64_HEX` authority keys;
- `OZMA_DEVICE_IR_PUBLISHER_KEYS=KEY_ID=[ALGORITHM:]HEX` v2 publisher keys.
  Algorithm is omitted for legacy Ed25519 configuration, or set to `ed25519`
  / `ml-dsa-65-v1`. Publisher envelopes are contract v2; set
  `OZMA_DEVICE_IR_ALLOW_LEGACY_V1=1` only for the bounded v1 overlap window;
- `--device-ir-operator-grant device_ir.assign` and
  `--device-ir-operator-grant device_ir.activate`, plus the publisher permission;
- `--device-ir-allow-binding ID` for every accepted logical binding;
- optional `--device-ir-allow-capability CAPABILITY` grants;
- explicit existing physical maps and bus allowlists, such as
  `--device-ir-i2c-map`, `--device-ir-spi-map`, `--device-ir-uart-map`,
  `--i2c-allow`, and `--spi-allow`.

Supply a new assignment with `--device-ir-assignment PATH`. On startup the node
admits it through `load_verified_device_ir`, stores it as desired and staged,
constructs and initializes a runtime, runs a sample health check, and promotes
it only after success. The runtime that passed health is handed to
`DeviceIrControlService`; it is not initialized a second time. Assigned
distribution currently requires at least one declared control and supports
the control runtime. Selecting `--expansion-sensor-type device-ir` with the
assignment path is rejected until sensor/runtime sharing is implemented.

On later startup, the node can omit `--device-ir-assignment` while retaining
the state directory and trust/grant/target configuration. It re-verifies the
active release under current policy and health-checks it. A staged desired
release is tried first. A failed new release falls back to the active or
last-known-good release. The store retains a bounded `last_error` status so an
operator can distinguish an active fallback from a successful desired
activation. Stale generations and rejected input do not replace a working
release; the node logs the reason and continues only after verified recovery.

The state directory is restricted to mode 0700, state and bundle files to
0600, and updates use create-new temporary files, fsync, and atomic rename.
Only artifacts referenced by desired, staged, active, or last-known-good state
are retained. The store rejects symlink roots and symlinked persisted state or
bundle files.

## Programming job lifetime and retry policy

The programming job policy for the first durable job service is:

- Persist the job ID, requester, target family/model, expected physical identity,
  release ID and digest, creation/deadline timestamps, attempt count, and latest
  outcome before starting an attempt. A job expires at the earlier of 24 hours
  after creation or the signed release expiry. Expiry prevents new attempts; it
  does not interrupt an adapter in the middle of a write.
- Hold the target lease only for one active attempt. Release it on process exit,
  timeout, cancellation, or completion. A recovered job never inherits a lease.
- Permit at most three automatic retries, and only for failures known to have
  occurred before the first destructive write. Every attempt must reacquire the
  lease, re-check the current operator grant and signed release, and identify
  the physical target again. The target identity and signed compatible hardware
  must still match.
- After any uncertain write or lost acknowledgement, stop automatic retries and
  mark the job `reconciliation-required`. An operator must identify the target,
  inspect/read back its image where supported, and explicitly resume or recover.
  Never replay a physical write solely because the caller timed out.
- Keep terminal success, rejection, expiry, cancellation, and reconciliation
  outcomes in the durable audit stream; redact credentials and artifact bytes.

This is a contract for the future durable programming-job service, not a claim
that the current serial programmer persists jobs or enforces this policy. Current
code only re-identifies a target when a caller starts a new attempt.

## Verification and remaining gates

The local staging boundary requires the separate `device_ir.assign` grant;
runtime activation still rechecks `device_ir.activate` and the signed
publisher permission. The optional [Device IR release catalog](device-ir-release-catalog.md)
provides a separate authenticated publication API backed by durable storage.
There is not yet a remote assignment API or operational audit consumer and
reconciliation procedure for catalog/lifecycle events.

Focused tests cover assignment-grant separation, interrupted staging, restart recovery, failed activation,
last-known-good retention, assignment and publisher signatures, ABI, binding
metadata, capability expansion, backend binding allowlists, tampered stored
bytes/assignments, directory failures, file permissions, and pruning while
preserving active and last-known-good versions.

Run `cargo test -p ozma-node --lib device_ir_lifecycle` for the lifecycle
fixtures. Hardware activation and health behavior remain open for bench
validation. The `component_store` remains for native component packages and is
not reused for Device IR bundles.
