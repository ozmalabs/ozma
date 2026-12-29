# CQ: persistent prediction on one motion tile

Run `/tmp/opencode/ov-peer/bin/python -B predictive.py` from this directory.
The script checks recovery and writes `/tmp/opencode/ov-cq.json`. PyAV 16.1.0
uses libx264/h264, libx265/hevc and libaom-av1/libdav1d via `online.Stream`.
Each encoder takes one current 128×96 synthetic scrolling luma tile with neutral
chroma at CRF 24, nominal 30 fps. No lookahead queue or end flush is used.

The sender keeps only the acknowledged winner's encoder and shadow decoder.
On every fifth tick it tries one rotating fresh challenger; without a compatible
winner it tries the first two allowed codecs in AVC, HEVC, AV1 order. It selects
the smallest payload reaching 32 dB luma PSNR (peak 255), or refuses the tick.
Every 30th tick restricts capabilities for one picture, cycling through the
three codecs to force coverage. HEVC and AV1 starts were forced by this schedule;
the results do not rank codecs. A fresh challenger's headers count against it.

The receiver gets only selected packet bytes and sequence, generation, mode and
anchor metadata. It requires contiguous matching history for prediction and
opens a blank decoder on each anchor. The harness compares all active YUV420P
samples against the sender decode before acknowledgment. It checks decoded
key flags and P picture types, and recomputes source quality on receiver luma.
One selected packet per 30 ticks is discarded before delivery, with immediate
loss feedback. Separate probes reject a missing reference and an infeasible
quality floor and verify recovery. No network or asynchronous feedback is modeled.

## Measured run

180 ticks, 216 encodes, six losses, 174/174 exact decoder matches. All 11 anchors
decoded independently (start, four capability switches, six loss recoveries).
The other 163 delivered pictures decoded as P frames. No measured candidate
failed the quality floor. Bytes include dropped payloads and exclude metadata.

| Codec | Sent bytes | Anchors | P pictures | Min / median luma PSNR (dB) |
| --- | ---: | ---: | ---: | ---: |
| AVC | 40,012 | 7 | 107 | 36.83 / 42.55 |
| HEVC | 16,954 | 2 | 28 | 40.21 / 45.95 |
| AV1 | 12,031 | 2 | 28 | 44.51 / 46.15 |

Delivered ticks took 1.455 ms median, 9.779 ms nearest-rank p95 and 13.098 ms
maximum including selection, both decodes and quality checks. This unpaced
single-process timing excludes synthesis, lost ticks and reporting. The bound
is two candidate encodes per tick; native calls have no hard time limit.
