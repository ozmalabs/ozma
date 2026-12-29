# EM: synthetic FFmpeg placement

Run `python3 -B ozma-video/interop/regional/placement.py` from the Ozma root
after `hardware.py` on the same host. The demonstration expects the two EF
GPUs with H.264 support and unavailable AV1 encoding. It writes
`/tmp/opencode/ov-em.json`. Only generated `testsrc2` frames enter FFmpeg.

The trusted local owner supplies a snapshot of EF evidence and live inventory,
plus a revocable monotonic lease bound to the entire job. EF records Unix seconds
at probe start in `measured_at`. Undated, future or 30-minute-old snapshots fail
closed, including after a file copy. The recorded digest identifies the input
for audit. This fixture trusts the local producer and host wall clock.

Device order expresses caller preference. A GPU route includes NVENC, CPU
reference decode and same-UUID CUVID byte comparison. Only explicit `cpu`
authorization permits a software retry. Admission charges measured codec times,
including reference decode. The wall deadline also covers probing, verification
and retries. Byte limits apply to the resulting Matroska file. EF subprocesses
can run past a deadline or revocation; their output is discarded and capacity
stays reserved until settlement. Reservations are process-local, one per device
including CPU and two total. Contention tests preoccupy slots deterministically.
Temporary media is removed after verification; the report retains measurements
and decoded hashes. These short runs do not establish live throughput.
