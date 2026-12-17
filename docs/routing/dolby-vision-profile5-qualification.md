# Dolby Vision Profile 5 to HDR10 qualification record

This record separates a deployed Jellyfin experiment from an Ozma transform
qualification. The source media remains private and is not copied into this
repository.

## Reproducible source selection

Select a video stream from the local Jellyfin database using
`MediaStreamInfos.StreamType = 1`, `MediaStreamInfos.DvProfile = 5`,
`MediaStreamInfos.DvBlSignalCompatibilityId = 0`,
`MediaStreamInfos.RpuPresentFlag = 1`, and
`MediaStreamInfos.BlPresentFlag = 1`. Resolve the corresponding `BaseItems.Path`
only on the media host. This identifies a private Profile 5 source without
publishing its title, item ID, or filesystem path.

A read-only inspection of Queen's Jellyfin database on 2026-12-13 found 82
Profile 5 streams. FFprobe verified one locally readable selection as HEVC
Main 10, 1920×1080, `yuv420p10le`, Profile 5 level 4, RPU present, base layer
present, enhancement layer absent, compatibility ID 0, and 1604.768 seconds.
The source has no reported primaries, transfer, or matrix tags. Its size was
1,118,430,900 bytes. This source is a reproducible local test input for the
operator who has access to that database; it is not a downloadable fixture.

## Transform and output profile

The deployed Jellyfin build is FFmpeg 8.1.2-Jellyfin, with CUDA, NVDEC, NVENC,
and `tonemap_cuda` support. The tested CUDA transform software-decodes the
source, sets BT.2020/PQ input metadata, converts frames to P010, uploads them to
CUDA, applies the Profile 5 RPU without tone mapping, and encodes HEVC Main 10
with NVENC. The exact filter expression from the deployed shim is:

```text
setparams=color_primaries=bt2020:color_trc=smpte2084:colorspace=bt2020nc,format=p010le,hwupload=derive_device=cuda,tonemap_cuda=tonemap=none:transfer=smpte2084:matrix=bt2020:primaries=bt2020:range=tv:format=p010le:apply_dovi=true
```

The HLS copy-rewrite path also sets `-init_hw_device cuda=cu:1`,
`-filter_hw_device cu`, `-c:v hevc_nvenc`, `-preset p5`, and
`-profile:v main10`. It signals output primaries `bt2020`, transfer
`smpte2084`, matrix `bt2020nc`, and limited range. Do not add a software
`-pix_fmt` after the CUDA filter; the tested graph keeps frames on the CUDA
device for NVENC.

On 2026-11-22, an 8-second Profile 5 excerpt was converted at 3.11× real time
at 4K on the GTX 1660, and at 2.04× at 2560×1440 on the RTX 3090. The emitted
3840×1540 HLS segment probed as HEVC Main 10, `yuv420p10le`, PQ, BT.2020, and
limited range. Remuxing to the Jellyfin fMP4 HLS format preserved those tags.
No mastering-display or content-light metadata was emitted. A separate
one-frame SDR rendering had SSIM 0.940 against a libplacebo Profile 5 to SDR
render; no threshold was specified. Kodi 21.3 on a Raspberry Pi 5 then played
the converted HDR10 stream on the Samsung Q60R, and the user confirmed correct
colors. This is delegated Jellyfin/shim and receiver evidence, not an Ozma
transform result.

## Qualification still required

The SDR SSIM comparison does not qualify the HDR10 output. The exact source
and output bytes are private and were not retained as repository fixtures.

On 2026-12-14, four matched frames from a second private 4K Profile 5 source
were compared between the CUDA transform above and an independent FFmpeg
6.1.1/libplacebo Dolby Vision application running on Mesa lavapipe. Both paths
produced limited-range BT.2020/PQ 10-bit YUV at 3836×2070. Before calculating
metrics, the run set these comparison tolerances: per-frame 11×11-window luma
SSIM ≥0.98; mean absolute error ≤8 10-bit code values for each Y/U/V plane;
and 99th-percentile absolute error ≤32 codes for each plane. All four frames
passed: luma SSIM was 0.999686–0.999692, plane MAE was 1.27–1.74 codes, and
plane 99th-percentile error was 2–3 codes. The private report is
`/home/matt/.config/ozma/media-qualification/evidence/dolby-vision-profile5-2026-12-14/pixel-comparison.json`.
The raw frames were removed after measurement. This establishes close
agreement for four sampled frames between two independently implemented RPU
applications; it is not a mastering-approved reference or full-program
perceptual qualification. The follow-up comparison below extends the sample
across the source timeline and a second Profile 5 source.

