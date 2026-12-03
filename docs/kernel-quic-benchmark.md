# QUIC loopback benchmark (userspace baseline)

This is an opt-in loopback baseline, not a kernel-vs-userspace comparison. The
kernel QUIC client currently rejects a non-empty peer DER pin, while the
userspace client needs the server's self-signed certificate trusted. There is
no explicit test-only trust API shared by both backends. Do not pass an empty
pin to production or relax the pinned-certificate check to enable benchmarking.
Until the adapter provides safe, explicit test trust, kernel comparative
measurements are blocked. This harness always constructs `UserspaceQuicBackend`
explicitly and verifies its reported kind; it cannot silently fall back.

Run on a stable Rust toolchain:

```sh
RUSTC=/home/matt/.cargo/bin/rustc rustup run stable cargo test \
  -p ozma-transport --test quic_benchmark --no-run --offline
```

Run the emitted test executable directly (Cargo's test invocation may only
build the integration target in this environment):

```sh
OZMA_QUIC_BENCHMARK=1 OZMA_QUIC_BENCHMARK_ITERATIONS=10000 \
  target/debug/build/ozma-transport/*/out/quic_benchmark-* \
  --ignored --nocapture userspace_stream_datagram_loopback_benchmark \
  2>&1 | tee quic-userspace-benchmark.txt
```

The benchmark first validates exact echoed payload/channel correctness for a
stream and a datagram, outside the timed region. It then measures request/echo
round-trip latency separately for both channel types, reports p50/p95/p99,
payload throughput, elapsed time, PID, OS/architecture/kernel version, and raw
`/proc/self/stat` snapshots plus user+system CPU tick delta where available.
Retain the raw output alongside machine/kernel configuration; results are
host-specific and are not claims about kernel QUIC. Only a live run yields
measurements. The default harness settings are 10,000 iterations and 64-byte
payloads; payloads above 1000 bytes are rejected to fit the session datagram
channel limit. Ordinary cargo tests do not run the ignored benchmark.

Configuration parsing has ordinary tests. `OZMA_QUIC_BENCHMARK` must be `1`
to run, or unset/`0` to remain disabled; iteration and payload overrides must
be positive integers.
