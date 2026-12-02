# STUSB4500 Device IR acceptance

The embedded `stusb4500` artifact adds **read-only Type-C telemetry** as new
support. It is not a migration of `node/usb_pd.py`: that Python code probes
FUSB302/STUSB4500 addresses but reads Type-C state from Linux sysfs, not from
STUSB4500 registers.

The artifact reads only `PORT_STATUS_1` (`0x0E`), `CC_STATUS` (`0x11`), and
`TYPEC_STATUS` (`0x15`) through I²C register-pointer/read transactions. These
are read-only status registers in ST UM2650 Rev 3. It intentionally avoids
`PORT_STATUS_0`, alert, and transition registers with read-clear behavior. The
artifact has no initialization writes or controls; it does not write PDOs,
issue resets, or drive the VBUS path.

It emits attached status, attached-device code, power/data mode, CC connection
lookup and result, both CC states, orientation, and Type-C FSM state. These
remain numeric enum values where IR does not declare the complete higher-level
USB PD negotiation semantics. The 2000 ms minimum polling interval is declared
in the artifact and bounded by the Device IR validator (maximum 60000 ms).
Operator configuration selects `stusb4500`, an I²C bus, an address from
`0x28` through `0x2B` (ADDR0/ADDR1), and the exact `--i2c-allow BUS:ADDRESS`
entry.

Primary references:

- [ST DS12499 Rev 8 datasheet](https://www.st.com/resource/en/datasheet/stusb4500.pdf)
- [ST UM2650 Rev 3 software programming guide](https://www.st.com/resource/en/user_manual/um2650-the-stusb4500-software-programing-guide-stmicroelectronics.pdf)

Transcript/provider coverage checks the three register reads, decoded fields,
2000 ms sampling interval, address override, and rejection without the exact
allowlist. No live STUSB4500 hardware validation is claimed. Linux Type-C
class status is declared separately by
[`linux-typec-port.device.json`](../examples/device/linux-typec-port.device.json)
and executed through the shared Device IR interpreter; it does not imply
STUSB4500 register telemetry or negotiated PD contract values. Broader
USB-PD I²C detection, profile control, and emulation remain unsupported.
