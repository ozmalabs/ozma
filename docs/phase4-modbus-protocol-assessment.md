# Phase 4B — industrial protocol adapter assessment

## Current implementation boundary

The node has an opt-in SocketCAN service in `ozma-node/src/buses/can.rs` and
generic serial console in `ozma-node/src/serial.rs`. The serial service is a
byte-stream console with a single configured port and DTR/RTS controls; it does
not expose an exclusive transaction lease or RS-485 direction control. The
`ozma-node/src/buses/modbus_rtu.rs` contains the bounded protocol core and a
separate opt-in `RtuSerialTransport` built on `serialport`. It owns one
dedicated device handle, enforces an exact `/dev` path allowlist and rejects
the configured console device, and exposes typed register operations through
`RtuSerialService`. No Modbus TCP or CANopen master implementation was found.

## Decision

Implement Modbus RTU as a separate adapter that owns the port while enabled;
do not multiplex protocol transactions through the interactive serial console.
The adapter needs an explicit allowlist of serial device and slave IDs, baud,
parity, stop bits, response deadline, maximum registers per request, and
read/write function policy. A single per-port async mutex must serialize all
requests and turnaround. CRC16 (Modbus polynomial), response address/function
validation, exception frames, bounded retries, and deadline handling belong to
the adapter. A timeout or partial response must flush/recover the frame state
before another request is sent. Writes require a distinct authorization grant
and backend allowlist.

The serial transport config explicitly carries port, baud, parity, stop bits,
response timeout, slave-ID allowlist, RTS mode, and bounded pre/post transmit
delays. It frames bounded normal read/write and exception responses, clears
partial/stale input on failures, and never retries a transaction. Manual RTS
mode drives active-high TX enable then RX; auto-direction adapters can leave
RTS untouched. The typed service supports holding/input register reads and
single/multiple register writes through the existing function policy; no
arbitrary function-code or raw-frame endpoint is exposed. An authenticated
HTTP adapter now provides typed read and write-register routes, requiring
`modbus.read:<bus-id>:<slave>` or `modbus.write:<bus-id>:<slave>` in addition to
the node bearer guard. Its fake-operation tests prove a read-only principal is
denied before the write backend is called, and that read grants are scoped to
the exact bus and slave. Node startup accepts `--modbus-rtu-device`, the
matching exact `--modbus-rtu-allow`, and `--modbus-rtu-slave-allow`; baud,
parity, stop bits, timeout, RTS mode and delays, bus ID, and write-function
opt-in have separate flags and `OZMA_MODBUS_RTU_*` environment equivalents.
The RTU device is a separate handle and startup rejects a path shared with
`--serial-device`. Writes are disabled unless `--modbus-rtu-write` is supplied,
and then still require the caller grant. Example:

```sh
ozma-node --modbus-rtu-device /dev/ttyUSB2 \
  --modbus-rtu-allow /dev/ttyUSB2 \
  --modbus-rtu-slave-allow 7,8 \
  --modbus-rtu-bus-id plant-a
```

Fake serial and startup tests exercise framing, exceptions, turnaround
ordering, allowlist/console exclusion, and line configuration. They cannot
establish electrical turnaround or fairness on a physical shared bus.

Modbus TCP is deferred until a concrete target/client deployment requires it.
It needs independent connection, unit-ID, timeout, and network access policy;
RTU-over-TCP must not be inferred from RTU support. CANopen is also deferred:
the existing SocketCAN endpoint is a bounded raw frame surface, not a CANopen
stack. No target requirement or node/server role has been identified, so PDO,
SDO, NMT, heartbeat, object dictionary, and node-ID support cannot honestly be
claimed yet.

## Acceptance status

The RTU core tests cover CRC and request frames, typed read responses, protocol
exceptions, malformed frames, write denial before transport access, timeout
without automatic replay, subsequent recovery, and non-overlapping concurrent
transactions. These use an injected in-memory peer; they are not an RS-485
serial integration or offline hardware peer test.

Modbus RTU is therefore **protocol core, dedicated serial transport,
authenticated route, and opt-in node startup wiring implemented; acceptance
partial**. Verification includes
`cargo test -p ozma-node --lib buses::modbus_rtu::tests` (8 passed),
`cargo test -p ozma-node --lib buses::modbus_rtu::http_tests` (2 passed), and
`cargo test -p ozma-node --bin ozma-node modbus_rtu_startup_tests` (5 passed),
including an assertion that both write function flags default to disabled.
The focused tests use fake in-memory peers, injected HTTP operations, or config
construction; no independent offline peer or physical shared-bus evidence
exists. Independent-peer recovery, electrical turnaround, and service to other
peers remain open. Do not advertise RTU as a deployed hardware capability
until those gates pass.
