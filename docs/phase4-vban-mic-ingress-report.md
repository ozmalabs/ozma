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

### Disposable QEMU guest capture (2026-12-03)

A fresh Alpine 3.21 live guest booted from the existing read-only ISO at
`/home/matt/ozma/ozmanew/demo/cache/alpine-virt-3.21.3-x86_64.iso` under QEMU
11.1.3 with KVM. All writable guest state, the helper ISO, sockets, and logs
were under `/dev/shm/ozma-vban-guest-proof`; the original ISO was read-only.
No libvirt domains were used. The host had five existing system domains; none
were inspected beyond the name listing, started, modified, or stopped.

The node listener ran with `--vban-mic-receive --vban-mic-receive-port 6992
--vban-mic-bind 127.0.0.1 --vban-mic-allow-source 127.0.0.1
--vban-mic-target ozma-vban-mic-guest-proof`. A Python generator sent 3,750
valid PCM16 VBAN packets over 20 seconds, each carrying 256 stereo frames of
a 440 Hz tone at amplitude 11,000. QEMU used an HDA duplex device and the
PulseAudio backend directed to the same source that libvirt provisioning
names:

```text
-audiodev pa,id=snd0,
  in.name=ozma-vban-mic-guest-proof.monitor,
  out.name=ozma-vban-mic-guest-proof,
  server=unix:/run/user/1000/pulse/native
-device intel-hda -device hda-duplex,audiodev=snd0
```

Inside the guest, a locally compiled ALSA capture helper opened
`/dev/snd/pcmC0D0c`, enabled capture controls, and read 48,000 stereo frames.
It exited 0 and reported:

```text
frames=48000 peak=10998 rms=7537.59 crossings=415 estimated_hz=415.0
```

The captured signal was clearly non-silent and its peak closely matched the
injected amplitude. The helper's one-second zero-crossing estimate was
415.0 Hz for the 440 Hz input, so this run proves guest-side signal capture,
not precise frequency fidelity. On the host, `pactl list source-outputs`
showed QEMU's capture stream targeting
`ozma-vban-mic-guest-proof.monitor`; the node's `pw-cat` sink-input was active
on `ozma-vban-mic-guest-proof` during the packet send.

This live run exercises the same QEMU Pulse source name as the injected
libvirt `<input name='ozma-mic-<vm>.monitor'/>`, but it launches QEMU directly.
It does not validate `ozma-softnode`'s libvirt XML injection or its supervisor
lifecycle end to end. VBAN sender authentication beyond source-IP filtering,
IPv6 ingress, other VBAN formats, and UAC2/ALSA bridge parity remain open.
