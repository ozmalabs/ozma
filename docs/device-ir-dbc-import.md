# DBC protocol import

`ozma-device-import-dbc` converts a bounded CAN DBC file into a reviewable
`ozma-device-partial-import` report. The report is protocol metadata, not an
executable Device IR definition.

```sh
cargo run -p ozma-device-ir --bin ozma-device-import-dbc -- network.dbc \
  --output network.partial.json
cat network.dbc | cargo run -p ozma-device-ir --bin ozma-device-import-dbc -- -
```

The importer retains DBC version and network bitrate metadata, node names,
standard/extended frame identifiers, frame lengths and transmitters, signal
bit layouts, byte order, signedness, scaling, ranges, units, receivers, value
tables, and comments. Multiplexing markers and unsupported DBC declarations are
reported as semantic loss rather than being interpreted as runtime control
flow.

Every report has `completeness.executable: false`. DBC describes how frames are
laid out on a CAN network; it does not identify an approved physical adapter or
interface, authorize identifiers, or provide a device lifecycle. Before any
mapping can be incorporated into an executable `DeviceSpec`, an operator and
device-specific source must supply at least:

- the physical CAN binding, identifier allowlist, bitrate, and transfer/rate
  limits;
- initialization and receive/transmit scheduling, timeout, retry, and failure
  behavior;
- reviewed checksum, counter, freshness, authentication, and multiplexing
  handling; and
- an approved output schema, calibration, units, safety limits, and provenance.

The parser bounds input to 1 MiB and limits lines, nodes, frames, signals,
value tables, comments, and value entries. It rejects malformed frame/signal
records and does not create a `DeviceSpec` or a compiled artifact. The report's
`semantic_loss` field must be reviewed before using any imported mapping as
input to a separately authored device definition.
