#!/usr/bin/env python3
# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""Verify one live browser window on native scene and Setup video receivers."""

import argparse
import ctypes
import io
import json
import os
import subprocess
import tempfile
import time
from pathlib import Path
from urllib.parse import quote

import httpx
from PIL import Image
from playwright.sync_api import sync_playwright

CONTROLLER = "http://127.0.0.1:7380"
NODE = "http://127.0.0.1:7382"
NODE_ID = "c4-window._ozma._udp.local."
SIZE = (640, 480)


def check(response):
    if not response.is_success:
        raise RuntimeError(
            f"{response.request.method} {response.request.url}: {response.status_code} {response.text}"
        )
    return response.json()


def until(probe, description):
    deadline = time.monotonic() + 12
    while time.monotonic() < deadline:
        value = probe()
        if value is not None:
            return value
        time.sleep(0.05)
    raise AssertionError(f"timed out waiting for {description}")


def wheel_on_target():
    """Apply local input on the dedicated Xvfb display, not a remote grant."""
    if not os.environ.get("DISPLAY", "").startswith(":"):
        raise RuntimeError("set DISPLAY to the dedicated local Xvfb display")
    x11 = ctypes.CDLL("libX11.so.6")
    xtst = ctypes.CDLL("libXtst.so.6")
    x11.XOpenDisplay.argtypes = [ctypes.c_char_p]
    x11.XOpenDisplay.restype = ctypes.c_void_p
    x11.XCloseDisplay.argtypes = [ctypes.c_void_p]
    xtst.XTestFakeMotionEvent.argtypes = [
        ctypes.c_void_p,
        ctypes.c_int,
        ctypes.c_int,
        ctypes.c_int,
        ctypes.c_ulong,
    ]
    xtst.XTestFakeButtonEvent.argtypes = [
        ctypes.c_void_p,
        ctypes.c_uint,
        ctypes.c_int,
        ctypes.c_ulong,
    ]
    display = x11.XOpenDisplay(None)
    if not display:
        raise RuntimeError("cannot open the publisher's X11 display")
    try:
        xtst.XTestFakeMotionEvent(display, 0, 310, 360, 0)
        xtst.XTestFakeButtonEvent(display, 5, 1, 0)
        xtst.XTestFakeButtonEvent(display, 5, 0, 0)
    finally:
        x11.XCloseDisplay(display)


