# Picture policy and mixed dynamic range

An HDR photograph can share a page with SDR controls. A video may have SDR
captions or an HDR picture-in-picture layer. Each layer carries its own colour
interpretation. Only the final output path chooses the signal sent to the panel.

![Picture policy overview](picture-policy.drawio.png)

[Editable DAG](picture-policy.drawio) · [Executable dependency list](../controller/picture_policy.py)

## Execution and limits

| Stage | Implementation | Verification |
|---|---|---|
| Content | `picture_analysis.describe` normalizes Jellyfin, Kodi and ffprobe evidence. `analyse` caches bounded local samples. | Metadata conflicts, synthetic scene cuts, motion, bars and cache invalidation. |
| Display | `picture_display.display_output` requires BT.2020, PQ, 10+ bits and HDR signalling for PQ output. | Missing evidence falls back to SDR. The current VIDAA window is 8-bit ARGB. |
| Viewing → intent | Explicit preference, content type and optional lux from a trusted caller. Default `reference`. | Adaptive movies use night below 15 lux and high visibility from 250 lux. These thresholds are policy defaults, not measurements of a room. |
| Output | One owner: passthrough, receiver gain, or linear-light composition. | Unknown transfer and previously mapped content receive no additional gain. Unverified HDR routes require qualification. |
| Settings | Trusted profile matched by device, firmware, source, dynamic range and mode. Only individually verified values survive. | Fake display tested for authorization, rollback, readback, cancellation and manual override. No live TV writer. |
| Timeline | Short sampled intervals use bounded gain on explicitly selected SDR night playback. | The real CLI under Xvfb changed a white test frame from RGB 255/253/255 to 204/202/204. |
| Plan | Kodi movie/episode playback includes `item.evidence.playback.picture` after exact item readback. | Router, API and synthetic adapter tests. Kodi and granted URLs never receive local file or shader instructions. |

The plan is advisory unless the host supplies a qualified adapter. Build a
`PictureSession(adapter, grant)` and inject it into `MediaRouter` with
`picture_context(item)` returning `display`, `preference` and `lux`. Use a
single router per playback target and call `await router.close_picture()` on
shutdown. The router releases the session on replacement, confirmed stop,
loss of readback or media identity change (poll interval two seconds).
An adapter must enforce its device ranges and bounded timeouts. Restore is
best effort, in memory, and skips a changed context or manually edited value.
Factory configuration alone cannot qualify a control. The Hisense's live
settings reader is unresolved, so its factory values are never used to write.

## Website and browser Display

Serve `web/display/` as static files, e.g. `python3 -m http.server 8787 --bind
127.0.0.1 --directory web/display`, and open `/hdr-demo.html`. Use
`mountHdrImage` from [hdr-image.js](../web/display/hdr-image.js) in any
website, or include this in a Display definition:

```json
{"type":"image","src":"./fixtures/picture-sdr.png","hdrSrc":"./fixtures/picture-hdr.avif","alt":"Grayscale steps"}
```

The widget accepts simple filenames under `assets/` or `fixtures/`. Serve
AVIF as `image/avif`. The native `<picture>` element keeps the original
encoded image, allowing the browser to handle colour management, HDR headroom
and display changes. A single gain-map image can use `src` alone. No canvas
round-trip. The demo contains a 10-bit BT.2020/ST 2084 AVIF and an SDR PNG;
the steps represent 0, 0.1, 1, 5, 10, 25, 50, 100, 203, 400, 600 and 1000
nits before display mapping. Firefox decoded the AVIF and selected the PNG
on a virtual SDR display. Actual luminance requires a capable browser, OS,
display and measurement. Other websites must serve a suitable original or
use the component themselves. An SDR screen capture cannot recover highlights.

The browser comparison shows the SDR reference, the direct PQ AVIF and the
automatically selected image together. The direct row deliberately has no
fallback so a failed decode stays visible. The status line updates locally;
the page sends no diagnostic report. A negative media query can also mean
the browser lacks query support. Record the selected source separately from
the observer's comparison of the three brightest steps.

For a repeatable offline check with Playwright and Firefox installed, run
`python3 web/display/fixtures/check_hdr.py`. It intercepts all requests and
substitutes a viewport query in memory to exercise both selection branches,
display changes and corrupt AVIF fallback. This cannot verify physical HDR.

## Decoded layers

`controller.picture_display.composite(layers, display)` runs the offline
reference compositor. Use full-range straight-alpha RGB(A), 8-bit sRGB or
10-bit BT.2020 PQ. Blend in absolute linear light with 203-nit SDR white by
default. Only encode after composition. `composite` selects a smooth shoulder
for PQ on SDR. The lower-level `compose` retains its default `clip` for
compatibility. Dolby Vision, HDR10+
metadata and HLG require separate qualified paths. No live 10-bit compositor
or hardware HDR signalling is implied by the offline output. Browser display
selection is separate from these explicit decoded-layer capabilities.

