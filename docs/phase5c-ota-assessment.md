# Phase 5C — firmware OTA assessment

## Existing contracts and implementation boundary

The legacy [OTA protocol](../sdk/spec/prose/protocol/08-ota.md) describes a
controller-polled firmware catalog and SHA-256 image check. It does not bind a
signed release to an immutable hardware selector, publisher key, permission, or
job expiry. The new [device update contract](device-update-contract-v1.md)
adds those bindings and separates firmware images from Device IR bundles.
`ozma-component/src/update_contract.rs` verifies a signed payload, target,
hardware selector, expiry/revocation, permission, ABI where applicable, size,
and digest. `ozma-node/src/firmware_ota.rs` adds an adapter-neutral OTA lifecycle
that verifies before staging, activates only after staging, commits only after a
positive health check, and reports rollback or `RecoveryRequired` explicitly.

The firmware OTA module is an orchestration contract. This repository does not
yet supply an inactive-partition writer, boot flag manager, boot confirmation
service, or recovery adapter for a named Ozma node. Its mock backend is not
proof of bootloader rollback. ESPHome's OTA mechanism is configured by firmware
and requires a distinct integration adapter; the Native API bridge does not
perform OTA and must remain read-only.

## Pilot selection

No OTA pilot is selected from repository evidence. The legacy spec lists
`milkv-duo-s`, `rpi-zero2w`, and `teensy41` as examples, but this checkout does
not establish an assigned test board, bootloader configuration, dual-slot
layout, or recovery path for any of them. No ESPHome device enrollment record
or target board/firmware pair is present. Selecting a board without that
provenance would make rollback and recovery claims unverifiable.

Before choosing pilots, record for one Ozma node and one ESPHome node:

- exact model, revision, current firmware, bootloader, storage/partition layout,
  and provisioned target identity;
- signed release key and hardware compatibility selector;
- whether rollback is bootloader-backed, and the independent recovery path if
  it is not;
- authenticated transport, job expiry, progress/health criteria, and
  controller-side rollout assignment;
- bench evidence for wrong-target and signature rejection, interrupted
  transfer, failed health check, recovery/rollback outcome, and final version.

## Acceptance status

Host-side contract tests cover signature/metadata checks and the OTA lifecycle
mock tests cover wrong-target rejection before staging, successful health
confirmation, successful rollback, and recovery-required when rollback is not
available. Transfer interruption, real health checks, bootloader rollback,
selected Ozma/ESPHome pilots, and hardware recovery remain open. Do not advertise
firmware OTA support until both selected pilots complete those gates.
