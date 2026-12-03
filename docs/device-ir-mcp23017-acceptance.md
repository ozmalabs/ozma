# MCP23017 Device IR acceptance

This fixture adds a Microchip MCP23017 I²C GPIO expander definition:

- Datasheet: [MCP23017/MCP23S17 DS20001952D (June 2022)](https://ww1.microchip.com/downloads/aemDocuments/documents/APID/ProductDocuments/DataSheets/MCP23017-Data-Sheet-DS20001952.pdf)
- Definition: [`examples/device/mcp23017.device.json`](../examples/device/mcp23017.device.json)
- Test: [`ozma-device-ir/tests/mcp23017.rs`](../ozma-device-ir/tests/mcp23017.rs)

The definition uses the 7-bit address `0x20` (A2..A0 low), the BANK=0 register
map, and supported Device IR writes, write/read transactions, expressions,
assertions, and output emission. Initialization selects BANK=0 with sequential
register addressing, clears the output latches before enabling outputs,
configures GPA0 and the MCP23017 output-only GPA7/GPB7 as outputs, enables a
pull-up on GPA1, and reads IOCON back to check the configuration. Sampling
reads GPIOA; named controls set or clear GPA0 through OLATA.

The datasheet has no silicon product-ID register. The fixture therefore
identifies its part and address through the artifact metadata and binding; the
readback assertion verifies IOCON configuration but does not authenticate the
silicon model.

`cargo test -p ozma-device-ir --test mcp23017` compiles the definition with the
production compiler and executes it through `DeviceInstance` against an exact
I²C transcript. The tests check identity/address and configuration sequence,
GPIOA input values and GPA0 writes, invalid control arguments and names, and
propagation of an I²C bus failure without a sample value.

This is compiler/interpreter plus transcript evidence. It does not use an
independent MCP23017 simulator or physical hardware, and it does not establish
electrical GPIO behavior, external pull-up sizing, timing, or board wiring.
