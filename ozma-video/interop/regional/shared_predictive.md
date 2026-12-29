# DB: sharing predictive packets across four viewers

Run `/tmp/opencode/ov-peer/bin/python -B shared_predictive.py` here. The script
writes `/tmp/opencode/ov-db.json` after both runs and all comparisons pass.

The input is CQ's 128×96 scrolling tile. Each 30-tick block pins one codec
(AVC, HEVC, AV1, twice through), CRF 24 and a 32 dB luma floor. Three viewers
share a scope; a fourth receives identical input in a private scope. Each
group with equal grants and the same acknowledged encoder history gets one
`Selector` and one immutable packet per tick. Every viewer has its own
`Receiver`. One-use local tickets are checked against the viewer and current
grant before delivery. The run rejects ticket swaps within and across scopes,
replay, and use after withdrawal or regrant.

Within each block B loses tick 6 and restarts alone on a fresh anchor at 7.
C withdraws after encoding but before delivery at 12 and rejoins at 16.
A and D continue predicting throughout. A scheduled anchor at 22 reunites
the main scope. Checks cover packet object identity, fresh versus continuous
decoder contexts, key/P types, quality and all active YUV samples against
the sender shadow. The baseline disables grouping and repeats every encode
with identical transitions. The script compares packet metadata, payloads,
decoded planes and events across runs.

PyAV 16.1.0, 180 ticks: 486 shared-run encodes versus 702 repeated (30.8%
saved), producing 219,497 versus 344,473 bytes. Both sent 343,395 payload
bytes across 696 attempts including six drops. Encoding totals include work
before withdrawal. All 690 delivered pictures matched, including 630 P frames.
Each codec produced 38 shared predictive packets and four shared anchors.

This single-process experiment assumes immediate feedback and trusted local
grant administration. Timings include delivery and validation, exclude source
synthesis, and come from one unpaced run per configuration. There is no
network transport, asynchronous revocation or codec ranking in this test.
