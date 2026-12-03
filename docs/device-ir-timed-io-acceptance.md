# Device IR timed I/O acceptance

`ozma-device-ir/src/timed_io.rs` defines bounded waveform transmission and
timestamped edge capture interfaces. It implements the legacy 8-bit-address
NEC format from ad notam's *DFU IR Protocol Description*, revision 4.0
(2014-06-18), section 2.1, figures 1–2:

- [NEC protocol description](https://configurator.ad-notam.com/attachment/742/download/td_dfu_ir-protocol_v4-0_nec-format_20140618.pdf)
- `nec_frame(address, command)` emits address, complemented address, command,
  and complemented command least-significant bit first, with a 38 kHz carrier
  request and bounded mark/space durations.
- `nec_repeat_frame()` emits the short hold-repeat burst; holding a key does not
  replay the full command frame.
- `count_mark_pulses()` counts high-going pulse runs from ordered edge
  timestamps and rejects captures above the fixed edge bound.

Run the deterministic tests with:

```text
cargo test -p ozma-device-ir timed_io --lib
```

The tests pin the 32-bit frame vector and repeat waveform, validate the existing
duration/repeat/carrier bounds, exercise cancellation and backend failures,
check ordered bounded captures, and count pulses. They do not establish carrier
accuracy, GPIO electrical behavior, timing jitter, output state after a real
backend failure, or RF operation. No hardware backend or bench trace is
included; those acceptance gates remain open. RF front ends, steppers, and
additional addressable LED chipsets have not been qualified by this interface.
Existing WS2812B evidence remains specific to its validated chipset and backend
in [`device-ir-ws2812-acceptance.md`](device-ir-ws2812-acceptance.md).
