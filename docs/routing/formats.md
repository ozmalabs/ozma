# Format System

**Status**: Draft

## Conformance

The key words "MUST", "MUST NOT", "REQUIRED", "SHALL", "SHALL NOT", "SHOULD",
"SHOULD NOT", "RECOMMENDED", "MAY", and "OPTIONAL" in this document are to be
interpreted as described in [RFC 2119](https://www.ietf.org/rfc/rfc2119.txt).

## Abstract

Formats describe the shape of data at any point in the routing graph. Every port
MUST advertise its capabilities via a FormatSet, and the router MUST negotiate a
concrete format for each link before a pipeline is activated. Format negotiation
MUST follow three phases -- enumerate, restrict, fixate -- ensuring that data
flows are always well-typed and bandwidth requirements are known ahead of time.

## Specification

### Format Structure

A format is a media-type-specific description of data shape:

```yaml
Format:
  media_type: video | audio | subtitle | hid | screen | rgb | control | data
  # one of the following, depending on media_type:
  video: VideoFormat?
  audio: AudioFormat?
  subtitle: SubtitleFormat?
  subtitle_tracks: SubtitleFormat[]?  # optional companion tracks on video
  selected_subtitle_stream_index: uint?  # selects one attached video subtitle
  hid: HidFormat?
  screen: ScreenFormat?         # rendered frames/widgets for small screens
  rgb: RgbFormat?               # LED color data for RGB endpoints
  control: ControlFormat?       # control surface input/feedback
  data: DataFormat?
```

Every port MUST include exactly one media-type-specific sub-structure matching
its `media_type` field. The optional companion fields above are valid only on
video formats. Consumers MUST ignore unrecognised media types.

**VideoFormat**:

```yaml
VideoFormat:
  schema_version: uint          # currently 3; identifies this serialized contract
  codec: string                 # "raw", "h264", "h265", "av1", "vp9", "mjpeg", "ndi"
  container: string?            # "rtp", "rtsp", "hls", "mpegts", "raw", null
  resolution: Resolution        # { w: uint, h: uint }
  framerate: float              # frames per second
  color_space: string?          # legacy aggregate; prefer explicit fields below
  bit_depth: uint?              # 8, 10, 12
  hdr: bool?                    # true/false only when known; omitted means unknown
  chroma_subsampling: string?   # "4:4:4", "4:2:2", "4:2:0"
  bitrate_bps: uint64?          # for compressed codecs
  profile: string?              # codec profile ("main", "high", "baseline")
  level: string?                # codec level
  keyframe_interval: uint?      # frames between keyframes
  lossy: bool                   # true for all compressed codecs except lossless modes
  pixel_format: string?
  color_primaries: string?      # e.g. bt709, bt2020
  transfer_characteristics: string? # e.g. bt709, smpte2084, arib-std-b67
  matrix_coefficients: string?  # e.g. bt709, bt2020nc
  color_range: string?          # full or limited
  hdr_format: string?           # hdr10, hdr10_plus, hlg, dolby_vision
  dolby_vision_profile: uint?
  dolby_vision_level: uint?
  dolby_vision_compatibility_id: uint? # zero is a valid reported value
  dolby_vision_rpu_present: bool?       # omitted means unknown
  dolby_vision_base_layer_present: bool?
  dolby_vision_enhancement_layer_present: bool?
  mastering_display: object?    # preserve probe fields without fabricating absent values
  content_light: object?       # e.g. MaxCLL and MaxFALL when reported
  interlaced: bool?             # omitted means unknown
  frame_rate_mode: string?      # constant, variable, or unknown by omission
  evidence: object?             # per-property source, basis, confidence, and freshness
```

For schema version 2 and later, absent optional color and HDR properties mean unknown.
They MUST NOT be interpreted as SDR, BT.709, full range, or a compatible Dolby
Vision base layer. `hdr` is a derived summary only when the source provides
enough evidence; `hdr_format` and the original color and HDR metadata carry the
actual distinctions. When reading version 1 records, the historical default
`hdr: false` cannot establish that the source was SDR; readers SHOULD treat a
missing v1 `hdr` field as unknown. Preserve unknown and source evidence through
negotiation and serialization.

Dolby Vision profile, level, base-layer compatibility ID, and RPU/base-layer/
enhancement-layer presence are independent facts. A probe that reports the
DOVI configuration record but omits the layer flags establishes the profile,
level, and compatibility ID only; the layer flags remain unknown. Other
provider metadata may supply separate claims with its own evidence and must not
be used to fill a probe's unknown values without an explicit merge policy.

`MediaPresentationFormat` schema version 1 groups one container presentation
with its video, audio, and subtitle tracks. A subtitle track records codec,
text/image kind, language, role, forced and SDH properties, whether the track
needs burn-in for a receiver, and per-field evidence. Unknown values remain
omitted. Image subtitles must not be treated as renderable text, and a receiver
that cannot render an image subtitle needs a verified burn-in transform before
the path can be planned.

Standalone timed-text assets also have a `subtitle` `Format` variant. Its
codec, text/image kind, language and role reuse the subtitle track contract;
format ranges negotiate accepted subtitle codecs. The current FFmpeg executor
verifies and runs single-file text conversion among supported SubRip, ASS/SSA,
and WebVTT encoders.

A video `Format` may carry the synchronized `subtitle_tracks` bundle and an
explicit `selected_subtitle_stream_index`. This binds a burn-in edge to the
probed stream identity instead of treating a video-only codec as sufficient
input. The verifier currently supports one selected text track at a time,
known SDR video, unchanged geometry/frame rate, and a subtitle-free output.
Execution verifies the source bundle and that all subtitle streams were
removed; qualification also checks that cues exist. The synthetic 25 fps
fixture preserved AAC and measured an 18.833 ms change in packet end-offset
against a 50 ms tolerance. This does not establish perceived or receiver A/V
synchronization. Image subtitles and HDR burn-in remain unsupported.

The controller's `probe_local_file` adapter invokes local `ffprobe` without a
shell, with a timeout and a 2 MiB output cap. It binds observations to a
size/mtime source revision and gives field evidence a default 24-hour lifetime.
It preserves reported color fields and HDR side data. It classifies HDR10 only
when PQ transfer and mastering-display side data are both present, and Dolby
Vision only when DOVI side data includes a profile. A transfer tag alone does
not establish HDR. DOVI profile, level, compatibility ID, and explicitly
reported layer flags retain separate ffprobe provenance; omitted flags remain
unknown. Receiver rendering support remains receiver-dependent and unknown.

`verify_ffmpeg_video_transform` can qualify a specific video-encode edge using
a local fixture: it probes and checks the declared source format, executes the
selected build's encoder, probes the output, checks target fields and container,
and verifies audio/subtitle track continuity. The resulting verified capability
is tied to that FFmpeg build fingerprint. The caller still supplies estimated
quality loss and latency; this verification does not measure visual quality or
generalize beyond the exercised fixture and settings.

`execute_ffmpeg_plan` materializes verified `remux`, `video_encode`,
`video_color_convert`, `video_tone_map`, `audio_encode`, text
`subtitle_convert`, and selected text `subtitle_burn_in` steps. Subtitle
conversion qualification and each execution compare bounded ffprobe cue
packets: cue count and text must match, and start times and durations must stay
within 50 ms. Color conversion is currently limited to explicit
fresh 8-bit yuv420p SDR contracts and FFmpeg's inventoried
`colorspace` filter. It preserves codec, container and geometry, then probes
the resulting color metadata. A synthetic SMPTE color-bar round-trip checks
first-frame RGB channel error after converting output back to BT.709 (mean ≤1,
p95 ≤4 on FFmpeg 6.1.1); this is not broad perceptual or display qualification.
HDR10-to-BT.709 tone mapping now compares seven grayscale levels and six
BT.2020 primary/secondary patches against analytic Hable, matrix, clipping, and
BT.709 OETF references on one synthetic HDR10 fixture. Real-content quality,
broader gamut accuracy, and display qualification remain open. Other HDR
transforms are unsupported. The executor
stages in the destination directory, probes each step output, checks the
declared target codec and known format fields, checks audio/subtitle track
continuity, and publishes without overwriting an existing path. It checks each
capability's input and output against the corresponding plan boundaries,
checks the transform's FFmpeg revision against the selected build, and
verifies required encoders and filters are listed by that build. Format
boundary comparison ignores evidence metadata while requiring identical
representation semantics. The
`discover_ffmpeg_build` inventory reports available encoders, decoders, filters,
and build flags; these are discovery evidence only. The executor does not yet
measure perceptual quality, qualify image subtitle paths, or select among
hardware backends.

The optional `evidence` map is keyed by the property name and records the
provenance of that property. Its basis is `declared`, `probed`, `measured`, or
`inferred`; it also carries a non-empty source identifier and may carry
confidence in `[0,1]`, `observed_at`, and `expires_at` timestamps. An evidence
record without `observed_at` has unknown freshness. Omit an evidence entry when
provenance is unavailable. Do not synthesize evidence for default values.
Consumers must treat expired observations as stale and must not use unknown or
stale values to satisfy a hard media constraint without a refresh or an
explicit policy that permits stale evidence.

`check_required_properties` enforces this rule for concrete format records.
`plan_transforms` accepts `required_target_properties` and rejects values that
are absent, lack observation time, are expired, or do not match the requested
value. It also accepts an estimated latency ceiling, per-resource capacity
budgets, and a maximum output bandwidth. Latency sums across the chain;
resource budgets constrain the peak requirement of a sequential transform
step. Compressed output with unknown bitrate cannot satisfy a bandwidth cap.
The general graph `ConstraintChecker` still negotiates advertised port ranges
separately and does not yet consume concrete media facts or these plans.
`Router.recommend_media` is the explicit media path: the caller supplies the
observed source format and exact receiver format, verified transform
capabilities scoped to that router, and optional required target properties.
The router composes the plan with reported latency and bandwidth (both required
on every physical link) and declared port output ranges,
then includes the serialized plan and transform count in the returned pipeline.
A missing port format declaration
or a port that cannot carry the selected output rejects that path. The generic
`recommend` path keeps its previous range-only behavior. `max_quality_loss` in
the media stream constraints limits the normalized transform loss; its scale
still needs calibration against measured quality. Every declared transform
resource must have a corresponding router capacity budget before that
capability can be selected.

**AudioFormat**:

```yaml
AudioFormat:
  schema_version: uint          # currently 2; identifies this serialized contract
  codec: string                 # "pcm", "opus", "aac", "flac", "vban", "aes67"
  container: string?            # "rtp", "vban", "raw", null
  sample_rate: uint             # Hz (44100, 48000, 96000, 192000)
  channels: uint                # 1=mono, 2=stereo, 6=5.1, 8=7.1
  bit_depth: uint               # 16, 24, 32
  sample_format: string?        # "int", "float"
  bitrate_bps: uint64?          # for compressed codecs
  frame_size: uint?             # samples per frame/packet
  lossy: bool                   # true for opus, aac, mp3, etc.
  channel_layout: string?       # "stereo", "5.1", "7.1", "7.1.4", "custom"
  channel_map: string[]?        # per-channel labels: ["FL","FR","FC","LFE","SL","SR"]
  profile: string?              # codec profile when known
  language: string?             # track language tag
  role: string?                  # main, commentary, descriptive, etc.
  loudness_lufs: float?          # measured or declared integrated loudness
  evidence: object?              # per-property evidence, same contract as video
```

When `channel_layout` is `"custom"`, a `channel_map` MUST be provided. For
standard layouts (`"stereo"`, `"5.1"`, `"7.1"`, `"7.1.4"`), `channel_map` is
OPTIONAL -- if omitted, the canonical channel order for that layout MUST be
assumed.

**HidFormat**:

```yaml
HidFormat:
  device_type: string           # "keyboard", "mouse", "gamepad", "tablet", "consumer"
  report_rate_hz: uint          # how often reports are sent
  report_size_bytes: uint       # size of each report
  protocol: string              # "boot", "report", "ozma-extended"
  absolute_positioning: bool    # true for tablets/touchscreens, mouse uses absolute
```

**ScreenFormat** (visual content for displays, including small/embedded screens):

```yaml
ScreenFormat:
  encoding: string              # "raw_rgb", "raw_rgb565", "jpeg", "png",
                                # "widget_def", "typed_data"
  resolution: Resolution?       # { w: uint, h: uint } -- native panel resolution
                                # (null for typed_data -- device handles layout)
  framerate: float?             # target refresh rate (null for event-driven updates)
  color_depth: uint?            # bits per pixel (16 for RGB565, 24 for RGB888)
  color_space: string?          # "srgb", "monochrome"
  rotation: uint?               # 0, 90, 180, 270 -- panel orientation
  dithering: bool?              # whether the sink supports dithering (for low-depth panels)
  partial_update: bool?         # can the sink accept partial frame updates?
  rendering_tier: uint          # 0=pixel sink, 1=upstream UI render,
                                # 2=native widget render, 3=data-driven render
  data_schema: DataSchema?      # for tier 3: what data fields the device accepts
```

Screen encoding `typed_data` (tier 3) is for devices or display methods that
consume structured data and choose their own presentation. They do not need to
receive a reconstructed frame. Examples: an ESP32 with custom firmware that
shows temperature/status, a phone app showing scenario state, a wall-mounted
tablet running its own dashboard, or an e-ink display that formats its own
layout from received values. A device may advertise several methods, including
both a typed-data method and a pixel sink.

Every typed-data method MUST identify the schema or schemas it consumes. The
publisher MUST validate data against the negotiated schema, and MUST NOT send
fields that the recipient has not declared or negotiated. Schema and field
identifiers SHOULD be namespaced so independently developed providers and
display methods can interoperate without a closed global field enum.

**DataSchema** -- describes what typed data a tier-3 screen accepts:

```yaml
DataSchema:
  fields: DataField[]           # what the device wants to receive
  update_mode: string           # "event" (on change), "poll" (periodic), "push" (controller decides)
  max_update_rate_hz: float?    # maximum rate the device can handle (null = unlimited)

DataField:
  key: string                   # namespaced field identifier (e.g., "org.ozma/node.status")
  type: string                  # "string", "number", "bool", "enum", "timestamp", "list", "object"
  unit: string?                 # for numbers: "celsius", "percent", "bytes", "bps", etc.
  enum_values: string[]?        # for enum type: allowed values
  description: string?          # human-readable description
  required: bool                # must the controller provide this field?
  default: any?                 # value to display if not provided
```

`DisplayMethod` describes a rendering method available on a display or
reachable renderer service:

```yaml
DisplayMethod:
  id: string                    # namespaced method identifier
  accepts: string[]             # content types, semantic entity kinds, UI descriptions, or pixel formats
  schemas: string[]?            # structured-data schemas accepted by this method
  location: device | graph_service | either
  outputs: FormatSet            # concrete visual formats emitted by the method
  interactions: string[]?       # supported inputs such as touch, buttons, pointer
  configuration_schema: string? # optional method-specific configuration
```

Method identifiers and schemas are extensible. The display resolver matches
the content representation and any interaction requirements to the methods a
display or renderer advertises. A method may consume semantic entities, typed
data, a widget tree, or pixels; those are distinct accepted representations.

This makes structured `data` a first-class format for display endpoints. A
provider publishes typed values or semantic entities; a display method
subscribes to the fields it understands and renders them according to its own
layout, style, and physical capabilities. A method MAY accept, for example,
`{active_scenario: string, node_count: number, cpu_temp: number, alerts: list}`
and update only when values change. The method may run on the display or as a
graph service. The route delivers the declared representation; it does not
assume the controller must construct a bitmap first.

**RgbFormat** (LED color data for addressable LEDs, RGB zones, fixtures):

```yaml
RgbFormat:
  encoding: string              # "rgb888", "rgb565", "rgbw", "hsv", "ddp", "artnet", "e131"
  led_count: uint               # number of individually addressable LEDs
  framerate: float              # refresh rate (typically 30-60 fps)
  zones: uint?                  # number of addressable zones (if not per-LED)
  color_depth: uint             # bits per channel (8 for RGB888, 5/6/5 for RGB565)
  white_channel: bool?          # RGBW support
  gamma_corrected: bool?        # whether data is pre-gamma-corrected
```

**ControlFormat** (control surface input and feedback):

```yaml
ControlFormat:
  protocol: string              # "midi", "osc", "hid_gamepad", "hid_consumer",
                                # "streamdeck", "shuttlepro", "evdev", "serial"
  inputs: ControlInputSet?      # what the device can send (buttons, faders, encoders)
  outputs: ControlOutputSet?    # what the device can receive (LEDs, displays, motor faders)
  report_rate_hz: uint?         # input report rate
  bidirectional: bool           # does this device accept feedback?
```

**ControlInputSet**:

```yaml
ControlInputSet:
  buttons: uint?                # number of buttons/keys
  faders: uint?                 # number of faders/sliders
  encoders: uint?               # number of rotary encoders
  xy_pads: uint?                # number of XY touch pads
  axes: uint?                   # number of analog axes (gamepad sticks, triggers)
  pressure_sensitive: bool?     # velocity/pressure on buttons
  touch_strips: uint?           # number of touch strips
```

**ControlOutputSet** (feedback capabilities):

```yaml
ControlOutputSet:
  button_leds: uint?            # number of LED-backlit buttons
  led_colors: uint?             # color depth per LED (1=on/off, 3=RGB, etc.)
  displays: ScreenEndpoint[]?   # embedded screens (e.g., Stream Deck LCD, X-Touch scribble strip)
  motor_faders: uint?           # number of motorised faders
  led_rings: uint?              # number of encoder LED rings
  rumble_motors: uint?          # haptic feedback motors
```

**DataFormat** (for arbitrary data streams -- clipboard, file transfer, etc.):

```yaml
DataFormat:
  encoding: string              # "raw", "protobuf", "json", "msgpack"
  schema: string?               # schema identifier if applicable
  max_message_size: uint?       # maximum single message size in bytes
```

### FormatSet -- Capability Advertisement

Every port MUST advertise its capabilities via a FormatSet. A FormatSet
describes everything a port can handle as a list of formats with optional
ranges:

```yaml
FormatSet:
  formats: FormatRange[]

FormatRange:
  media_type: video | audio | subtitle | hid | screen | rgb | control | data
  # Ranges allow compact expression of capabilities.
  # Each field can be a single value, a list of accepted values, or a range.
  video:
    codec: ["h264", "h265", "mjpeg"]           # any of these
    resolution: { min: {w: 320, h: 240}, max: {w: 3840, h: 2160} }  # range
    framerate: { min: 1, max: 60 }             # range
    # ... other fields follow the same pattern
  subtitle_codecs: ["subrip", "ass", "webvtt"]
```

This is directly inspired by PipeWire's SPA format enumeration -- ports
advertise ranges, and the router computes intersections to find compatible
formats.

### Format Negotiation

Format negotiation MUST follow three phases, adapted from PipeWire's model for
distributed operation:

**Phase 1: Enumerate**

Each port in a candidate pipeline MUST report its FormatSet. The router
collects all of them.

**Phase 2: Restrict**

The router MUST compute the intersection of FormatSets across each link. If
the intersection is empty, a converter MUST be inserted (adding a hop) or the
pipeline MUST be rejected.

The intent's constraints and preferences further restrict the intersection:
- Constraints MUST remove formats that violate hard limits
- Preferences SHOULD rank remaining formats

**Phase 3: Fixate**

The router MUST select one concrete format per link. Selection criteria (in
priority order):

1. MUST satisfy all constraints
2. SHOULD minimise conversions (prefer native format passthrough)
3. SHOULD match preferences (resolution, framerate, codec, etc.)
4. SHOULD prefer hardware-accelerated codecs if `prefer_hardware_codec` is set
5. Among equal candidates, SHOULD prefer lower bandwidth consumption

Fixation MUST be **deterministic** -- given the same graph, intent, and
measurements, the router MUST always select the same format. This makes
pipelines predictable and debuggable.

**Pre-computation**: Because the graph topology is known ahead of time (devices
are discovered, capabilities are enumerated, links are measured), format
negotiation is not a runtime handshake. The router MUST pre-compute pipelines
and their formats. When a pipeline is activated, the format is already decided.
This is fundamentally different from RTSP/SDP negotiation, which happens at
session setup time. Ozma's negotiation happens at graph-change time -- device
discovery, link metric updates, intent changes.

### Bandwidth Calculation

Bandwidth calculation MUST account for the negotiated format. Every format
implies a bandwidth requirement. The router MUST calculate this as follows:

**Uncompressed video**: `width * height * bit_depth * channels * framerate` bits/sec
- Example: 1920x1080x24x1x30 = 1,492,992,000 bps (~1.5 Gbps)

**Compressed video**: `bitrate_bps` (from codec profile/level or measured)
- Example: H.264 1080p30 high profile ~ 8,000,000 bps (8 Mbps)

**Uncompressed audio**: `sample_rate * channels * bit_depth` bits/sec
- Example: 48000x2x16 = 1,536,000 bps (1.5 Mbps)
- Example: 96000x8x24 = 18,432,000 bps (18.4 Mbps)

**Compressed audio**: `bitrate_bps`
- Example: Opus stereo ~ 128,000 bps (128 Kbps)

**HID**: `report_rate_hz * report_size_bytes * 8` bits/sec
- Example: keyboard at 1000 Hz x 8 bytes = 64,000 bps (64 Kbps)
- Example: mouse at 1000 Hz x 6 bytes = 48,000 bps (48 Kbps)

HID bandwidth is negligible compared to audio and video. HID MUST NOT be
degraded to conserve bandwidth -- it SHOULD never be the bottleneck.

**Screen (raw frames)**: `width * height * color_depth * framerate` bits/sec
- Example: Stream Deck XL (96x96 per key x 32 keys as one 480x384 frame) x 24 x 15 fps
  = 66,355,200 bps (~66 Mbps raw, ~2 Mbps JPEG)
- Example: Corsair iCUE 480x480 x 24 x 30 fps = 165,888,000 bps (~166 Mbps raw, ~5 Mbps JPEG)
- Example: e-ink 400x300 x 1bpp x 0.2 fps = 24,000 bps (negligible)

**Screen (widget definitions)**: Negligible -- JSON payloads, typically <1 KB per
update, updates only on state change. Native-rendering devices (tier 2) receive
definitions, not frames.

**RGB**: `led_count * color_depth * framerate` bits/sec
- Example: 300-LED WLED strip x 24 x 30 fps = 216,000 bps (~216 Kbps)
- Example: 104-key RGB keyboard x 24 x 30 fps = 74,880 bps (~75 Kbps)
- Example: Full room (1500 LEDs) x 24 x 60 fps = 2,160,000 bps (~2.2 Mbps)
- With protocol overhead (DDP/E1.31/ArtNet): typically 1.5-2x raw

**Control surface input**: `report_rate * report_size * 8` bits/sec
- Example: MIDI at 31.25 kbaud = 31,250 bps (protocol maximum)
- Example: Stream Deck buttons at 100 Hz x 2 bytes = 1,600 bps
- Example: Gamepad at 250 Hz x 12 bytes = 24,000 bps

**Control surface feedback**: Varies widely by device
- Example: Stream Deck key images (15 keys x JPEG ~ 3 KB each) on state change
  = bursty, ~45 KB per update, rare
- Example: X-Touch scribble strips (8 x 7 chars x 2 lines) = <100 bytes per update
- Example: Motor fader position (8 faders x 2 bytes x 50 Hz) = 6,400 bps

Screen, RGB, and control surface bandwidth is small compared to video and
audio. However, the rendering cost on the controller MAY be significant --
implementors SHOULD account for device capacity and endpoint-specific resource
usage when planning deployments.
