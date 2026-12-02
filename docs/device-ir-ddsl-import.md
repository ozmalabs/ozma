# DDSL partial import

`ozma-device-import-ddsl` accepts the actual textual DDSL register syntax, for
example `register NAME { address: 0x05, fields: fieldset _ { size-bytes: 4,
field FLAG 0:0 -> bool } }`. It also accepts a bounded JSON register-map
interchange for pipelines that have already parsed DDSL. Both forms emit the
shared `ozma-device-partial-import` report.

The report is deliberately non-executable. DDSL register descriptions do not
identify a physical bus or address, transaction sequencing, identity checks,
timing and retry policy, calibration, units, or safety limits. Those fields
must be reviewed and completed from the device datasheet before compiling an
Ozma artifact.

Example: `cargo run -p ozma-device-ir --bin ozma-device-import-ddsl -- map.json`.