def picture_state(image):
    """Locate the teal still's top edge and moving cyan dot in decoded pixels."""
    if image.size != SIZE:
        return None
    rgb = image.convert("RGB")
    pixels = rgb.load()
    still = [y for y in range(280) if is_teal(pixels[75, y])]
    dot = [
        380 + index % 236
        for index, pixel in enumerate(rgb.crop((380, 60, 616, 111)).getdata())
        if is_cyan(pixel)
    ]
    dot.sort()
    return (still[0], dot[len(dot) // 2]) if still and dot else None


def is_teal(pixel):
    red, green, blue = pixel
    return red < 55 and 65 < green < 125 and 85 < blue < 145


def is_cyan(pixel):
    red, green, blue = pixel
    return red < 105 and green > 145 and blue > 190


def native_picture(output, process):
    if process.poll() is not None:
        raise RuntimeError(
            f"scene client exited with {process.returncode}; see native.log"
        )
    length = 16 + SIZE[0] * SIZE[1] * 4
    with output.open("rb") as frames:
        count = os.fstat(frames.fileno()).st_size // length
        if not count:
            return None
        frames.seek((count - 1) * length)
        header = frames.read(16)
        assert (
            header[:4] == b"OZFR" and int.from_bytes(header[12:], "big") == SIZE[0] * 4
        )
        assert tuple(int.from_bytes(header[i : i + 4], "big") for i in (4, 8)) == SIZE
        return Image.frombytes("RGBA", SIZE, frames.read(length - 16))


def start(client, base, session, consent=False):
    if consent:
        client.post(
            f"{NODE}/api/v1/local/consent/{session}/approve", headers={"Origin": NODE}
        ).raise_for_status()
    result = check(client.post(f"{base}/{session}/start", json={}))
    assert result["session"]["permissions"] == ["view"]
    return result


def run(args, client, viewer, scratch):
    instance = json.loads(args.instance.read_text())
    window = {"instance": instance, "window_id": "main"}
    frame_api = f"{CONTROLLER}/api/v1/apps/{instance['app_id']}/remote-display-ir"
    selectors = {
        "host_scope": instance["host"]["scope"],
        "host_resource_id": instance["host"]["resource_id"],
        "instance_id": instance["instance_id"],
    }
    node_setup = check(client.get(f"{NODE}/api/v1/sessions/setup"))
    assert node_setup["browser"] and node_setup["target"]["resource_id"] == NODE_ID
    capture = node_setup["capture_id"]
    direct = f"{NODE}/api/v1/sessions"
    proxy = f"{CONTROLLER}/api/v1/nodes/{quote(NODE_ID, safe='')}"
    sessions = []
    bindings = []

    def bind(receiver):
        binding = {
            "window": window,
            "binding_id": receiver,
            "display_id": receiver,
            "receiver": {"scope": "c4-loopback", "resource_id": receiver},
        }
        assert check(client.put(frame_api + "/bindings", json=binding)) == binding
        bindings.append(binding)
        return binding

    def registry(binding):
        document = check(
            client.get(
                frame_api, params={**selectors, "binding_id": binding["binding_id"]}
            )
        )
        node = next(
            node for node in document["graph"]["nodes"] if node["kind"] == "window"
        )
        assert node["window"] == window and node["presentation_binding"] == binding
        return node["id"], {
            node["id"]: int(node["value"]) for node in document["nodes"]
        }

    process = None
    try:
        initial = check(
            client.post(
                direct,
                json={
                    "client_id": "c4-native-view",
                    "principal": "c4-loopback",
                    "ttl_seconds": 120,
                    "tracks": [
                        {"track_id": "video0", "kind": "capture", "source_id": capture}
                    ],
                    "quality": {"max_fps": 30, "max_bitrate_kbps": 2000},
                },
            )
        )["session"]
        sessions.append((direct, initial["id"]))
        offer = start(
            client, direct, initial["id"], initial["state"] == "pending_consent"
        )["offer"]
        offer_file = scratch / "native-offer.json"
        offer_file.write_text(json.dumps(offer))
        raw = scratch / "native.rgba"
        with raw.open("wb") as out, (args.output / "native.log").open("wb") as err:
            first_start = time.monotonic()
            process = subprocess.Popen(
                [
                    str(args.scene_client),
                    "--offer",
                    str(offer_file),
                    "--node",
                    NODE,
                    "--scene",
                ],
                stdout=out,
                stderr=err,
            )
            original = bind("native-scene")

            def native_at(y):
                image = native_picture(raw, process)
                state = picture_state(image) if image else None
                # The overlay is copied from the PNG (#155e75) after decode;
                # require its exact flat color as well as the decoded motion.
                return (
                    image
                    if state
                    and state[0] == y
                    and image.getpixel((75, y + 8))[:3] == (21, 94, 117)
                    else None
                )

            try:
                first = until(lambda: native_at(144), "initial native scene picture")
            except AssertionError:
                last = native_picture(raw, process)
                if last is not None:
                    last.save(args.output / "native-unmatched.png")
                raise
            first_ms = round((time.monotonic() - first_start) * 1000)
            first.save(args.output / "native-before.png")
            window_id, before = registry(original)
            assert before["scroll"] == 0 and before["placement"] == 144, before
            wheel_on_target()

            def scrolled():
                _, state = registry(original)
                # Chromium scrolls smoothly; wait for the same placement in
                # two host reports with different animation frame counters.
                if 0 < state["scroll"] < 144:
                    if (
                        previous
                        and state["scene_revision"] == previous[-1]["scene_revision"]
                        and state["video_frame"] != previous[-1]["video_frame"]
                    ):
                        return state
                    previous[:] = [state]
                return None

            previous = []
            state = until(scrolled, "publisher-observed local scroll")
            y = state["placement"]
            assert (
                state["scene_revision"] > before["scene_revision"]
                and y == 144 - state["scroll"]
            ), state
            try:
                native_scrolled = until(
                    lambda: native_at(y), f"native scene at {state}"
                )
            except AssertionError:
                last = native_picture(raw, process)
                if last is not None:
                    last.save(args.output / "native-unmatched.png")
                raise
            native_scrolled.save(args.output / "native-scrolled.png")

            choices = {
                "source": "controller",
                "control": False,
                "audio": False,
                "microphone": False,
                "clipboard": False,
                "quality": {"max_fps": 30, "max_bitrate_kbps": 2000},
                "ttl_seconds": 120,
            }
            preview = check(client.post(proxy + "/setup-plans", json=choices))["plan"]
            (alternative,) = preview["alternatives"]
            assert alternative["route_id"] == f"webtransport:{capture}"
            accept_url = f"{proxy}/setup-plans/{preview['plan_id']}/accept"
            selection = {"alternative_id": alternative["id"]}
            overlap_admission = client.post(accept_url, json=selection)
            replacement = check(overlap_admission)["session"]
            assert replacement["state"] == "pending_consent"
            assert "offer" not in overlap_admission.json()
            sessions.append((proxy + "/sessions", replacement["id"]))
            retry = check(client.post(accept_url, json=selection))
            assert retry["session"]["id"] == replacement["id"]
            another_plan = check(client.post(proxy + "/setup-plans", json=choices))[
                "plan"
            ]
            overflow = client.post(
                f"{proxy}/setup-plans/{another_plan['plan_id']}/accept",
                json={"alternative_id": another_plan["alternatives"][0]["id"]},
            )
            assert overflow.status_code == 409, overflow.text
            assert (
                overflow.json()["error"]["message"]
                == "The target has no free session capacity"
            )
            started = start(
                client, proxy + "/sessions", replacement["id"], consent=True
            )
            second = bind("browser-video")
            second_start = time.monotonic()
            viewer.evaluate(
                """async ({offer, cert}) => {
                const {default: init, OzmaClient} = await import('/pkg/ozma_web.js');
                await init();
                window.client = await OzmaClient.connect(document.querySelector('canvas'), JSON.stringify(offer), cert);
            }""",
                {"offer": started["offer"], "cert": started["browser_certificate"]},
            )

            def browser_at(position, moving_from=None):
                with Image.open(
                    io.BytesIO(viewer.locator("canvas").screenshot(timeout=3000))
                ) as screenshot:
                    image = screenshot.copy()
                seen = picture_state(image)
                return (
                    image
                    if seen and abs(seen[0] - position) <= 3 and seen[1] != moving_from
                    else None
                )

            browser = until(
                lambda: browser_at(y),
                "replacement canvas at the published scroll position",
            )
            second_ms = round((time.monotonic() - second_start) * 1000)
            browser.save(args.output / "browser-rebound.png")
            rebound_id, rebound = registry(second)
            assert rebound_id == window_id and rebound["scroll"] == state["scroll"]
            assert (
                rebound["scene_revision"] == state["scene_revision"]
                and rebound["video_frame"] > state["video_frame"]
            )

            # Require the original to produce fresh composited frames after
            # the replacement has shown matching, usable pixels.
            frame_bytes = 16 + SIZE[0] * SIZE[1] * 4
            frame_count = raw.stat().st_size // frame_bytes

            def fresh_native_picture():
                if raw.stat().st_size // frame_bytes > frame_count:
                    return native_at(y)
                return None

            native_overlap = until(
                fresh_native_picture,
                "fresh native scene picture while replacement canvas is usable",
            )
            native_overlap.save(args.output / "native-overlap.png")
            assert registry(original)[0] == window_id
            process.terminate()
            process.wait(timeout=5)
            client.post(f"{direct}/{initial['id']}/stop", json={}).raise_for_status()
            sessions.remove((direct, initial["id"]))

            client.delete(
                frame_api + "/bindings",
                params={**selectors, "binding_id": original["binding_id"]},
            ).raise_for_status()
            bindings.remove(original)
            after = until(
                lambda: browser_at(y, picture_state(browser)[1]),
                "continuing motion after native detach",
            )
            after.save(args.output / "browser-after.png")
            assert registry(second)[0] == window_id
            print(
                json.dumps(
                    {
                        "window": window,
                        "capture": capture,
                        "presentations": [
                            {
                                "binding": original,
                                "session_id": initial["id"],
                                "representation": "scene",
                            },
                            {
                                "binding": second,
                                "session_id": replacement["id"],
                                "representation": "video",
                            },
                        ],
                        "before": before,
                        "rebound": rebound,
                        "overlap_admission": overlap_admission.status_code,
                        "overflow_admission": overflow.status_code,
                        "native_spawn_to_picture_ms": first_ms,
                        "browser_connect_to_picture_ms": second_ms,
                        "pixels": list(
                            map(
                                picture_state,
                                (
                                    first,
                                    native_scrolled,
                                    browser,
                                    native_overlap,
                                    after,
                                ),
                            )
                        ),
                    },
                    indent=2,
                )
            )
    finally:
        if process is not None and process.poll() is None:
            process.kill()
            process.wait()
        for base, session in sessions:
            client.post(f"{base}/{session}/stop", json={})
        for binding in bindings:
            client.delete(
                frame_api + "/bindings",
                params={**selectors, "binding_id": binding["binding_id"]},
            )


def live_control(args, client, viewer):
    shared = Path(os.environ["C4_LIVE_CONTROL_DIR"])
    offers = until(
        lambda: read_offers(shared / "offers.json"), "native and browser offers"
    )
    instance = json.loads(args.instance.read_text())
    window = {"instance": instance, "window_id": "main"}
    frame = f"{CONTROLLER}/api/v1/apps/{instance['app_id']}/remote-display-ir"
    selectors = {
        "host_scope": instance["host"]["scope"],
        "host_resource_id": instance["host"]["resource_id"],
        "instance_id": instance["instance_id"],
    }
    for receiver in ("native-scene", "browser-video"):
        binding = {
            "window": window,
            "binding_id": receiver,
            "display_id": receiver,
            "receiver": {"scope": "c4-loopback", "resource_id": receiver},
        }
        assert check(client.put(frame + "/bindings", json=binding)) == binding

    def registry(receiver):
        doc = check(client.get(frame, params={**selectors, "binding_id": receiver}))
        ref = next(node for node in doc["graph"]["nodes"] if node["kind"] == "window")
        assert ref["window"] == window
        return ref["id"], {node["id"]: node["value"] for node in doc["nodes"]}

    def native():
        path = shared / "native.rgba"
        request = shared / "native.snapshot"
        if path.exists():
            image = Image.frombytes("RGBA", SIZE, path.read_bytes())
            request.unlink()
            path.unlink()
            return image
        if not request.exists():
            request.touch()
        return None

    def canvas():
        with Image.open(
            io.BytesIO(viewer.locator("canvas").screenshot(timeout=3000))
        ) as image:
            return image.copy()

    def marker(image, held):
        if image is None or not picture_state(image):
            return None
        r, g, _ = image.getpixel((40, 460))[:3]
        return image if (g > 160 and r < 75 if held else r > 100 and g < 75) else None

    def target_counts(down, up):
        _, values = registry("browser-video")
        return values if (values["key_down"], values["key_up"]) == (down, up) else None

    viewer.evaluate(
        """async ({replacement, browser_certificate}) => {
        const {default: init, OzmaClient} = await import('/pkg/ozma_web.js');
        await init();
        window.client = await OzmaClient.connect(document.querySelector('canvas'), JSON.stringify(replacement), browser_certificate);
        window.errors = [];
        client.set_listener(event => { if (event.type === 'error') errors.push(event.detail); });
    }""",
        offers,
    )
    # Read canvas pixels directly and record screenshots after the measurement.
    # Search the motion dot's vertical range: H.264 can shift the cyan pixels
    # off its center scanline even when the dot is already visible.
    browser_start_ms = viewer.evaluate(
        """started => new Promise((resolve, reject) => {
            const canvas = document.querySelector('canvas');
            const ctx = canvas.getContext('2d');
            const elapsed = () => performance.timeOrigin + performance.now() - started;
            let nextFrame;
            let firstDraw, firstNeutral, firstStill, firstMotion;
            function expire() {
                cancelAnimationFrame(nextFrame);
                const observed = JSON.stringify({
                    firstDraw, firstNeutral, firstStill, firstMotion, stats: client.stats(),
                });
                reject(new Error(`No usable browser canvas within 5 seconds of session start: ${observed}`));
            }
            const timeout = setTimeout(expire, Math.max(0, 5000 - elapsed()));
            function observe() {
                if (elapsed() >= 5000) {
                    clearTimeout(timeout);
                    expire();
                    return;
                }
                if (firstDraw === undefined && client.stats().videoFrames > 0) firstDraw = elapsed();
                const [r, g] = ctx.getImageData(40, 460, 1, 1).data;
                if (canvas.width === 640 && canvas.height === 480 && r > 100 && g < 75) {
                    firstNeutral ??= elapsed();
                    const still = ctx.getImageData(75, 0, 1, 280).data;
                    const motion = ctx.getImageData(380, 60, 236, 51).data;
                    const teal = still.some((red, i) => i % 4 === 0 && red < 55 &&
                        still[i + 1] > 65 && still[i + 1] < 125 && still[i + 2] > 85 && still[i + 2] < 145);
                    const cyan = motion.some((red, i) => i % 4 === 0 && red < 105 &&
                        motion[i + 1] > 145 && motion[i + 2] > 190);
                    if (teal) firstStill ??= elapsed();
                    if (cyan) firstMotion ??= elapsed();
                    if (teal && cyan) {
                        clearTimeout(timeout);
                        resolve(elapsed());
                        return;
                    }
                }
                nextFrame = requestAnimationFrame(observe);
            }
            observe();
        })""",
        offers["browser_started_ms"],
    )
    assert browser_start_ms < 5000, browser_start_ms
    first_browser = until(lambda: marker(canvas(), False), "initial browser canvas evidence")
    original = until(lambda: marker(native(), False), "native composited workload")
    assert original.getpixel((75, 152))[:3] == (21, 94, 117)
    # Observe a fresh native frame after the first usable replacement canvas.
    until(
        lambda: (
            image
            if (image := marker(native(), False))
            and picture_state(image)[1] != picture_state(original)[1]
            else None
        ),
        "rendered overlap",
    )
    first_browser.save(args.output / "browser-ready.png")
    assert registry("native-scene")[0] == registry("browser-video")[0]

    viewer.evaluate("client.send_key(4, true, 0)")
    until(
        lambda: viewer.evaluate(
            "errors.find(error => error.includes('does not own target input'))"
        ),
        "pre-transfer browser rejection",
    )
    assert target_counts(0, 0)
    (shared / "overlap").touch()
    until(lambda: marker(canvas(), True), "source-held key on browser canvas")
    until(lambda: target_counts(1, 0), "source keydown in publisher")
    (shared / "source_held").touch()
    until(
        lambda: (shared / "stale_rejected").exists() or None, "stale source rejection"
    )
    until(lambda: marker(canvas(), False), "released source key on browser canvas")
    until(lambda: target_counts(1, 1), "source key release in publisher")
    # Observe native and browser samples around the same target release to
    # establish software overlap at cutover, not only while preparing it.
    until(lambda: marker(native(), False), "native scene after focus transfer")

    def input_to_canvas(down):
        # Use one browser clock around the send call and the first matching
        # canvas pixels. Keep screenshot and publisher polling out of timing.
        return viewer.evaluate(
            """down => new Promise((resolve, reject) => {
                const ctx = document.querySelector('canvas').getContext('2d');
                const sent = performance.now();
                client.send_key(4, down, 0);
                function observe() {
                    const elapsed = performance.now() - sent;
                    if (elapsed >= 5000) {
                        reject(new Error('No corresponding change on the browser canvas'));
                        return;
                    }
                    const [r, g] = ctx.getImageData(40, 460, 1, 1).data;
                    if (down ? g > 160 && r < 75 : r > 100 && g < 75) {
                        resolve(performance.now() - sent);
                    } else {
                        // The canvas can change between display refreshes.
                        setTimeout(observe, 4);
                    }
                }
                observe();
            })""",
            down,
        )

    down_ms = round(input_to_canvas(True), 1)
    changed = until(
        lambda: marker(canvas(), True), "replacement keydown on browser canvas"
    )
    changed.save(args.output / "browser-key-down.png")
    until(lambda: target_counts(2, 1), "replacement keydown in publisher")
    up_ms = round(input_to_canvas(False), 1)
    neutral = until(
        lambda: marker(canvas(), False), "replacement keyup on browser canvas"
    )
    neutral.save(args.output / "browser-key-up.png")
    end = until(lambda: target_counts(2, 2), "replacement keyup in publisher")
    assert registry("native-scene")[0] == registry("browser-video")[0]
    (shared / "browser_verified").touch()
    returning = until(lambda: read_offers(shared / "reverse.json"), "native return offer")
    def return_picture_ready():
        picture = marker(native(), False)
        if picture is not None and picture.getpixel((75, 152))[:3] == (21, 94, 117):
            return picture
        return None

    until(return_picture_ready, "initial composited native return picture")
    native_start_ms = time.time_ns() / 1e6 - returning["native_started_ms"]
    binding = {
        "window": window,
        "binding_id": "native-return",
        "display_id": "native-return",
        "receiver": {"scope": "c4-loopback", "resource_id": "native-return"},
    }
    assert check(client.put(frame + "/bindings", json=binding)) == binding
    assert registry("native-return")[0] == registry("browser-video")[0]
    viewer.evaluate("client.send_key(4, true, 0)")
    until(lambda: marker(canvas(), True), "browser owner target keydown")
    until(lambda: marker(native(), True), "native replacement target keydown")
    until(lambda: target_counts(3, 2), "browser owner keydown in publisher")
    (shared / "reverse_ready").touch()
    until(lambda: (shared / "reverse_transferred").exists() or None, "reverse focus transfer")
    until(lambda: marker(native(), False), "native replacement release")
    until(lambda: marker(canvas(), False), "browser source release")
    until(lambda: target_counts(3, 3), "browser owner release in publisher")
    viewer.evaluate("errors.length = 0; client.send_key(4, true, 0)")
    until(
        lambda: viewer.evaluate("errors.find(error => error.includes('does not own target input'))"),
        "superseded browser input rejection",
    )
    assert target_counts(3, 3)
    (shared / "reverse_stale_rejected").touch()
    reverse_ms = {}
    for phase, counts in [("reverse_down", (4, 3)), ("reverse_up", (4, 4))]:
        result = shared / f"{phase}.ms"
        until(lambda: result.exists() or None, f"{phase} composited marker")
        reverse_ms[phase] = round(float(result.read_text()), 1)
        end = until(lambda: target_counts(*counts), f"{phase} in publisher")
        (shared / phase).touch()
    print(
        json.dumps(
            {
                "window": window,
                "source_session": offers["source_session"],
                "replacement_session": offers["replacement"]["session_id"],
                "observed_target": end,
                "rendered_overlap_gap_ms": 0,
                "keydown_request_to_observed_canvas_ms": down_ms,
                "keyup_request_to_observed_canvas_ms": up_ms,
                "browser_start_to_observed_canvas_ms": round(browser_start_ms, 1),
                "native_return_start_to_observed_composite_ms": round(native_start_ms, 1),
                "reverse_observed_overlap_gap_ms": 0,
                "return_session": returning["session"],
                "reverse_input_to_composite_ms": reverse_ms,
                "initial_native_start_to_composite_ms": round(float((shared / "native-startup.ms").read_text()), 1),
            },
            indent=2,
        )
    )


def read_offers(path):
    try:
        return json.loads(path.read_text())
    except (FileNotFoundError, json.JSONDecodeError):
        return None


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--instance", type=Path, required=True)
    parser.add_argument("--scene-client", type=Path)
    parser.add_argument("--live-control", action="store_true")
    parser.add_argument(
        "--web-client", type=Path, required=True, help="built web/pkg directory"
    )
    parser.add_argument("--output", type=Path, required=True)
    args = parser.parse_args()
    if not args.live_control and args.scene_client is None:
        parser.error("--scene-client is required for the Setup picture fixture")
    args.output.mkdir(parents=True, exist_ok=True)
    token = os.environ["OZMA_API_TOKEN"]
    with (
        httpx.Client(timeout=8, headers={"Authorization": f"Bearer {token}"}) as client,
        sync_playwright() as playwright,
        tempfile.TemporaryDirectory(dir=args.output) as scratch,
    ):
        chromium = os.environ.get("C4_CHROMIUM")
        browser = playwright.chromium.launch(
            headless=True,
            executable_path=chromium,
            args=["--disable-gpu"] if os.environ.get("C4_STAGE_TRACE") else [],
        )
        page = browser.new_page(viewport={"width": 640, "height": 480})
        origin = "http://127.0.0.1:8080"
        if chromium:
            page.context.grant_permissions(["local-network-access"], origin=origin)
        page.route(
            f"{origin}/viewer",
            lambda route: route.fulfill(
                content_type="text/html",
                body='<body style="margin:0"><canvas width="640" height="480"></canvas>',
            ),
        )
        pkg = {
            name: args.web_client / name for name in ("ozma_web.js", "ozma_web_bg.wasm")
        }
        page.route(
            f"{origin}/pkg/*",
            lambda route: route.fulfill(path=pkg[route.request.url.rsplit("/", 1)[1]]),
        )
        page.goto(f"{origin}/viewer")
        if args.live_control:
            live_control(args, client, page)
        else:
            run(args, client, page, Path(scratch))


if __name__ == "__main__":
    main()
