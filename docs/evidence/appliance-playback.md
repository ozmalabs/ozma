# A7 · P4/S3 — offline playback fixture

Replay from the repository root with FFmpeg (x264, 10-bit x265, zscale,
tonemap), ffprobe and Lua-enabled mpv on PATH:

```sh
.venv/bin/python scripts/qualify_appliance_playback.py > /tmp/appliance-playback.json
.venv/bin/python -m pytest -q controller/tests/test_appliance_playback.py
```

The [sanitised run](appliance-playback.json) records versions, SHA-256 and
tracks by clip. Join each route's `clip` and `rendition` to `clips`; only
`observation` links a measured run. All clips are temporary. The local fixture
viewer has synthetic-only scope. There is no provider, device or firmware in
this run. One row covers play → seek → pause → resume per route.

Four-second 320×180/25 test patterns carry 48 kHz AAC and an embedded
`mov_text` cue. The HDR10 pattern has static mastering metadata and PQ tags;
its code values are synthetic. The mapped rendition uses the same HDR10 file
with software Hable tone mapping and copied audio/text. Approval is simulated
only for the fixture. The [existing media probe](../../controller/routing/probe.py)
checks formats before playback. mpv must advance, seek within 80 ms of 2 s,
hold position for 300 ms, resume to ≥3.2 s, expose audio/video parameters and
the expected cue, and report ≥10 post-resume absolute A/V offsets ≤100 ms.
These are smoke thresholds. Null outputs do not measure perceived sync,
subtitle rendering, color accuracy or physical output.

Recovery: the simulated SDR-only sink rejects direct HDR10 and offers the
tested mapped clip under the same viewer, grant and endpoint. With no verified
candidate, stop. No production grant or transform approval is issued.

**Remaining evidence:** after A2 and parent gates, the receiver owner should
repeat each blocked route on the named model/firmware, logging build, grant,
controls, rendered cue, independent sync and actual output mode. The display
owner should separately record panel OSD or diagnostics during that run.
Keep HDMI in the lab; only TV-local native Media/browser routes can count
toward standalone, including server transforms. The media owner must supply
authorised [Profile 5](../routing/dolby-vision-profile5-qualification.md)
and approved RPU processing before comparing native DV and converted HDR10.
Neither labels nor pixel comparisons close the signalling gap. No combination
is release-qualified here.
