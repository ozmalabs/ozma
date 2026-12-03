# Phase 5B — classic ESP32 ROM programmer boundary

## Implemented software path

`ozma-node/src/esp32_rom.rs` implements a ROM-only protocol backend for the
classic ESP32. The operator must already have opened the serial port
exclusively and placed the chip in UART download mode. The transport must have
a finite read timeout; the protocol layer applies one overall response
deadline per command, bounds each decoded frame to 2 KiB, and accepts at most
eight response frames while waiting for the matching command response. It
fails closed on malformed escapes, headers, lengths, status bytes, or response
digests. It does not reset the board or drive DTR/RTS, send FLASH_END to
reboot/run the new image, open/configure the serial port, or expose a node
CLI/API programming route. The existing `TargetLease` is process-local; an
OS-level exclusive port lease is not yet wired to this backend.

Identity is checked after SYNC by reading the ESP32 chip-detection register and
the eFuse base MAC words. The signed update target is the exact lowercase
`esp32-<12 hex MAC digits>` identifier, and compatible hardware must include
`esp32`. SignedUpdate signature, target, permission, expiry/revocation, size,
and SHA-256 are checked by `SerialProgrammer` before `begin_flash` sends
SPI_ATTACH, SPI_SET_PARAMS, or FLASH_BEGIN. A required `Esp32FlashSize` value
limits this backend to an explicitly provisioned 1, 2, 4, 8, 16, or 32 MiB
capacity, and rejects larger images before any flash command. The SPI settings
use Espressif esptool's ROM values: 64 KiB block, 4 KiB sector, 256-byte page,
and `0xffff` status mask. The provisioned capacity still needs confirmation
against a selected board and its detected flash before hardware use.

The supported image is one complete, merged ESP32 flash image for offset zero.
The backend erases and writes from offset zero; it cannot place independent
bootloader, partition-table, and application segments at separate offsets.
FLASH_DATA uses 1 KiB blocks, pads the last block with `0xFF`, and uses the ROM
XOR checksum. After transfer, the host rechecks the signed SHA-256 over the
bytes sent and asks the ROM to calculate flash-region MD5. The MD5 is only the
ROM readback comparison required by this protocol; it does not replace signed
SHA-256 admission. Any `begin_flash` error is reported as recovery-required at
offset zero because the erase may have started before the response failed.

## Software evidence

`cargo test -p ozma-node --lib esp32_rom::tests` exercises SLIP escaping and
malformed frames, bounded unrelated responses, ESP32 identity reads,
wrong-target and over-capacity rejection before erase, signed-image transfer,
cancellation reporting, and ROM MD5 mismatch. These fake-transport tests do
not establish serial electrical behavior or board recovery.

## Remaining acceptance

- Wire the programmer to an operator-configured exclusive serial port and
  explicit ROM download-mode reset procedure, including DTR/RTS policy and a
  real exclusive target lease.
- Select and record one exact ESP32 board/revision and its firmware image
  packaging and signing metadata.
- Bench-test initial flash, target mismatch, exclusive access against the
  console, interrupted transfer, readback verification, FLASH_END behavior,
  reset to a known-good image, and recovery after an interrupted or failed
  write.
- Review support for flash encryption and secure-download configurations;
  this implementation has no such qualification and must not be assumed to
  handle them.

No physical flash or recovery result is claimed.

## Primary protocol references

- [Espressif esptool v5.1.0 ESP32 serial protocol](https://github.com/espressif/esptool/blob/v5.1.0/docs/en/advanced-topics/serial-protocol.rst): SLIP framing, request/response packet fields, matching-command response behavior, ROM status bytes, command formats, SPI_ATTACH/SPI_SET_PARAMS requirements, block handling, and flash MD5 verification.
- [Espressif esptool v5.1.0 ESP32 target source](https://github.com/espressif/esptool/blob/v5.1.0/esptool/targets/esp32.py): classic ESP32 magic register value, eFuse register locations, and eFuse MAC word ordering.
- [Espressif esptool v5.1.0 loader source](https://github.com/espressif/esptool/blob/v5.1.0/esptool/loader.py): ROM command IDs and shared loader protocol implementation.
- [Espressif esptool flash-parameter source at commit `da31d9d7a1bb496995f8e30a6be259689948e43e`](https://github.com/espressif/esptool/blob/da31d9d7a1bb496995f8e30a6be259689948e43e/esptool.py#L3205-L3234): ROM SPI flash parameter values (id, capacity, 64 KiB block, 4 KiB sector, 256-byte page, status mask).
