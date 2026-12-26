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
default. Only encode after composition. The SDR reference path hard-clips
highlights; it is not a production film tone mapper. Dolby Vision, HDR10+
metadata and HLG require separate qualified paths. No live 10-bit compositor
or hardware HDR signalling is implied by the offline output. Browser display
selection is separate from these explicit decoded-layer capabilities.

## Local SDR playback

```sh
python3 -m controller.picture_policy movie.mp4 --cache-dir /tmp/opencode/picture-cache \
  --preference adaptive --kind movie --lux 5 > /tmp/opencode/picture.json
ozma-appliance-native/target/debug/ozma-appliance-native --media movie.mp4 --picture /tmp/opencode/picture.json
```

Pass `--picture` only for a receiver-owned `sdr_gain` plan. Other routes use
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