### Highlight mapping and WebGL2

For visible PQ on SDR, the brightest linear sRGB channel sets a shared gain.
In diffuse-white units, the curve is identity through 0.5 then `1 - 0.25/x`.
This preserves RGB ratios before gamut clipping. With 203-nit white the SDR
codes for 203, 400, 600 and 1000 nits are 225, 240, 245 and 249. Opaque SDR
UI stays unchanged; a blended boundary with even a small HDR contribution
uses the shoulder. This is a simple global curve, without a mastering-specific
look or temporal adaptation. Never pass already mapped PQ for a second mapping.

`web/display/picture-gpu.js` exports `composePicturePlan(plan, layers)` for
v1 mixed PQ plans and `composePQ(layers, {sdr_white_nits, peak_nits})` for
direct tests. These one-shot wrappers read back rows of RGB10 codes.
For streams, retain one pipeline per fixed layout and plan:

```js
import {createPicturePipeline, schedulePictureFrames} from './picture-gpu.js';
const pipeline = createPicturePipeline(plan, layers, optionalSdrCanvas);
const stream = schedulePictureFrames(pipeline, ({gl, texture}, timestamp) => {
  // The RGBA16UI texture is valid on this context until disposal.
  // Consume it here; restore GL state after any custom drawing.
});
stream.submit(0, packedVideoFrame); // Uint16Array, straight RGBA, four codes per pixel
// On teardown: stream.stop();
```

Rows are top first. Keep submitted arrays immutable until the frame callback.
The scheduler retains only the newest pending update per layer. Unchanged
layers remain on the GPU. `render()` reuses the output texture; `readCodes()`
is an explicit diagnostic synchronization point. Optional preview requires a
fresh dedicated canvas and renders the SDR shoulder directly from the inputs
in a second pass. It does not present the PQ texture as HDR. Recreate the
pipeline and canvas on context loss or a change of format, dimensions,
offsets, opacity or calibration. CPU validation and uploads are still required
for changed layers. A synthetic 60-tick run coalesced 120 updates into 60
uploads plus the two initial layers, with zero readbacks before verification.
The limits are 16 layers, 8192 pixels per axis and 16,777,216 total pixels
counted at canvas size per layer. Use `python3 web/display/fixtures/check_gpu.py`
with Playwright Chromium installed. SwiftShader runs offline; five cases
matched the Python compositor exactly here. No physical GPU throughput,
browser HDR signalling or sustained frame rate was measured.

### WebCodecs video input

For decoded AV1 or another decoder producing the same signal, use a video
descriptor as layer zero and ordinary overlays above it. The caller must
qualify the source as plain HDR10 and provide a mixed PQ plan. WebCodecs
requires a secure context and browser support for the decoded pixel format.

```js
import {createPicturePipeline, scheduleVideoFrames} from './picture-gpu.js';
const pipeline = createPicturePipeline(plan, [
  {format: 'hdr10', video: 'I420P10', width: 1920, height: 1080},
  {format: 'sdr', pixels: [[[255, 255, 255]]]}
]);
const video = scheduleVideoFrames(pipeline, consumeTexture, reportError);
// At the presentation deadline determined by the player's media clock:
video.submit(frame); // transfers ownership, including on replacement or failure
// On seek or shutdown: video.stop(); recreate before resuming.
```

The callback receives the texture descriptor and media timestamp in
microseconds. The scheduler accepts frames already due, with one copy in
flight and one pending frame. It does not demux, pace a file or synchronize
audio. For manual scheduling `await pipeline.updateVideo(frame)` borrows the
frame; the caller closes it and calls `render()`.

Input must be even-sized, unrotated, square-pixel, limited-range BT.2020
non-constant luminance PQ. `copyTo` fills one reusable planar buffer. Three
R16UI uploads transfer 3 bytes per pixel instead of 8 for packed RGBA16.
This still copies through CPU memory. WebGL reconstructs chroma by nearest
neighbour and converts Y′CbCr to nonlinear RGB before PQ decoding. HLG, NV12,
P010 and ambiguous signals need separate paths. The fixture uses FFmpeg
with libaom to generate three 64×32 AV1 frames, then runs Chromium VideoDecoder,
the scheduler and shader offline. It verifies pixel codes, timestamps, frame
release, HLG rejection and a stable reference-white overlay.

### Local IVF files and media clock

`web/display/picture-playback.js` accepts a local `File` or `Blob`. Use an
AV01 IVF version 0 file with a keyframe first, one displayed frame per packet,
strictly increasing timestamps and the PQ format above. The caller supplies
the matching codec configuration. IVF contains no audio. For a separate
audio element aligned to video time zero, pass `clock: audioClock(audio)`;
the caller owns audio playback, pause and teardown. With no audio, use:

