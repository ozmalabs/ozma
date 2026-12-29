# Offline 1080p workload comparison

From `ov-runtime/ozma`, using the existing PyAV environment:

```sh
cargo build --release --locked --offline --target-dir /tmp/opencode/ovnative -p ozma-node --example ov_workloads
/tmp/opencode/ov-peer/bin/python -B ozma-video/interop/workloads/benchmark.py
```

The driver writes `/tmp/opencode/ov-workloads-results.json` after all checks pass.
It temporarily stores 24 packed 1920×1080 opaque RGBA8 fixtures (~190 MiB).
Desktop moves a pointer over static text-like bars; conference animates four
stylized heads and mouths; broadcast pans a textured field under a moving ball
and ticker. These short deterministic sequences favor repeatable motion and
flat colors. They cannot predict compression on camera footage or long GOPs.

Each scene resets state. Cold means frame 0 with context creation; warm means
frames 1–7 with the same contexts. The summary gives mean payload bytes and
median wall milliseconds per frame for each stage. The rows include SHA-256
source identities and RGB errors against the original (8-bit peak 255; null
PSNR for exact matches). Alpha must match. Mean finite PSNR averages per-frame
dB values. Native results require full byte equality before recording zero error.

* Tiled uses 128px OVO1 streams, counting four bytes per tile ID plus operation
  bytes. The trusted fixture decoder in the example checks sequences and OVD1
  checksums, updates a persistent canvas, and copies it to a packed output.
  IDs stay in memory; no batch delimiter or transport framing is charged.
* Temporal starts with an unframed raw RGBA copy in each direction. OVT1 then
  assumes immediate confirmation of each preceding frame. The sender retains
  its owned input; the receiver keeps an independent decoded reference and
  copies the output. No acknowledgement cost is modeled.
* Persistent PyAV uses the software codec options from `persistent/benchmark.py`,
  one requested thread, 30 fps timestamps, GOP 120, no B frames and CRF 28.
  Equal CRF numbers do not imply equal fidelity. Encode includes input copy,
  YUV420p conversion and packet extraction. Decode includes packet construction,
  conversion and packed RGBA extraction. Exactly one immediate packet and frame
  are required, with no delayed flush output. Payload includes in-band headers.

Times include API overhead and internal allocations. Fixture creation, file and
pipe I/O, quality checks, process startup, final flush/teardown, network, security,
display and GPU costs are excluded. This is a single CPU run without isolation;
the first frame is stream-cold, with no attempt to clear process or OS caches.