On 2026-12-15, six frames were compared at 2%, 20%, 40%, 60%, 80%, and 98%
through a separate 1920×1080 Profile 5 source (compatibility ID 0, RPU and base
layer present). The candidate used Jellyfin FFmpeg 8.1.2 `tonemap_cuda` with
`apply_dovi=true`, no tone map, and CUDA device 0; `nvidia-smi` identified the
device as the GTX 1660 SUPER UUID `GPU-e88e2536-789f-8b56-b2c0-db9e1197497b`.
The reference used FFmpeg 6.1.1/libplacebo with `apply_dolbyvision=true`,
`tonemapping=clip`, and Mesa lavapipe. Both emitted 1920×1080
`yuv420p10le` BT.2020/PQ limited-range frames. All six passed the existing
limits (per-frame 11×11 luma SSIM ≥0.98, Y/U/V MAE ≤8 codes, and Y/U/V p99
absolute error ≤32 codes): SSIM ranged from 0.997486 to 0.999739, the largest
plane MAE was 2.346 codes, and the largest plane p99 error was 3 codes. The
run is reproducible with the [temporal comparison qualifier](../../scripts/qualify_dolby_vision_profile5_temporal_comparison.py).
The protected report is
`/home/matt/.config/ozma/media-qualification/evidence/dolby-vision-profile5-temporal-2026-12-15/report.json`
(mode 600). It records six frame metrics and the stream selector but no title,
provider item ID, filesystem path, raw frame, or source copy. Together with the
four-frame 4K comparison above, this gives ten matched frames across two
private sources; it remains sampled implementation agreement, not full-program
or mastering-reference validation.

FFprobe also found no source primaries, transfer, or matrix tags, and no
mastering-display or content-light side data; only the Dolby Vision
configuration record was present at stream level, and a sampled 23-packet
excerpt had no static HDR side data. The conversion sets the
BT.2020/PQ output tags explicitly but does not invent absent static metadata.

**Output metadata policy:** preserve source mastering-display and content-light
metadata only when explicitly present and still valid for the output. If
absent, keep these fields absent and report them as unknown; do not synthesize
mastering primaries/luminance or MaxCLL/MaxFALL from Dolby Vision RPU. This
qualification has no validated mapping from its RPU to those HDR10 static
fields. Derivation requires a separately validated mapping and reference
evidence. This closes the metadata-presence decision for the tested Profile 5
source; it does not establish mastering accuracy or receiver HDR signaling.

A fresh named-receiver attempt then opened an eight-second transformed sample
in Kodi 21.3 on `kodilounge`. Kodi reported an advancing HEVC 3836×2070 stream
with `hdrtype=hdr10`, but the live VC4 DRM readback for HDMI-A-1 stayed at
3840×2160/30 Hz with an empty `HDR_OUTPUT_METADATA` blob, Default colorspace,
and 8-bit output. Kodi's settings report HDR display support enabled; the
session runs inside Wayland/labwc. The player was stopped and read back idle.
This is a failed HDR output-signaling result, not proof of HDR on the TV. The
protected readback is
`/home/matt/.config/ozma/media-qualification/evidence/kodi-live-playback-2026-12-14/hdr-output-readback.json`.

To check whether this was caused by the Wayland compositor or missing source
static metadata, I repeated playback in Kodi's standalone GBM/DRM windowing
mode. The converted sample still produced no connector HDR metadata or
BT.2020 colorspace. A separate synthetic HEVC Main 10 HDR10 control contained
mastering-display and content-light SEI values confirmed by FFmpeg
`trace_headers`; Kodi recognized that stream as HDR10 in both Wayland and
standalone GBM, but both paths left the HDR metadata blob empty and colorspace
Default. LightDM and the
normal Wayland Kodi session were restored afterward and the player is idle.
The HDR signaling failure therefore persists with direct GBM output and a
static-metadata control. The Pi connector's capability setting and Kodi's
HDR-aware stream label do not establish that the TV received HDR signaling.
The connected Samsung EDID advertises SMPTE ST 2084 PQ and static metadata
descriptor type 1. During synthetic HDR10 playback, the VC4
`HDMI-A-1/infoframes/hdr_drm` readback contained zero bytes while the AVI
infoframe was present. This confirms the sink advertises HDR10 while the Pi
transmitter emitted no DRM HDR infoframe; the TV's own reported mode remains
unknown.

An earlier 2026-12-14 host check found 737 MiB free on the GTX 1660 SUPER and
245 MiB on the RTX 3090; a short H.264 NVENC probe failed with
`CUDA_ERROR_OUT_OF_MEMORY`. That capacity observation is superseded by the
fresh 8-second Profile 5 transform recorded above. It selected a reproducible
private source by database metadata, ran Jellyfin FFmpeg 8.1.2 with
`CUDA_DEVICE_ORDER=PCI_BUS_ID` and GPU 0, and produced a 1920×1080 HEVC Main 10
Matroska stream in memory. FFprobe verified `yuv420p10le`, limited-range
BT.2020, and PQ. The process appeared on the GTX 1660 SUPER UUID while NeMo
remained active. The report omits the source item identity and filesystem
path; no output file was persisted.

The DVB tuner is a separate, deferred broadcast profile and is unrelated to
this transform gate. Before closing this gate, extend the comparison to more
Profile 5 content and a mastering reference, and repeat playback on a
receiver path that actually sets HDR output metadata and BT.2020 colorspace,
then record the Samsung's reported HDR mode. Both tested Kodi window systems
currently leave the HDMI connector in Default colorspace with an empty HDR
metadata blob.

A read-only receiver check on 2026-12-15 found one active Kodi player, so the
HDR label/display-state query was skipped to avoid disturbing that session.
The previously recorded negative HDR infoframe result remains the latest
output-path evidence; refresh the display readback only after Kodi is idle.
