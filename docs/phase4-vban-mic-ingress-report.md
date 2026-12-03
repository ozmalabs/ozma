# Phase 4 VBAN microphone ingress report

## Implemented path

The opt-in controller microphone route is:

`controller microphone → VBAN/IPv4 → ozma-node receiver → pw-cat targeted at ozma-mic-<vm> → <sink>.monitor → QEMU PulseAudio input`

`ozma-softnode` provisions a dedicated managed null sink for each explicitly
assigned VM and passes only that VM's listener port, exact source-IP allowlist,
and sink target to its child. The XML input source is the dedicated sink
monitor; the existing playback sink and XML output remain intact. Provisioning
tracks sink ownership so shutdown/removal only unloads sinks it created.

The listener is off by default. Configure `--vban-mic-vm VM=PORT` and one or
more `--vban-mic-allow-source IP` values on `ozma-virtual-node`, with audio
input provisioning enabled. The listener uses a distinct `mic_vban_port`
registration field; legacy `audio_vban_port` continues to describe the
existing playback receiver. The node advertises `mic_vban_port` only after the
target sink is found on the configured PipeWire server and the UDP receiver
starts successfully. Non-loopback receiving requires exact unicast IPv4
source addresses. The controller routes its microphone based on this field,
independently of the VM's playback `audio_type`.

To keep QEMU and the receiver on the same host audio graph, mic ingress
requires the explicit `--pulse-server` and `--xdg-runtime-dir` values to match
the inherited `PULSE_SERVER` and `XDG_RUNTIME_DIR`. Missing or mismatched
server identity fails configuration closed. Mic ingress currently accepts
the receiver's fixed VBAN PCM16, 48 kHz, stereo profile; the sender ACL is
IPv4-only.

## Validation and limits

- `cargo test -p ozma-audio --lib vban_receiver`: 5 passed; the live test is
  ignored by default.
- `cargo test -p ozma-audio --lib live_vban_frames_reach_the_exact_managed_sink_monitor -- --ignored --nocapture`:
  passed against the host PipeWire/PulseAudio session. The test created a
  temporary null sink, sent valid VBAN packets, and recorded non-silent bytes
  from that sink's `.monitor`.
- `cargo test -p ozma-softnode`: 160 passed, including input sink lifecycle,
  VM-specific child arguments, validation, and provisioning-before-spawn.
- Node registration and CLI focused tests passed; Python controller routing
  tests passed 23/23.

The live check proves frames reached the dedicated host monitor. It does not
prove that QEMU opened the provisioned XML input or that a guest captured
audio. Guest capture remains unvalidated. VBAN sender authentication beyond
source-IP filtering, IPv6 ingress, other VBAN formats, and UAC2/ALSA parity
remain open.
