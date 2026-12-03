# Per-VM guest audio input binding

This section adds an opt-in source endpoint for libvirt-managed VMs. With
`--provision-audio --provision-audio-input --audio-backend pipewire|pulseaudio`,
`ozma-softnode` creates a dedicated null sink named `ozma-mic-<vm>` (configurable
with `--audio-input-prefix`) before defining VM XML. It binds
`ozma-mic-<vm>.monitor` as the QEMU PulseAudio input source. The existing
`ozma-<vm>` playback sink and `PULSE_SINK` route remain independent.

The shared versioned ownership file records both sinks. VM removal/shutdown
releases owned sinks; reused external sinks are not claimed. If libvirt XML
provisioning fails after input sink creation, only the owned input sink is
rolled back. XML injection is idempotent and keeps existing `<output>` children
while replacing or adding the `<input name='…'/>` child.

Focused tests cover exact source binding, preserving output children, repeat
injection, input-name validation, source creation/ownership/cleanup, and rollback
on provisioning failure. `cargo test -p ozma-softnode` is the validation command.

This original provisioning slice validated the guest input source configuration
and ownership lifecycle. A later disposable direct-QEMU run delivered VBAN
frames through the named `.monitor` source and captured a non-silent signal in
an Alpine guest; it did not exercise libvirt XML injection. See
[`phase4-vban-mic-ingress-report.md`](phase4-vban-mic-ingress-report.md) for
the exact method and remaining limit.
