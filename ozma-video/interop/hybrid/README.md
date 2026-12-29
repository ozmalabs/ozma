# Local hybrid tile benchmark

From this directory, with Python 3 and an existing FFmpeg build with libx264,
libx265 and libaom-av1:

```sh
python3 benchmark.py --bound 8
python3 -B -m unittest -v test_hybrid
```

Four independent 64×64 packed RGBA8 updates share a known opaque black base.
Each candidate travels as a single UDP datagram to the sending socket on
127.0.0.1. The harness supplies mode and geometry separately. Payload sizes
exclude transport, signaling and initial reference costs. `replace` is raw
RGBA; `ovd1` follows `src/live.rs` for the entire tile. The codec candidates
are one-frame YUV420p CRF 28 streams (AVC/HEVC elementary streams, AV1 in IVF).
CRF values are encoder-specific. Corrected payloads include a four-byte
big-endian stream length, the stream and an OVD1 sidecar calculated from a
sender-side decode. This envelope is local to the benchmark. `+exact` fixes
every differing byte; `+bounded` fixes only bytes outside the inclusive bound.

JSON reports measured maximum absolute channel error, mean absolute error
over all RGBA bytes and count of pixels with any error after receiver decode.
Each policy picks the smallest measured payload satisfying its maximum error
(zero for exact), breaking ties in trial order. This offline selection assumes
identical decoder/color conversion behavior; different references can invalidate
corrections. Alpha participates in scoring even though YUV420p drops it.

Timings are single wall-clock samples including process startup and pipe I/O,
excluding network, scoring and envelope assembly. Corrected encode times sum
shared encode, sender decode and sidecar creation. Receiver decodes are fresh.
These synthetic results do not estimate real-time throughput, inter-frame
prediction, network costs or cross-device decoder agreement.
