#!/usr/bin/env python3
"""Exercise Hls.js playback through packet impairment in an isolated netns.

Podman runs the HLS origin in its own rootless network namespace. Linux
``netem`` changes delay, jitter, packet loss, and egress rate on that
container's interface only; the host and unrelated containers are untouched.
The script selects the cached full Chromium binary rather than Playwright's
headless-shell binary on this qualification host.
"""

from __future__ import annotations

import argparse
import json
from datetime import datetime, timezone
from pathlib import Path
import re
import shutil
import subprocess
import tempfile
import time
import urllib.request
import uuid

from playwright.sync_api import sync_playwright


ROOT = Path(__file__).resolve().parents[1]
IMAGE = "docker.io/library/alpine:latest"
HLS_JS = ROOT / "controller/ui/node_modules/hls.js/dist/hls.min.js"


def run(args: list[str], *, timeout: int = 30, check: bool = True) -> str:
    result = subprocess.run(
        args, check=check, capture_output=True, text=True, timeout=timeout,
    )
    return result.stdout.strip()


def tc_counter(output: str, pattern: str) -> int:
    match = re.search(pattern, output)
    return int(match.group(1)) if match else 0


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--report", type=Path, help="optional mode-600 JSON report path")
    parser.add_argument("--loss-percent", type=float, default=1.0)
    parser.add_argument("--impairment-seconds", type=float, default=5.0)
    parser.add_argument("--seed", type=int, default=20261216)
    args = parser.parse_args()
    if not 0 <= args.loss_percent <= 100:
        parser.error("--loss-percent must be between 0 and 100")
    if not 1 <= args.impairment_seconds <= 30:
        parser.error("--impairment-seconds must be between 1 and 30")
    for binary in ("podman", "ffmpeg", "ffprobe"):
        if not shutil.which(binary):
            raise SystemExit(f"Required program is missing: {binary}")
    if not HLS_JS.is_file():
        raise SystemExit(f"Hls.js bundle is missing: {HLS_JS}")
    chromium_candidates = sorted(
        (Path.home() / ".cache" / "ms-playwright").glob("chromium-*/chrome-linux64/chrome"),
    )
    if not chromium_candidates:
        raise SystemExit("A cached Playwright Chromium executable is required")

    name = f"ozma-hls-netem-{uuid.uuid4().hex[:10]}"
    with tempfile.TemporaryDirectory(prefix="ozma-hls-netem-") as temporary:
        root = Path(temporary)
        web = root / "www"
        web.mkdir(mode=0o700)
        shutil.copyfile(HLS_JS, web / "hls.min.js")
        page_path = web / "index.html"
        page_path.write_text(
            """<!doctype html><meta charset=utf-8>
<video id=v muted playsinline></video>
<script src=/hls.min.js></script>""",
            encoding="utf-8",
        )
        run([
            "ffmpeg", "-hide_banner", "-loglevel", "error", "-y",
            "-f", "lavfi", "-i", "testsrc2=size=640x360:rate=24",
            "-f", "lavfi", "-i", "sine=frequency=440:sample_rate=48000",
            "-t", "24", "-c:v", "libx264", "-preset", "ultrafast",
            "-pix_fmt", "yuv420p", "-b:v", "280k", "-maxrate", "320k",
            "-bufsize", "640k", "-g", "48", "-keyint_min", "48",
            "-sc_threshold", "0", "-c:a", "aac", "-b:a", "48k",
            "-f", "hls", "-hls_time", "2", "-hls_list_size", "0",
            "-hls_segment_filename", str(web / "segment_%03d.ts"),
            str(web / "index.m3u8"),
        ])
        probe = json.loads(run([
            "ffprobe", "-v", "error", "-show_entries",
            "stream=codec_name,width,height", "-of", "json",
            str(web / "segment_000.ts"),
        ]))
        if not any(s.get("codec_name") == "h264" for s in probe.get("streams", [])):
            raise SystemExit("Generated HLS segment does not contain H.264 video")

        volume = f"{web}:/srv:ro,Z"
        run([
            "podman", "run", "--detach", "--name", name,
            "--network=pasta", "--cap-add=NET_ADMIN",
            "--publish", "127.0.0.1::8000", "--volume", volume,
            IMAGE, "sh", "-c",
            "apk add --no-cache iproute2 python3 >/dev/null && "
            "exec python3 -m http.server 8000 --bind 0.0.0.0 --directory /srv",
        ])
        try:
            port_line = run(["podman", "port", name, "8000/tcp"])
            port = int(port_line.rsplit(":", 1)[1])
            origin = f"http://127.0.0.1:{port}"
            deadline = time.monotonic() + 30
            while True:
                try:
                    with urllib.request.urlopen(origin + "/index.m3u8", timeout=2) as response:
                        if response.status != 200:
                            raise RuntimeError(f"HLS origin returned HTTP {response.status}")
                    break
                except Exception:
                    if time.monotonic() >= deadline:
                        raise RuntimeError("rootless Podman HLS origin did not become ready")
                    time.sleep(0.2)

            route = run(["podman", "exec", name, "ip", "-o", "route", "show", "default"])
            route_words = route.split()
            if "dev" not in route_words:
                raise RuntimeError(f"could not find the active container network device: {route}")
            device = route_words[route_words.index("dev") + 1]
            devices = sorted({"lo", device})
            for net_device in devices:
                run([
                    "podman", "exec", name, "tc", "qdisc", "add", "dev", net_device,
                    "root", "netem", "delay", "20ms", "rate", "5mbit",
                ])
            with urllib.request.urlopen(origin + "/index.html", timeout=5) as response:
                if response.status != 200:
                    raise RuntimeError("baseline network shaping broke the HLS origin")
            with sync_playwright() as playwright:
                browser = playwright.chromium.launch(
                    executable_path=str(chromium_candidates[-1]),
                    headless=True, args=["--no-sandbox"],
                )
                page = browser.new_page()
                page.on("crash", lambda: print("Chromium page crashed", flush=True))
                page.on("pageerror", lambda error: print(f"Browser page error: {error}", flush=True))
                page.goto(origin, wait_until="load", timeout=30_000)
                page.evaluate("""() => {
                  const v=document.querySelector('#v');
                  window.metrics={waiting:0,errors:[],timeline:[],manifest:false};
                  v.addEventListener('waiting',()=>window.metrics.waiting++);
                  v.addEventListener('timeupdate',()=>window.metrics.timeline.push([performance.now(),v.currentTime]));
                  const h=new Hls({autoStartLoad:false,maxBufferLength:2,maxMaxBufferLength:3,
                    maxBufferSize:262144,backBufferLength:0});
                  h.on(Hls.Events.ERROR,(_e,d)=>window.metrics.errors.push({fatal:d.fatal,details:d.details}));
                  h.on(Hls.Events.MANIFEST_PARSED,()=>{window.metrics.manifest=true;h.startLoad(0);v.play()});
                  h.attachMedia(v);h.loadSource('/index.m3u8');
                }""")
                page.wait_for_function("window.metrics?.manifest === true", timeout=15_000)
                page.wait_for_function("document.querySelector('video').currentTime >= 2", timeout=20_000)
                before = float(page.locator("video").evaluate("v => v.currentTime"))
                tc_before = {
                    net_device: run([
                        "podman", "exec", name, "tc", "-s", "qdisc", "show",
                        "dev", net_device,
                    ])
                    for net_device in devices
                }
                for net_device in devices:
                    run([
                        "podman", "exec", name, "tc", "qdisc", "replace", "dev", net_device,
                        "root", "netem", "delay", "180ms", "50ms", "loss",
                        f"{args.loss_percent:g}%", "seed", str(args.seed),
                        "rate", "160kbit", "limit", "2048",
                    ])
                impairment_started = time.monotonic()
                time.sleep(args.impairment_seconds)
                impaired_seconds = time.monotonic() - impairment_started
                tc_impaired = {
                    net_device: run([
                        "podman", "exec", name, "tc", "-s", "qdisc", "show",
                        "dev", net_device,
                    ])
                    for net_device in devices
                }
                traffic_during_impairment = {}
                packet_drops_during_impairment = {}
                for net_device in devices:
                    traffic_during_impairment[net_device] = max(
                        0,
                        tc_counter(tc_impaired[net_device], r"Sent (\d+) bytes")
                        - tc_counter(tc_before[net_device], r"Sent (\d+) bytes"),
                    )
                    packet_drops_during_impairment[net_device] = max(
                        0,
                        tc_counter(tc_impaired[net_device], r"dropped (\d+)")
                        - tc_counter(tc_before[net_device], r"dropped (\d+)"),
                    )
                    run([
                        "podman", "exec", name, "tc", "qdisc", "replace", "dev", net_device,
                        "root", "netem", "delay", "20ms", "rate", "5mbit",
                    ])
                page.wait_for_function(
                    "start => document.querySelector('video').currentTime >= start + 6",
                    arg=before, timeout=45_000,
                )
                after = float(page.locator("video").evaluate("v => v.currentTime"))
                metrics = page.evaluate("window.metrics")
                browser.close()

            fatal = [error for error in metrics["errors"] if error["fatal"]]
            impairment_bytes = sum(traffic_during_impairment.values())
            impairment_drops = sum(packet_drops_during_impairment.values())
            # At 100% loss, zero delivered bytes are the expected blackout.
            # The drop counter proves that media packets hit the qdisc; partial
            # loss profiles still need delivered traffic to exercise recovery.
            insufficient_traffic = args.loss_percent < 100 and impairment_bytes < 10_000
            if (
                fatal
                or after < before + 6
                or insufficient_traffic
                or args.loss_percent > 0 and not impairment_drops
            ):
                raise RuntimeError(
                    f"Hls.js failed after netem recovery: before={before:.2f}, "
                    f"after={after:.2f}, impairment_bytes={traffic_during_impairment}, "
                    f"packet_drops={packet_drops_during_impairment}, errors={metrics['errors']}"
                )
            report = {
                "captured_at_utc": datetime.now(timezone.utc).isoformat(),
                "origin": "rootless Podman isolated network namespace",
                "client": "host Chromium with the shipped Hls.js bundle and buffer settings",
                "chromium_version": browser.version,
                "hls_js_version": json.loads(
                    (ROOT / "controller/ui/node_modules/hls.js/package.json").read_text()
                )["version"],
                "profile": {"video": "H.264 640x360 24fps", "audio": "AAC mono 48kHz", "duration_s": 24},
                "baseline_qdisc": tc_before,
                "impaired_qdisc": tc_impaired,
                "bytes_sent_while_impaired": traffic_during_impairment,
                "packets_dropped_while_impaired": packet_drops_during_impairment,
                "configured_loss_percent": args.loss_percent,
                "loss_seed": args.seed,
                "impairment_seconds": round(impaired_seconds, 2),
                "playback_time_before_s": round(before, 3),
                "playback_time_after_s": round(after, 3),
                "waiting_events": metrics["waiting"],
                "fatal_hls_errors": fatal,
                "passed": True,
            }
            rendered = json.dumps(report, indent=2) + "\n"
            if args.report:
                args.report.parent.mkdir(parents=True, exist_ok=True, mode=0o700)
                args.report.parent.chmod(0o700)
                args.report.write_text(rendered, encoding="utf-8")
                args.report.chmod(0o600)
            print(rendered, end="")
        finally:
            run(["podman", "rm", "--force", name], check=False)


if __name__ == "__main__":
    main()
