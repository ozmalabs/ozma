# EF local FFmpeg hardware probe

Run `python3 hardware.py` here with system FFmpeg, ffprobe and nvidia-smi.
`/tmp/opencode/ov-ef.json` records at most nine encoder trials and twelve
hardware decoder trials. The host has two NVIDIA GPUs; this probe tests
NVENC and CUVID on the first two GPUs listed, selecting one CUDA UUID per
process. It does not enumerate other acceleration APIs. Only run where
both devices are authorized. No capture device, network or publisher is used.

Each trial uses the same eight 320×192 YUV420P testsrc2 frames at 30 fps.
Software encoders use CRF 24 and NVENC uses constant QP 24; these settings
do not match quality or bitrate. Sizes include Matroska overhead. Times are
single process wall times including startup, I/O and device initialization.
Jobs run serially with a 12-second timeout per command. The encoded size
limit is one raw clip (737280 bytes); FFmpeg can overshoot, so check again
before accepting. These bounds do not cap driver or native memory.

Encoder eligibility requires the expected stream format and dimensions,
eight CPU-decoded frames and worst-frame luma PSNR ≥32 dB against source
(peak 255). Hardware decoder eligibility separately requires identical
Y, U and V bytes in display order to the CPU decode and the same quality
floor. Both GPUs try each CPU stream independently; each NVENC stream
also goes through its own GPU's decoder. A hardware-only route needs both
eligibility flags. Unsupported trials retain FFmpeg diagnostics and are
excluded. Other failures or mismatches fail the run. Results apply only
to this clip and configuration; no runtime route is changed.
