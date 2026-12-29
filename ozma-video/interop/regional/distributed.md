# DL: predictive fan-out over loopback TCP

Run `/tmp/opencode/ov-peer/bin/python -B distributed.py` here. A successful
run writes `/tmp/opencode/ov-dl.json` after all four child processes exit.

The sender runs DB's unshared baseline locally, then uses its shared `Fanout`
with four spawned Python receivers. Each has a dedicated TCP connection to
127.0.0.1, bound at startup to a viewer by a one-time nonce and process ID.
Records have two big-endian unsigned 32-bit lengths, a JSON header and a
binary body. Policy changes clear the receiver's decoder and require an
acknowledgment. Each frame identifies viewer, scope, grant revision, sequence,
prediction generation, mode and anchor status. The sender checks one-use
tickets before sending media. Receivers reject misaddressed, wrong-scope,
withdrawn and obsolete grants in probes carrying no media.

Each 30-frame block pins AVC, HEVC or AV1 (two cycles, CRF 24, 32 dB luma
floor) on the same 128×96 scrolling tile. A, B and C start together; D has
a private scope. B discards frame 6 before decode and reports its last good
sequence. Only B loses its sender reference and restarts at 7. C withdraws
after preparation at 12, receives no media through 15 and rejoins on a fresh
anchor at 16. The refresh at 22 reunites the main scope. The test checks
encoder identity after feedback, decoder continuity, packet equality with
the baseline and every returned YUV plane against both baseline and shadow.

PyAV 16.1.0: 486 encodes versus 702 unshared (216 saved, 30.8%). The sender
produced 219,497 encoded bytes and sent 343,395 media bytes in 696 attempts.
All 690 decoded pictures matched, including 630 P pictures. Each codec had
38 shared P packets, four shared anchors, two isolated repairs and two
withdrawals. The run checked 1,068 local ticket denials and 372 wire denials.

This is a trusted loopback experiment with synchronous feedback. Loss is
injected at the application layer after TCP delivery. Payload counts exclude
framing, policy traffic and full decoded planes returned for verification.
It does not measure network throughput, concurrent revocation or WAN security.
