# EZ — predictive fan-out soak

From `ozma-video/interop/regional`:

```sh
/tmp/opencode/ov-peer/bin/python -B soak.py --frames 1800
/tmp/opencode/ov-peer/bin/python -B soak.py --seconds 3600 --output /tmp/opencode/ov-ez-hour.json
```

The default is 1,800 source frames and `/tmp/opencode/ov-ez.json`. The second
command is a future elapsed-time run. The monotonic clock starts after peer
startup and stops after the last complete batch, before shutdown. A deadline
can fall mid-cycle; `pending_repairs` lists final losses awaiting a next frame.
Only aggregate counters and current prediction state are retained. A successful
run writes the report after checking all worker exits.

Five spawned receiver processes keep their loopback TCP connections throughout.
The parent uses `shared_predictive.Fanout` with the existing PyAV selector,
encoder and shadow decoder. Workers use `distributed` framing and the predictive
receiver. AVC, HEVC and AV1 rotate every 120 frames at CRF 24 with a 32 dB luma
floor. Each 30-frame refresh reunites compatible chains. Every dependent packet
must preserve the sender stream, receiver decoder and generation, including
through other viewers' losses and policy changes. All returned YUV planes must
match the sender shadow byte for byte.

Each 60-frame cycle keeps a and b on the main scope and d on a private scope.
c loses permission after preparation at tick 13 and returns at 32; e joins at
20 and leaves at 50. Checks cover canceled and replayed tickets, stale epochs,
withdrawn access, wrong target and wrong scope. Four workers independently
discard scheduled P-packets before decoding and report their last accepted
sequence. Only that viewer loses sender history and needs a new anchor next tick.

## Local qualification and limits

At 1,800 frames, 3/4/5 viewers were active for 210/1,050/540 frames respectively.
The run checked 7,350 exact YUV matches (6,870 P-frames), 180 losses and 180
isolated repairs, with 60 withdrawals and 59 rejoins (e ends withdrawn). Each
codec accounted for 60 repairs. The harness rejected 11,249 invalid tickets and
3,779 header probes. A separate one-second smoke test exercised elapsed mode.

This is an unpaced run of a repeating 180-frame synthetic 128×96 motion tile.
1,800 frames represent 60 seconds at nominal 30 fps; elapsed time is measured
separately. Membership changes are logical grants on fixed processes. The sender
is local and delivery waits synchronously for each reply, including raw planes.
Loss is deterministic application-level discard over reliable TCP. This does
not measure WAN congestion, concurrent throughput, real disconnects, production
authentication, hardware codecs, memory stability over hours or real content.
The reference is the live shadow decode; no separate unshared replay was run.
