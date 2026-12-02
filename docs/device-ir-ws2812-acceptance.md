# WS2812B-Mini-V6 Device IR acceptance

## Scope and source

This acceptance covers the Worldsemi WS2812B-Mini-V6 profile only. It does not
claim that other WS2812 revisions or SK6812 variants share the same timing.
The primary source is the [Worldsemi WS2812B-Mini-V6 datasheet, revision
V1.3](https://www.world-semi.com/downloads/datasheets/en/ws2812b-mini-v6-1.0.pdf):

- Page 4 gives T0H = 220–380 ns, T1H = 580 ns–1 µs, T0L/T1L = 580 ns–1 µs,
  TDATA ≥ 1.25 µs and reset RES > 280 µs.
- Page 5 specifies GRB component order and most-significant-bit first.

## Declarative profile

[`examples/device/ws2812.device.json`](../examples/device/ws2812.device.json)
sets SPI mode 0 at 6.4 MHz. Each SPI byte lasts 1.25 µs. Its generic IR
`bytes_encode_symbols` expression maps zero to `0xC0` (0.3125 µs high,
0.9375 µs low) and one to `0xF0` (0.625 µs high, 0.625 µs low), then appends
225 zero bytes for a 281.25 µs reset. The group permutation `[1, 0, 2]`
implements GRB ordering from incoming RGB pixels; bits are emitted MSB first.
The 1–512 LED device API and 1536-byte maximum input are enforced at the node
adapter and in the artifact; the output transfer includes the full reset
suffix in its bound.

The previous Rust encoder emitted `0b100`/`0b110` with only 3 SPI clocks per
symbol and used a 20-byte reset suffix. Those values do not meet the cited
datasheet timing table. This artifact replaces that waveform with the timing
profile above. `--rgb-spi-speed` is retained but values other than 6,400,000 Hz
are rejected explicitly. The selected device path must appear exactly in
`--spi-allow`; the adapter passes it to the generic `DeviceRunner`, and every
transfer is rechecked by the shared SPI service.

## Executable evidence

`ozma-device-ir/tests/ws2812_symbols.rs` compiles and decodes the artifact,
then checks a transcript for GRB order, MSB-first `0xC0`/`0xF0` symbols, the
225-byte suffix, complete pixel groups and invalid duplicate channel
permutations. The timing vector checks high/low durations, bit period and reset
minimum. `ozma-node/src/rgb.rs` adapter tests check the exact allowlisted path,
SPI mode/rate, encoded frame and insufficient transfer-bound rejection.
The serialized operations were introduced with Device IR runtime ABI 3. The
current ABI is 4 after adding generic sensor polling metadata for SCD40; the
node build recompiles the entire embedded catalog against the active ABI.

No physical LED device was available for live electrical validation.
