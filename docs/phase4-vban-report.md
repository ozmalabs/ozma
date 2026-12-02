# Phase 4 VBAN receive report

This section adds an opt-in inbound VBAN audio path for Rust nodes. It closes
the controller-to-node audio receive path only; microphone capture and
outbound VBAN remain open.

## Implemented

- `ozma-audio::VbanReceiver` binds one UDP endpoint and feeds a named floating
  PipeWire playback stream through `pw-cat` stdin.
- The accepted frame profile is exactly VBAN audio, PCM16, 48 kHz, stereo,
  256 samples (1,024 payload bytes). Other formats and malformed frames are
  discarded.
- The receiver is off by default. `--vban-receive` enables it; the default
  bind is `127.0.0.1:6980` and the default stream name is `ozma-vban-rx`.
- Non-loopback binds require one or more exact, unicast
  `--vban-allow-source` IPs from the same address family. VBAN has no
  authentication, so this limits which source IPs can reach the playback path.
- `audio_vban_port` is included in node registration only after a successful
  non-loopback IPv4 bind. The node shuts down if the receiver worker exits
  unexpectedly, avoiding a stale advertised port.
- Normal shutdown closes the receive path and reaps `pw-cat`; a blocked writer
  is bounded by a 250 ms frame-write timeout.

## Validation

Focused offline checks:

```sh
cargo test -p ozma-audio vban_receiver --lib --offline
cargo test -p ozma-node --lib registration::tests::vban_port_is_advertised_only_for_a_running_listener --offline
cargo test -p ozma-node --bin ozma-node vban_receive_cli_is_disabled_by_default_and_explicit_when_enabled --offline
cargo check -p ozma-node --bin ozma-node --offline
```

These checks cover frame validation, configuration, CLI behavior, registration,
and compilation. They do not claim live PipeWire playback or controller
routing validation. VBAN microphone sending, source provisioning, UAC2/ALSA
bridge parity, and additional VBAN formats remain open.
