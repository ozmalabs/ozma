# VM-local virtual V4L2 capture report

## Implementation

`ozma-node --profile vm --capture-provider virtual` is a Linux-only explicit
opt-in. It requires `--vnc-host` and `--vnc-port`; the existing
`--vnc-width`/`--vnc-height`/`--vnc-fps` configure the ffmpeg feeder.
`--virtual-capture-device-number` optionally pins the V4L2 index, and
`--virtual-capture-card-label` sets the label prefix.

The node builds one `VirtualCaptureProvider`, starts its managed loopback and
ffmpeg lifecycle before capability discovery, and holds that provider across
registry clones. Each source open reuses the active device through the V4L2
source factory; it does not start another feeder. The exact path returned by
successful startup is validated as `/dev/videoN` and becomes the mDNS and
registration `capture_device`. A failed start clears that field and leaves the
VM profile without this capture provider; no local camera or synthetic source
is substituted. Shutdown stops pipelines and background capture consumers,
then stops ffmpeg and removes the loopback device.

## Controller path constraint

The controller's `capture_device` contract is a local `/dev/videoN` path on the
controller host (`controller/state.py:85`, `controller/ui/src/types/node.ts`).
Therefore this mode can feed the controller's V4L2 consumer only when node and
controller share the same device namespace. It is not a network path and must
not be enabled for a remote controller that cannot access the node's device.

The `ozma-softnode` supervisor exposes a repeatable per-VM opt-in:
`--virtual-capture-device VM=VIDEO_NUMBER`. The VM mapping provides an explicit
device number (avoiding auto-allocation races across children) and forwards
`--capture-provider virtual` plus that VM's discovered VNC endpoint and device
number to only that child. A mapping for a GPU-passthrough VM or one without a
VNC port does not select virtual capture. The supervisor validates malformed
and duplicate VM/device mappings. When target `ozma-node --help` does not
advertise `--virtual-capture-device-number`, its existing warning/reject policy
omits the mapped virtual provider selection instead of passing a value an older
node could misinterpret.

## Validation

- `cargo check -p ozma-node --bin ozma-node` passed using a task-specific Cargo target under `/home` (the shared target
  was busy with another build). It emitted one existing dead-code warning in
  `controller_compat.rs::SavedMixBusRelayTarget::source_plumb_id`.
- `cargo test -p ozma-capture managed_provider`: 2 passed; covers one managed
  device/ffmpeg lifecycle for repeated reader opens, stop/cleanup, and ffmpeg
  spawn failure rollback with no discovery fallback.
- `cargo test -p ozma-node --lib virtual_capture`: 2 passed; covers explicit
  VM-only selection, endpoint requirements, bad labels, manual-path rejection,
  and options without the provider.
- `cargo test -p ozma-node --lib virtual_provider_uses_only_explicit_vnc_and_loopback_configuration`:
  1 passed; verifies VNC endpoint, geometry/fps, device number, and label
  forwarding into the provider config.
- `cargo test -p ozma-node --bin ozma-node virtual_capture`: 3 passed; verifies
  CLI parsing and registration of the exact successful path (or empty value
  after failure).
- `cargo test -p ozma-softnode virtual`: 3 passed; covers mapping parsing,
  per-VM exact child argv, and older target-node feature-probe behavior.
- `cargo check -p ozma-node --bin ozma-node` passed (one existing dead-code
  warning in `controller_compat.rs`).
- Live `/dev/videoN` startup was not attempted. The host already had
  `/dev/video0`, `/dev/video1`, `/dev/video10`, and `/dev/video11`, the
  v4l2loopback module was loaded, and `v4l2loopback-ctl` was unavailable. No
  existing device or module state was changed.
- Test compilation initially failed because `/tmp` was full (840 KiB free); a
  10 GiB unrelated `/tmp/ozma-rust-reconcile-next` directory was left
  untouched. The focused tests passed when rerun with a task-specific `TMPDIR`
  and Cargo target under `/home`.

See [`phase4-cutover-audit.md`](phase4-cutover-audit.md) §20 and
[`parity-matrix.md`](parity-matrix.md) for the current parity summary.
