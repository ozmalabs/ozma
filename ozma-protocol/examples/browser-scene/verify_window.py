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
    pixels = image.convert("RGB").load()
    still = [y for y in range(280) if is_teal(pixels[75, y])]
    dot = [x for x in range(380, 616) if is_cyan(pixels[x, 83])]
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
            another_plan = check(client.post(proxy + "/setup-plans", json=choices))["plan"]
            overflow = client.post(
                f"{proxy}/setup-plans/{another_plan['plan_id']}/accept",
                json={"alternative_id": another_plan["alternatives"][0]["id"]},
            )
            assert overflow.status_code == 409, overflow.text
            assert overflow.json()["error"]["message"] == "The target has no free session capacity"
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
                                (first, native_scrolled, browser, native_overlap, after),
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


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--instance", type=Path, required=True)
    parser.add_argument("--scene-client", type=Path, required=True)
    parser.add_argument(
        "--web-client", type=Path, required=True, help="built web/pkg directory"
    )
    parser.add_argument("--output", type=Path, required=True)
    args = parser.parse_args()
    args.output.mkdir(parents=True, exist_ok=True)
    token = os.environ["OZMA_API_TOKEN"]
    with (
        httpx.Client(timeout=8, headers={"Authorization": f"Bearer {token}"}) as client,
        sync_playwright() as playwright,
        tempfile.TemporaryDirectory(dir=args.output) as scratch,
    ):
        browser = playwright.chromium.launch(headless=True)
        page = browser.new_page(viewport={"width": 640, "height": 480})
        origin = "http://127.0.0.1:8080"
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
        run(args, client, page, Path(scratch))


if __name__ == "__main__":
    main()
