# Kernel QUIC benchmark status and userspace baseline

The kernel comparison is currently blocked. In this checkout,
`KernelQuicBackend` is a typed stub: it can report probe availability, but bind
and connect return `NotImplemented`. A kernel TLS helper also does not yet
provide equivalent certificate trust/pinning semantics. Comparing probe cost or
a different security configuration would not be a valid backend benchmark. Do
not enable privileges, change kernel networking, or infer kernel performance.

An opt-in same-host loopback userspace baseline is available; no root or network
reconfiguration is required:

```sh
OZMA_QUIC_BENCH=1 cargo +stable test -p ozma-transport --test quic_baseline_bench -- --ignored --nocapture
OZMA_QUIC_BENCH=1 OZMA_QUIC_BENCH_JSON=/tmp/opencode/quic-baseline.json \
  OZMA_QUIC_BENCH_MARKDOWN=/tmp/opencode/quic-baseline.md \
  cargo +stable test -p ozma-transport --test quic_baseline_bench -- --ignored --nocapture
```

The harness selects `UserspaceQuicBackend` explicitly for both endpoints and
verifies the bound `QuicServer.backend()` is `Userspace`; it never relies on
`auto`, whose kernel probe can succeed while the datapath is unimplemented. It
uses the pinned-certificate client/server path on 127.0.0.1, validates reliable
control-stream echo payloads before timing, then runs five fresh connections
with 100 sequential 1 KiB request/response pairs. It does not measure datagrams:
they are best-effort and require a separate loss-aware workload. JSON schema 1
reports elapsed nanoseconds per repetition, aggregate reliable-payload
bytes/sec, RTT p50/p95/p99 in microseconds, and process CPU time where
`/proc/self/stat` is available.
Metadata includes commit, kernel release, OS, and rustc. Settings are opt-in and
strictly validated; results are labeled **userspace baseline only**. Host
scheduling, CPU frequency, thermal state, crypto provider, and build profile
influence results, so this is not a production capacity claim.

Future comparison requires a working kernel adapter, documented/pinned kernel
API and equivalent certificate verification, plus identical stream and
datagram workloads with correctness checks before timing. Until then, do not
publish kernel benchmark numbers.
