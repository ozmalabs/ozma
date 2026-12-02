# PMSA003 Device IR acceptance

`examples/device/pmsa003.device.json` is a declarative UART artifact for the
Plantower PMSA003. It uses the generic Device IR `uart_read_frame` operation
and existing operator-selected `SerialService`; there is no PMSA003-specific
Rust driver and the artifact is loaded through the external Device IR sensor
path.

Compile and select the artifact with an explicit UART mapping:

```sh
ozma-device-compile examples/device/pmsa003.device.json -o pmsa003.artifact.json
ozma-node --profile hardware \
  --expansion-sensor-type device-ir \
  --device-ir-artifact pmsa003.artifact.json \
  --device-ir-uart-map uart0 \
  --serial-device /dev/ttyUSB0 \
  --serial-baud 9600 --serial-data-bits 8 \
  --serial-parity none --serial-stop-bits 1
```

The source is Plantower, *PMSA003 Series Data Manual, English V2.5* (2016),
[manual PDF](https://robu-prod-media.s3.ap-south-1.amazonaws.com/uploads/2024/10/PMSA003-series-data-manual_English_V2.5.pdf).
Appendix I specifies active UART mode at 9600 baud, no parity, one stop bit,
32-byte frames, fixed header `42 4D`, and length field `00 1C`. The artifact
resynchronizes on the complete four-byte prefix `42 4D 00 1C`, captures 32
bytes, then asserts that the big-endian checksum at offsets 30–31 equals the
sum of bytes 0–29. The bounded scan is 64 bytes and timeout is 5 seconds. The
sensor streams frames automatically in its default active mode; no command is
sent to change the mode. The manual reports a stable-mode data interval around
2.3 seconds and faster 200–800 ms intervals in fast mode.

The artifact publishes all 12 big-endian 16-bit measurements:

| Byte offsets | Outputs | Units |
|---|---|---|
| 4–5, 6–7, 8–9 | PM1.0, PM2.5, PM10 (CF=1) | µg/m³ |
| 10–11, 12–13, 14–15 | PM1.0, PM2.5, PM10 (atmospheric) | µg/m³ |
| 16–17, 18–19, 20–21 | Particle counts above 0.3, 0.5, 1.0 µm | particles per 0.1 L |
| 22–23, 24–25, 26–27 | Particle counts above 2.5, 5.0, 10 µm | particles per 0.1 L |

Offsets 28–29 are reserved by this PMSA003 protocol revision and are included
in the checksum. The checksum is an additive 16-bit sum, not a CRC.

`ozma-device-ir/tests/pmsa003.rs` compiles and executes the artifact against
transcript vectors for nominal field decoding, all-zero and maximum 16-bit
payload boundaries, checksum corruption, and bad header/length sync prefixes.
`ozma-node` also tests the artifact through the generic UART sensor provider
with a fake `SerialService`, including line settings, publication, and units.
These are simulated tests; no physical sensor or hardware behavior is claimed.
The manual requires 5 V for the fan and specifies 3.3 V data-pin high level;
use appropriate electrical interfacing. After waking from sleep, allow at
least 30 seconds before relying on stable readings.
