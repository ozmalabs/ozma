# CAN-FD in Device IR

Device IR v1 can declare CAN-FD timing and select the frame format for each
operation. Existing definitions remain classic CAN because `data_bitrate`,
`fd`, and `brs` are optional and default to the old behavior.

```json
{"id":"can0","kind":"can","interface":"can0","bitrate":500000,"data_bitrate":2000000,"extended":false}
```

A `can_send` step may set `fd: true`; `brs: true` requests bit-rate switching
and is only valid with an FD send. `can_receive` uses `fd: true` to match FD
frames explicitly. Classic CAN steps continue to match classic frames even on
an FD-capable binding. Transmit payload lengths must be 0–8 or a legal FD DLC
length (12, 16, 20, 24, 32, 48, or 64); receive `length` is a maximum and can
range from 1 to 64.

The IR compiler validates the declared timing and frame bounds. It does not
configure Linux network interfaces. Before running an artifact, the operator
must configure an FD-capable SocketCAN interface with matching nominal and data
bitrates and include the interface in Ozma's CAN allowlist. Sending also
requires the existing per-interface `:send` opt-in. The node adapter passes the
FD and BRS flags to Ozma's SocketCAN backend and only returns the requested
frame type.

`examples/device/canfd-telemetry.device.json` demonstrates a 12-byte BRS send
and a 64-byte FD receive. `cargo test -p ozma-device-ir --test can_fd` proves
that the production compiler artifact preserves the protocol operations. Node
adapter tests cover 64-byte FD receive and FD+BRS send propagation. The ignored
`live_vcan_runs_compiled_can_fd_artifact` integration test exercises the
compiled artifact against the Linux SocketCAN virtual CAN implementation:

```sh
sudo modprobe vcan
sudo ip link add dev vcan0 type vcan
sudo ip link set vcan0 mtu 72
sudo ip link set vcan0 up
OZMA_LIVE_CAN_FD_IFACE=vcan0 cargo test -p ozma-node --lib \
  buses::device_ir::tests::live_vcan_runs_compiled_can_fd_artifact \
  -- --ignored --exact --nocapture
sudo ip link del dev vcan0
```

The integration test starts frame capture, sends the example's BRS FD frame,
and verifies the decoded counter from the independently looped-back vcan frame.
This environment lacks `CAP_NET_ADMIN`, so creating the interface for a live
run was not possible here.
