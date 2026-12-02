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

This report does not claim live microphone capture. A null-sink monitor provides
a named source, but a physical or virtual microphone must be routed into that
sink to deliver non-silent samples. No live QEMU/libvirt guest capture was run.
