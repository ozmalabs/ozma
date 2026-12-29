# Local 1080p AVC refresh latency

Run `uv run --no-project --with av==16.1.0 python keyframe.py` here on the NVIDIA host.
It replaces `/tmp/opencode/fa-keyframe.json` after all checks pass. Each encoder runs
in a separate process with a 30-second timeout. The first two GPUs reported by
`nvidia-smi` are selected individually by UUID.

| Encoder | Open ms | First after open ms | Cold total ms | Warm median ms | Warm p95 ms |
| --- | ---: | ---: | ---: | ---: | ---: |
| libx264 ultrafast | 9.70 | 132.25 | 141.94 | 1.17 | 1.27 |
| NVENC P1 GTX 1660 SUPER | 280.68 | 7.40 | 288.08 | 6.03 | 6.44 |
| NVENC P1 RTX 3090 | 169.66 | 3.72 | 173.38 | 2.15 | 2.36 |

One local run, one cold observation per encoder. Cold starts at codec creation
after imports and source preparation. First use can include lazy initialization
and host scheduling delays. Warm timings cover requesting an I picture through
copying the returned packet into Python bytes, including any GPU upload. The
nearest-rank p95 uses 40 forced refreshes in one context, each following two
inter frames. Every initial and forced packet contained SPS, PPS and IDR in
order. All 123 decoded in fresh software decoders with visible YUV pixels
matching continuous decode. Verification ran outside the timings.

The 12-frame synthetic loop runs unpaced from host memory. QP 24 and fast
low-latency presets do not guarantee equivalent quality or bitrate. Results
exclude capture, transport, decode and display; they do not predict GPU-resident
input performance or production tail latency.

## Grant-scoped provider dispatch

With `CUDA_VISIBLE_DEVICES` set to one local GPU UUID, run `python -B resident.py`
with the same PyAV interpreter. The isolated exercise calibrates both providers
before creating workloads. These probes belong outside viewer startup. It uses
one live slot per provider and compares measured cold cost with resident refresh
p95 only for authorised QP24 profiles. The in-process owner must withdraw its
opaque grant before reassigning a slot. A new grant always starts independent
prediction state. The caller supplies a trusted, monotonically increasing tick
within each active grant. Measurement age is limited to 60 seconds.

The synthetic jobs permit both presets explicitly. Timing estimates and prior
maximum bytes guide admission; actual deadlines and byte caps are rechecked
before output. The exercise verifies each selected packet with a fresh decoder
and writes `/tmp/opencode/fd-provider.json`. This single-owner experiment does
not switch the native node to a different encoder backend.
