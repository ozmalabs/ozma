# Linux Type-C sysfs status report

## Implemented

`ozma-node --typec-port portN` opts into an authenticated, read-only
`GET /pd/state` view over one explicit port under `/sys/class/typec`. For
staging and tests, `--typec-sysfs-root PATH` overrides the class root and is
valid only when `--typec-port` is also supplied. Port names accept only
`port` followed by decimal digits. The adapter does not enumerate ports or
accept attribute paths from the request or artifact.

The embedded `linux-typec-port` Device IR artifact declares `connected`,
`power_role`, and `data_role` outputs and executes through the shared
interpreter. Its fixed Type-C bus adapter reads only `power_role` and
`data_role`; connection state comes from the selected port's
`portN-partner` entry. Attribute reads are capped at 256 bytes and reject a
final-component symlink. The partner class entry may be a symlink; only its
presence is checked and its target is never opened. When the partner is absent,
connection-scoped role outputs reset to unknown/zero before the API projection
maps them to `none`/`null`.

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

The Type-C artifact is embedded and compiled at build time. Its typed bus
adapter is for this kernel ABI; it is not a general sysfs path-reading
mechanism. STUSB4500 I²C telemetry remains a separate Device IR artifact. The
I²C detection/profile behavior from `node/usb_pd.py`,
PDO writes, role swaps, and USB-PD emulation remain unsupported.
