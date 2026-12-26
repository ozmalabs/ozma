#!/usr/bin/env python3
# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""Publish live browser-scene observations as host-owned Remote Display IR."""

import argparse
import json
import os
import signal
import sys
from urllib.parse import urlsplit
from urllib.request import HTTPRedirectHandler, Request, build_opener

from playwright.sync_api import sync_playwright


_OBSERVE = """() => {
    const {commit, videoFrame} = window.ozmaAppObservation;
    return {
        scroll: document.querySelector('#stage').scrollTop,
        placement: commit.images[0].y,
        scene_revision: commit.revision,
        video_frame: videoFrame,
        ...(window.ozmaAppObservation.focusProbe ? {
            key_down: window.ozmaAppObservation.keyDown,
            key_up: window.ozmaAppObservation.keyUp,
        } : {}),
    };
}"""


class _NoRedirect(HTTPRedirectHandler):
    def redirect_request(self, req, fp, code, msg, headers, newurl):
        return None


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--controller", required=True, help="controller HTTP(S) base URL")
    parser.add_argument("--page", required=True, help="live browser-scene page URL")
    parser.add_argument("--headless", action="store_true")
    parser.add_argument(
        "--kiosk", action="store_true", help="fill a dedicated display for the live capture fixture",
    )
    args = parser.parse_args()
    if args.kiosk and args.headless:
        parser.error("--kiosk requires a visible browser window")
    token = os.environ.pop("OZMA_APP_HOST_TOKEN", None)
    if not token:
        parser.error("set OZMA_APP_HOST_TOKEN to the configured publisher credential")
    target = urlsplit(args.controller)
    if not target.hostname or target.query or target.fragment or target.username is not None or (
        target.scheme != "https" and not (
            target.scheme == "http" and target.hostname in {"127.0.0.1", "::1", "localhost"}
        )
    ):
        parser.error("use HTTPS or loopback HTTP for the controller URL")

    endpoint = args.controller.rstrip("/") + "/api/v1/app-host/instances"
    opener = build_opener(_NoRedirect())
    stopping = False

    def stop(_signal, _frame):
        nonlocal stopping
        stopping = True

    signal.signal(signal.SIGINT, stop)
    signal.signal(signal.SIGTERM, stop)

    def send(method, url, payload=None):
        body = json.dumps(payload).encode() if payload is not None else None
        request = Request(url, data=body, method=method, headers={
            "Authorization": f"Bearer {token}", "Content-Type": "application/json",
        })
        with opener.open(request, timeout=5) as response:
            return json.load(response) if response.status != 204 else None

    with sync_playwright() as playwright:
        browser = playwright.chromium.launch(
            headless=args.headless, executable_path=os.environ.get("C4_CHROMIUM"),
            args=["--disable-gpu", "--ozone-platform=x11"] if args.kiosk else [],
        )
        context = browser.new_context(no_viewport=args.kiosk)
        page = context.new_page()
        page.add_init_script("""window.ozmaAppObservation = {};
        window.addEventListener('ozma-scene', ({detail}) => {
            if (detail.type === 'scene_commit') window.ozmaAppObservation.commit = detail.commit;
            if (detail.type === 'video_frame') window.ozmaAppObservation.videoFrame = detail.frame;
        });""")
        page.goto(args.page)
        if args.kiosk:
            # Playwright opens the context after Chromium's startup window.
            # Request fullscreen on the actual window that will be captured.
            devtools = context.new_cdp_session(page)
            window = devtools.send("Browser.getWindowForTarget")
            devtools.send("Browser.setWindowBounds", {
                "windowId": window["windowId"], "bounds": {"windowState": "fullscreen"},
            })
            page.wait_for_function(
                "innerWidth === screen.width && innerHeight === screen.height", timeout=5000,
            )
        page.locator("#start").click()
        print("Publisher started; waiting for a scene commit and video frame", file=sys.stderr, flush=True)
        page.wait_for_function("window.ozmaAppObservation.commit && window.ozmaAppObservation.videoFrame")
        if args.kiosk:
            print("Publisher scene ready; waiting for X11 focus", file=sys.stderr, flush=True)
            page.bring_to_front()
            page.wait_for_function("document.hasFocus()", timeout=5000)
        instance_url = None
        previous = None
        revision = 0
        try:
            while not stopping and not page.is_closed():
                observed = page.evaluate(_OBSERVE)
                if observed != previous:
                    revision += 1
                    payload = {"revision": revision, "nodes": [
                        {"id": name, "label": name.replace("_", " "), "value": value}
                        for name, value in observed.items()
                    ]}
                    if instance_url is None:
                        print("Registering publisher instance", file=sys.stderr, flush=True)
                        instance = send("POST", endpoint, payload)
                        instance_url = f"{endpoint}/{instance['instance_id']}"
                        print(json.dumps(instance), flush=True)
                    else:
                        send("PUT", instance_url, payload)
                    previous = observed
                page.wait_for_timeout(250)
        finally:
            if instance_url is not None:
                send("DELETE", instance_url)


if __name__ == "__main__":
    main()