```js
import {openIvf, playIvf} from './picture-playback.js';
import {createPicturePipeline} from './picture-gpu.js';
const source = await openIvf(file);
const videoLayer = {format:'hdr10', video:'I420P10', width:source.width, height:source.height};
const pipeline = createPicturePipeline(plan, [videoLayer, overlay], previewCanvas);
const player = playIvf(source, pipeline, {codec:'av01.0.00M.10'});
player.clock.play(); // pause() freezes time; play() resumes
const counters = await player.done;
```

The player reads packet slices on demand and normalizes 64-bit timestamps
to integer microseconds. It limits decode lead, holds future frames and drops
obsolete frames at each animation tick. `maxLateUs` measures time at dequeue,
before GPU upload. `stop()` and end of stream dispose the pipeline. Recreate
for seeks. The test uses a 24-frame fixture, controlled timestamps and a
separate muted WAV clock with pause/resume. This does not cover MP4, Matroska,
interleaved audio, hardware decoding or physical lip sync.

## Profiles and calibration

`plan` returns advisory `recommendation` separately from `settings`. Film
preserves grain, animation preserves edges, sport prioritizes motion detail,
games prioritize latency, desktop requests pixel accuracy and dashboards
and music favour stable white. Film and sport only suggest advertised integer
cadence multiples within 100 ppm. No refresh change is issued. Bypass leaves
the mode unchanged. Only a separately qualified profile and a runtime grant
can change a display setting.

Example trusted display JSON for synthetic testing (no Hisense measurements):

```json
{
  "context":{"device":"fixture","firmware":"1","source":"HDMI1","mode":"film","dynamic_range":"hdr10"},
  "profile_catalog":{"version":1,"records":[{
    "context":{"device":"fixture","firmware":"1","source":"HDMI1","mode":"film","dynamic_range":"hdr10"},
    "measured_on":"2026-01-01","expires_on":"2027-01-01",
    "samples":[[0,0.01],[0.58,190],[1,820]],"white_code":0.58,
    "capabilities":{"native_ranges":["hdr10"],"refresh_hz":[24,60,119.88],
      "bits_per_channel":10,"bt2020":true,"pq_output":true,"hdr_signalling":true}
  }]}
}
```

Record normalized patch codes and meter readings in cd/m² in increasing
code order under identical viewing conditions. Include black, diffuse white
and peak. `resolve_display` rejects duplicate identities or invalid curves,
ignores expired or mismatched records and intersects advertised capabilities
with live restrictions. The measured endpoints guide composition; the
intermediate readings validate monotonicity. This does not fit a colour LUT,
write panel calibration or authorize any actuator. Keep the catalog outside
media metadata. Pixel ownership, previous mapping and compositor availability
are independent runtime facts.

## Moonfin observation

For offline replay feed a Jellyfin Sessions array or `{"snapshots":[... ]}`
to `python3 -m controller.picture_moonfin --device-id fixture --preference adaptive`.
Optionally pass `--display-json FILE` with trusted display evidence. For a
configured controller, create `MoonfinObserver(device_id, display, preference='adaptive')`
and call `await observer.observe(router)` once per requested sample. This uses
the router's existing Jellyfin GET client. Nothing polls on startup. Keep
the observer per device and feed complete responses in order. A failed read
raises without resetting the previous item. A missing or ambiguous session
ends the advisory. Only explicit DirectPlay uses source range evidence;
transcodes, remuxes and unknown paths keep genre but withhold signal details.
Events omit titles, device IDs, playback URLs, settings and raw server data.
The integration was exercised with synthetic snapshots and a mocked provider.

## Local SDR playback

```sh
python3 -m controller.picture_policy movie.mp4 --cache-dir /tmp/opencode/picture-cache \
  --preference adaptive --kind movie --lux 5 > /tmp/opencode/picture.json
ozma-appliance-native/target/debug/ozma-appliance-native --media movie.mp4 --picture /tmp/opencode/picture.json
```

Pass `--picture` only for a receiver-owned `sdr_gain` or `pq_to_sdr` plan.
For explicitly requested [native SDR preview](../ozma-appliance-native/MEDIA.md)
of plain HDR10, add `--sdr-preview` to the planner. Other routes use
the normal player or require a separate qualified HDR path. The receiver
checks file size, modification time and stream metadata. Only use trusted
local files and cache directories. Up to six 8-second windows at 3 fps
estimate code-value luma, motion and bars. Gaps use baseline gain. This is
an optional viewing preference; reference mode leaves creative intent alone.
The [native playback notes](../ozma-appliance-native/MEDIA.md) cover helper
requirements. No external audio, panel settings or user library are needed
for the synthetic tests.

```sh
PYTHONPATH=controller:. .venv/bin/python -m pytest -q controller/tests/test_picture*.py controller/tests/test_media_router.py tests/unit/controller/test_media_router_api.py
node --test web/display/*.test.mjs
```
