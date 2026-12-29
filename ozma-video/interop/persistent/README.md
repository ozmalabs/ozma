# Persistent software codec benchmark

Run from this directory with an existing PyAV environment:

```sh
/tmp/opencode/ov-peer/bin/python -B benchmark.py --out /tmp/opencode/ov-persist-run
```

`report.json` contains versions, per-frame samples and summaries. All paths use
the same 31 packed 128×128 RGBA frames: a 32×32 red square with a translucent
strip moves across a fixed gradient. Raw copies the buffer twice. OVD1 starts
from opaque black and then uses the previous exact frame. Video uses CRF 28,
YUV420P, 30 fps timestamps, no B frames and one requested thread per context.
The encoder and separate sender and receiver decoders persist across frames.
Each call must produce exactly one packet or frame, with no output on flush.

Cold is frame zero including context creation and opening, excluding process
startup. Warm summarizes frames 1–30: median milliseconds, mean bytes, mean
absolute RGBA channel error (MAE), mean count of pixels with any error and
worst absolute channel error. Encode/decode include pixel conversion. Exact
video adds sender decoding and Python OVD1 generation to encode, and patch
application to decode. Counts include 68 bytes per exact video header; timings
exclude framing, SHA-256, quality checks, file I/O and transport. Only frame zero
is exported. Later video frames may require earlier frames.

`avc.ovc1`, `hevc.ovc1` and `av1.ovc1` each contain a big-endian
`>4sBBHQQHHII32s` header: `OVC1`, codec (1 AVC Annex B, 2 HEVC Annex B,
3 AV1 raw OBU), zero error bound, zero reserved, epoch and sequence both 1,
width, height, encoded length, correction length, SHA-256 of `target.rgba`.
The independent access unit and OVD1 correction follow. The matching
`avc.rgba`, `hevc.rgba` and `av1.rgba` files are uncorrected sender decodes.
The benchmark checks each export with a fresh decoder and verifies every
corrected frame byte for byte. Decoder color conversion must match the sender
for the OVD1 reference tag to validate.

The `.canonical` variants set the profile field to 1 and generate their OVD1 correction against explicitly converted I420 planes. The default `.ovc1` files retain profile 0. `python3 -B ../../endpoint/test_hybrid_browser.py /tmp/opencode/ov-persist-run` exercises the installed archive with Firefox or an `OZMA_CHROMIUM` executable override. The `sender` case injects reference pixels to isolate correction handling; only `webcodecs` and `canonical` decode the actual codec stream in the browser. An incompatible decoder must request a refresh and accept the independent raw recovery picture before continuation.
