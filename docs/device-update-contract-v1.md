# Device update contracts, version 1

Status: design contract for Phase 5A. This defines three distinct operations;
a firmware image can never be activated as Device IR and a Device IR artifact
can never be sent to a bootloader. Flashing methods are described by Device IR
firmware provenance and are not themselves update operations.

## Operation and authorization model

A job has a UUID `job_id`, `contract_version: 1`, operation (`initial_flash`,
`firmware_ota`, or `device_ir_activate`), target identity, artifact reference,
expiry, and lifecycle state. States are `queued`, `identified`, `transferring`,
`staged`, `activating`, `health_check`, `committed`, `failed`, `recovery_required`,
`rolled_back`, or `expired`. State changes are monotonic except explicit
`recovery_required -> identified` after a fresh target identification. Every
transition records actor, target, operation, release ID, digest, timestamp, and
result; credentials and private keys are excluded.

Permissions are separate grants: `target.identify`, `firmware.flash`,
`firmware.ota`, `device_ir.publish`, `device_ir.assign`,
`device_ir.activate`, and `device_ir.recover`. Publication, assignment,
activation, and recovery are distinct. An operator grant and backend hardware
allowlist must both authorize a physical action. Jobs expire; retries after
expiry require a new job and target identification. A physical target lease is
exclusive across programmer and console users. On timeout or process restart,
physical outcomes are uncertain: query/reidentify and reconcile before retrying.

## Target and artifact binding

Target identity contains `target_id`, `hardware_family`, `model`, `revision`, and
`observed_identity`. The final field is measured by the adapter (for example,
bootloader chip ID or Device IR host binding); caller input is not identity.
`compatible_hardware` is a signed nonempty set of exact family/model/revision
selectors. Adapters reject a mismatch before transfer.

Every observed identity also records how it was established:

| `identity_assurance` | Meaning | Example |
|---|---|---|
| `hardware_measured` | Read by the adapter from hardware the target's software cannot rewrite | ESP32 eFuse MAC read through the ROM bootloader |
| `operator_attested` | An operator with physical access confirmed this exact unit for the job | Serial label checked against the job before flashing |
| `software_reported` | Reported by software running on the target | MAC address or `/proc/cpuinfo` read through a vendor shell |

Root on a target can forge every `software_reported` value. `initial_flash` and
`firmware_ota` can leave a target unrecoverable, so they require
`hardware_measured` or `operator_attested` identity and are refused with
`WeakIdentity` otherwise, before any transfer. `device_ir_activate` and
`device_ir_activate` runs inside a host that keeps its own boot path and accepts
any assurance level.

Firmware artifacts use `artifact_type: firmware_image`, a target boot format,
version, byte size, lowercase SHA-256, publisher key ID, and signature. Device
IR artifacts use `artifact_type: device_ir_bundle`, schema version, runtime ABI,
capability set, resource bindings, byte size, lowercase SHA-256, publisher key
ID, and signature. Removable-media artifacts use
`artifact_type: removable_media_bundle`, byte size, lowercase SHA-256,
publisher key ID, and signature. All bind target selectors, artifact type, release ID, and
digest in signed metadata. Firmware compatibility additionally records whether
boot rollback exists and the required recovery procedure. Device IR activation
must check schema, ABI, size, digest, capability grants, and effective hardware
bindings against runtime allowlists before staging and again before activation.

## Signed metadata and trust

Sign a canonical UTF-8 JSON payload using Ed25519, with sorted object keys,
no insignificant whitespace, UTF-8 strings, integer-only numeric fields, and
no duplicate keys. Signature domain separation is `ozma-device-update-v1\0`.
The envelope has `contract_version`, `key_id`, `payload`, and lowercase hex
`signature`. Trust keys are provisioned out of band and keyed by ID. The verifier
must reject unknown/revoked keys, invalid signatures, expired/revoked releases,
wrong target/type, oversized artifacts, digest/size mismatch, incompatible
firmware/ABI, and ungranted capability expansion. A digest alone is not
publisher authentication. Rotation requires overlap: provision new key, publish
with new key, confirm fleet trust, then revoke old key.

## Lifecycle

Initial flash acquires the physical lease, identifies the target, validates the
signed image, transfers, verifies write/readback where supported, and reports
recovery instructions. Firmware OTA authenticates the push/pull request, stages
only a target-bound signed image, reports progress, activates using the target's
boot mechanism, and commits only after boot confirmation and health checks. If
rollback is absent or fails, enter `recovery_required` and use a documented
independent recovery path. Device IR stages atomically, activates only at a safe
runtime boundary, health-checks, then commits while retaining the previous
working revision. On failure it restores the previous revision across restart.

Firmware update releases also sign the `flash_method_id` from the device's
firmware ledger. The selected adapter MUST match that ID before any target I/O.
The method describes delivery; it does not constrain the device model to a
single route. A release's method ID, identity assurance and signed artifact are
checked together. Device IR may have no known flashing method and remains valid.

## Version 1 fixture vectors

`docs/fixtures/device-update-v1/valid-firmware.json` and
`valid-device-ir.json` are structural signed-envelope examples. The `.invalid`
fixtures exercise wrong target, wrong artifact type, revoked publisher,
expired job, missing permission, and capability expansion. Fixture signatures
are intentionally placeholders and MUST NOT be used as cryptographic test
vectors. `canonical-payload.json` is a separate cross-language canonicalization
vector generated by the Rust implementation. It includes every v1 payload field,
including nonempty capability and resource sets and a non-ASCII string. The Rust
unit test pins the canonical bytes and deterministic test-key signature, then
verifies that signature. Run the independent standard-library byte check with
`python3 scripts/validate_device_update_v1_vector.py`; this validates field
coverage, integer-only values, duplicate-key rejection, UTF-8 encoding, sorted
keys, compact separators, and the committed key/signature encoding. Python's
standard library does not provide Ed25519 verification, so cryptographic
verification is covered by the Rust test only.

This vector proves the v1 payload serialization and test-key signing boundary.
It does not prove job lifecycle, physical adapter behavior, permissions across
an operation lifecycle, release revocation policy, or recovery semantics.
