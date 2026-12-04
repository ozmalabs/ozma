# Behaviour trace import

`ozma-device-import-trace` converts a behaviour trace captured from vendor
firmware into a reviewable `ozma-device-partial-import` report. The report
lists candidate Device IR bus bindings and steps. It is not an executable
`DeviceSpec`.

```sh
cargo run -p ozma-device-ir --bin ozma-device-import-trace -- \
  capture.trace.json --output capture.partial.json
```

## Purpose

Many low-cost devices ship one closed vendor program that drives every
peripheral. Ozma does not reuse those binaries. Instead, a capture tool records
what the vendor program does to the hardware while an operator exercises each
feature. A reviewer turns the record into Device IR, and that Device IR runs on
a complete Ozma image built for the device. The vendor program is evidence,
never a dependency.

The typical path for a device such as the
[QianNiao FH8616 camera](devices/qianniao-qn-l23pa0904.md) is:

1. Choose an independently documented research capture path. Device IR's
   firmware ledger records flashing methods, but does not require or authorize
   any method. Removable media may be one route to start a temporary capture
   tool; it is not an Ozma firmware artifact or a permanent runtime.
2. Run the vendor program while the tool records I²C, GPIO, PWM, and register
   activity. Place a marker before each feature, such as `night_mode` or
   `pan_left`.
3. Import the trace. Compare several captures of the same feature to separate
   required steps from state and noise.
4. Author and review a `DeviceSpec` from the candidates, citing the trace as
   evidence.
5. Build and qualify the complete image separately. That image uses
   `initial_flash` or `firmware_ota`, which need measured or attested identity
   and a documented recovery path.

## Trace format, version 1

```json
{
  "format": "ozma-behaviour-trace",
  "format_version": 1,
  "capture": {"target": "model-id", "firmware": "vendor-version", "method": "how events were collected"},
  "events": [
    {"kind": "i2c", "t_us": 0, "adapter": 0, "address": 55, "write": [240], "read": [35, 117]},
    {"kind": "gpio", "t_us": 100, "chip": "gpiochip0", "line": 12, "op": "set", "value": true},
    {"kind": "pwm", "t_us": 200, "device": "pwmchip0", "channel": "pwm1", "period_ns": 1000000, "duty_ns": 250000},
    {"kind": "mmio", "t_us": 300, "address": 3758096384, "width_bits": 32, "op": "write", "value": 1},
    {"kind": "marker", "t_us": 400, "label": "night_mode"}
  ]
}
```

Timestamps are microseconds and must not decrease. I²C addresses are 7-bit.
GPIO chip, PWM device, and channel names are 1–64 ASCII letters, digits, `_`,
`-` or `.`. Marker labels are 1–64 ASCII letters, digits, `_` or `-`. Unknown
fields and event kinds are rejected. Input is limited to 8 MiB, 200,000 events,
and 24 hours from the first event to the last. The importer lowers supported
transactions to candidate Device IR steps while retaining transaction evidence.

## Report contents

- `device.bindings`: candidate bindings for I²C, GPIO, PWM, ADC, and SPI
  resources, with an event count. I²C bindings keep the observed adapter
  number as evidence only. PWM `max_hz` is the highest observed frequency.
- `device.phases`: the event sequence split at markers. The first phase is
  `start`. Each phase holds candidate steps in observed order, the bytes the
  device returned once for each read, and a count of register accesses. A read
  result is evidence only; it is not an assertion or expected value to copy
  into runtime logic.
- Gaps of 1 ms or more before a lowered operation in a phase that already has
  steps become `delay` steps, rounded up to whole milliseconds. The report
  caps the sum of candidate delays across all phases at 60 seconds, shortening
  or omitting delays as needed and recording that loss.
- `device.observations`: transaction evidence with original timestamps,
  resource, operation, and values (byte arrays are hex encoded).
- `device.unmapped_mmio`: register accesses summarised by address and width.
  Device IR has no memory-mapped bus, so these need a reviewed SoC driver or a
  new bus kind.

Lowering stops before an event would exceed 4,096 candidate steps (including
delays), 128 read variables, or 4,096 phases. The cutoff event and later events
are still validated and retained as raw observations. Candidate bindings and
their counts, phases, and MMIO summaries then cover only the lowered prefix.
Check `semantic_loss` before using those summaries.

Every report has `completeness.executable: false`. The bindings and steps use
the Device IR model, so a reviewer can assemble them into a `DeviceSpec` and
run the normal validator.

## Limits of a trace

A trace shows one run, not the rules behind it. It does not show which writes
were required, which values depend on calibration, state, or the environment,
or how the vendor code handled errors. Measured delays include tracer overhead.
Polling loops appear as repeated steps. Read values are what the device
returned once, not values to assert. Review `semantic_loss` and
`completeness.required_for_execution` in each report.

Traces can contain device identifiers or captured content. Keep them private
unless they have been reviewed, and never commit vendor binaries, firmware
dumps, or credentials alongside them.
