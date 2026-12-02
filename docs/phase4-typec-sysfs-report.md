# Linux Type-C sysfs status report

## Implemented

`ozma-node --typec-port portN` opts into an authenticated, read-only
`GET /pd/state` view over one explicit port under `/sys/class/typec`. For
staging and tests, `--typec-sysfs-root PATH` overrides the class root and is
valid only when `--typec-port` is also supplied. Port names accept only
`port` followed by decimal digits. The adapter does not enumerate ports or
accept attribute paths from the request or artifact.

The only file attributes read are `power_role` and `data_role`; connection
state comes from the selected port's `portN-partner` entry. Attribute reads
are capped at 256 bytes and reject a final-component symlink. When the partner
is absent, connection-scoped roles reset to `none`/`null`.

The response preserves the legacy `/pd/state` keys. Type-C class status alone
does not establish a negotiated PD contract, source maximum, measured voltage
or current, cable current rating, or peripheral classification, so these
fields are `null` and `device_type` is `unknown`. `telemetry_source` identifies
the result as `linux_typec_sysfs`; an unconfigured or missing port reports
`available: false` and an explanatory `error`.

The controller exposes the same document at
`GET /api/v1/nodes/{id}/pd/state`. It requires `SCOPE_READ`, forwards the
registered per-node bearer token, and preserves nullable status fields without
exposing node credentials.

## Scope and evidence

Focused Rust coverage exercises explicit port selection, role parsing,
disconnect reset, absent port, invalid port/root, and rejected symlinked
attributes. Node route and controller proxy tests cover nullable status,
read-scope enforcement, and per-node bearer forwarding. The node route is
mounted on the bearer-protected compatibility router. No live Type-C hardware
run is claimed.

This is a typed adapter for a kernel OS ABI, not a chip driver or a general
sysfs path-reading mechanism. STUSB4500 I²C telemetry remains the separate
Device IR artifact. The I²C detection/profile behavior from `node/usb_pd.py`,
PDO writes, role swaps, and USB-PD emulation remain unsupported.
