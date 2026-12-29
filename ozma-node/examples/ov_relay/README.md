# Regional relay qualification (loopback)

From the Ozma workspace root:

```sh
cargo build --offline --locked --target-dir /tmp/opencode/ovnative -p ozma-node --example ov_relay
cargo run --offline --locked --target-dir /tmp/opencode/ovnative -p ozma-node --example ov_relay -- --frames 512 --fail-at 193
/tmp/opencode/ovnative/debug/examples/ov_relay --frames 100000 --drop-every 17
```

`--frames` defaults to 120. `--fail-at` is the zero-based first standby frame (default: halfway). `--drop-every N` omits each Nth whole access unit on viewer 5's leg only, counting from 1 and protecting the first frame on both paths. Use 0 (default) or N >= 2. The relay signals omissions over reliable control; the publisher schedules a keyframe after each omission. Unexpected loss, wrong sequence, corrupt video, failed process checks or a 10-second frame timeout fail the run. Check exit status before consuming the single success JSON object on stdout.

The parent launches two fresh child processes. Each binds an ephemeral `127.0.0.1` port and reports its certificate DER over its own stdout pipe. The publisher and two viewers each establish their own pinned native QUIC session to each relay. Only the planner-selected relay gets video. It forwards Ozma video datagrams without decoding. The parent kills and reaps the primary (checks SIGKILL on Unix), marks the site down, verifies the old paths are denied and replans. It requests a fresh AVC keyframe for standby. Each viewer has its own assembler and decoder in the parent. Checks cover encoded bytes, sequence, track, keyframe flag, decoded moving target and background luma, and agreement across both decoded luma planes when both receive a picture.

Timing uses the parent's monotonic clock, in microseconds:

- `first_picture_us`: from before launching both children through checking both first pictures.
- `primary_kill_to_wait_us`: kill request through confirmed exit. `recovery_us`: from that same kill request through first checked standby picture per receiver; top-level value is the slower receiver.
- `media_us`: synthetic frame loop including encode, failover, transport and decode. `encoded_bytes` counts AVC once at source; `upstream_datagrams` counts submitted video fragments before fanout. Receiver counts are decoded pictures by path and signaled omissions.

This is a local, sequential, one-frame-in-flight exercise with warm standby connections and static synthetic planner reports. Frames are 160×96 with nominal 30 fps timestamps, sent as fast as checks complete. Parent-observed process exit triggers recovery between frames. Timings exclude autonomous network failure detection and cold reconnection. Scheduled omissions exercise decoder refresh with known loss, without simulating random packet loss. TLS terminates at each relay; this assumes a trusted local host, with server pinning and no production client authorization. Results do not establish WAN, multi-host, production capacity or end-to-end encryption properties.
