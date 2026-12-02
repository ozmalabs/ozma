# Linux Type-C Device IR acceptance

The embedded [`linux-typec-port.device.json`](../examples/device/linux-typec-port.device.json)
artifact declares the facts exposed at `/pd/state`. It runs through the common
Device IR interpreter; the Linux adapter supplies only the fixed, read-only
Type-C class fields for one operator-selected `portN`.

The field codes are declared in the artifact outputs:

- `connected`: boolean partner-entry presence.
- `power_role`: `0` unknown/disconnected, `1` source, `2` sink.
- `data_role`: `0` unknown/disconnected, `1` host, `2` device.

The binding cannot name an attribute or filesystem path. The adapter reads only
`power_role` and `data_role` below `/sys/class/typec/<portN>` and checks the
fixed `<portN>-partner` entry. Attribute reads retain the 256-byte bound and
reject final-component symlinks. Partner presence uses `symlink_metadata`:
kernel class partner entries commonly are symlinks, and the target is not
opened or traversed to establish presence. The existing `/pd/state` response
projection and bearer guard are unchanged; negotiated/measured power, cable
rating, and device classification remain unknown.

Focused tests:

```sh
cargo test -p ozma-device-ir --test linux_typec
cargo test -p ozma-node --lib typec_sysfs::tests
```

The transcript and temporary-sysfs tests do not claim physical Type-C hardware
validation.
