#!/usr/bin/env python3
"""Exercise real persistent Media UI playback in Chromium and clean it up."""

from __future__ import annotations

import array
from datetime import datetime
import hashlib
import json
import math
import os
from pathlib import Path
import shutil
import subprocess
import sys
import time

import requests
from playwright.sync_api import sync_playwright

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "scripts"))
from qualify_jellyfin_delta_selectivity import (
    SAMPLE_BYTES, SAMPLE_SHA256, SAMPLE_URL, download_sample,
)

LIBRARY_ROOT = Path("/bulk/media/ozma-qualification")
CONTROLLER_CONTAINER = "ozma-controller"
CONTROLLER_ORIGIN = "https://media.hrdwrbob.net"
SCOPE = "media-qualification"


def controller_python(source: str) -> str:
    result = subprocess.run(
        ["docker", "exec", "-i", CONTROLLER_CONTAINER, "sh", "-lc",
         "cd /opt/ozma/controller && python3 -"],
        input=source, text=True, capture_output=True, timeout=60,
    )
    if result.returncode:
        raise RuntimeError("Persistent controller operation failed: " + result.stderr[-1000:])
    return result.stdout.strip()


def register_local_library() -> dict[str, int]:
    output = controller_python("""import json
from pathlib import Path
from media_delivery import configured_source_roots
from media_index import MediaIndex
from media_library import register_local_library
result = register_local_library(
    MediaIndex(Path('/opt/ozma/controller/data/media.sqlite3')),
    'media-qualification', roots=configured_source_roots(),
)
print(json.dumps(result))
""")
    return json.loads(output.splitlines()[-1])


def revoke_item_grants(provider_item_id: str) -> int:
    output = controller_python(f"""from pathlib import Path
from media_index import MediaIndex
index = MediaIndex(Path('/opt/ozma/controller/data/media.sqlite3'))
print(index.revoke_delivery_offer_grants_for_item('media-qualification', {provider_item_id!r}))
""")
    return int(output.splitlines()[-1])


def inspect_catalog(provider_item_id: str) -> dict[str, object]:
    output = controller_python(f"""import json
from pathlib import Path
from media_index import MediaIndex
index = MediaIndex(Path('/opt/ozma/controller/data/media.sqlite3'))
item = index.get_catalog_item(
    'media-qualification', 'ozma-local', {provider_item_id!r}, include_stale=True,
)
print(json.dumps({{
    'fresh_count': index.count_catalog_items('media-qualification', provider='ozma-local'),
    'item_freshness': item['freshness'] if item else None,
}}))
""")
    return json.loads(output.splitlines()[-1])


def main() -> int:
    required = (
        "OZMA_MEDIA_QUALIFICATION_OZMA_USERNAME",
        "OZMA_MEDIA_QUALIFICATION_OZMA_PASSWORD",
        "OZMA_MEDIA_ROUTER_PRINCIPAL_USER_ID",
    )
    if any(not os.environ.get(name) for name in required):
        raise SystemExit("Load the protected qualification credentials before running.")
    credential_file = Path.home() / ".config/ozma/media-qualification/credentials.env"
    if credential_file.stat().st_mode & 0o777 != 0o600:
        raise RuntimeError("Qualification credentials must remain mode 0600.")
    if not LIBRARY_ROOT.is_dir() or any(LIBRARY_ROOT.iterdir()):
        raise RuntimeError("The isolated qualification library must be empty.")

    stamp = datetime.now().astimezone().strftime("%Y%m%d%H%M%S")
    title = f"Ozma Browser Playback {stamp}"
    directory = LIBRARY_ROOT / title
    media = directory / f"{title}.mp4"
    relative_path = media.relative_to(LIBRARY_ROOT).as_posix()
    item_id = hashlib.sha256(f"0\0{relative_path}".encode()).hexdigest()
    work_id = f"asset:ozma-local:{item_id}"
    edition_id = f"ozma-local:{item_id}"
    evidence_dir = (
        Path.home() / ".config/ozma/media-qualification/evidence"
        / f"persistent-browser-ui-playback-{stamp}"
    )
    evidence_dir.mkdir(parents=True, exist_ok=True, mode=0o700)
    report: dict[str, object] = {
        "date": datetime.now().astimezone().date().isoformat(),
        "qualification": "persistent deployed Media UI browser playback via HTTPS",
        "title": title,
        "sample_url": SAMPLE_URL,
        "sample_bytes_expected": SAMPLE_BYTES,
        "sample_sha256_expected": SAMPLE_SHA256,
        "credential_fixture_mode": "0o600",
        "cleanup": {},
    }
    module_id: str | None = None
    capture: subprocess.Popen[bytes] | None = None
    capture_file = None
    browser = None
    context = None
    page = None
    registered = False
    token: str | None = None
    content_path: str | None = None
    audio_path = evidence_dir / "virtual-audio.raw"

    try:
        download_sample(media)
        report["sample_bytes"] = media.stat().st_size
        report["sample_sha256"] = hashlib.sha256(media.read_bytes()).hexdigest()
        if report["sample_bytes"] != SAMPLE_BYTES or report["sample_sha256"] != SAMPLE_SHA256:
            raise RuntimeError("Downloaded media did not match the pinned sample.")
        registration = register_local_library()
        registered = True
        report["registration"] = registration
        if registration != {"scanned": 1, "offers_published": 1}:
            raise RuntimeError(f"Expected one registered offer, got {registration}.")

        sink_name = "ozma_browser_qualification"
        previous_default_sink = subprocess.run(
            ["pactl", "get-default-sink"], check=True, capture_output=True, text=True,
        ).stdout.strip()
        module_id = subprocess.run(
            ["pactl", "load-module", "module-null-sink", f"sink_name={sink_name}",
             "sink_properties=device.description=OzmaBrowserQualification"],
            check=True, capture_output=True, text=True,
        ).stdout.strip()
        sinks = subprocess.run(
            ["pactl", "list", "short", "sinks"], check=True,
            capture_output=True, text=True,
        ).stdout.splitlines()
        sink_row = next((line.split() for line in sinks
                         if len(line.split()) > 1 and line.split()[1] == sink_name), None)
        if sink_row is None:
            raise RuntimeError("The browser virtual output was not created.")
        capture_file = audio_path.open("wb")
        capture = subprocess.Popen(
            ["parec", f"--device={sink_name}.monitor", "--format=s16le",
             "--rate=48000", "--channels=2"],
            stdout=capture_file, stderr=subprocess.DEVNULL,
        )

        chrome = Path.home() / ".cache/ms-playwright/chromium-1255/chrome-linux64/chrome"
        if not chrome.is_file():
            raise RuntimeError("The qualified Chromium 159 executable is unavailable.")
        responses: list[tuple[str, int]] = []
        page_errors: list[str] = []
        with sync_playwright() as playwright:
            browser = playwright.chromium.launch(
                headless=True, executable_path=str(chrome),
                args=["--autoplay-policy=no-user-gesture-required", "--disable-dev-shm-usage"],
                ignore_default_args=["--mute-audio"],
                env={**os.environ, "PULSE_SINK": sink_name},
            )
            context = browser.new_context(viewport={"width": 1440, "height": 1000})
            page = context.new_page()
            page.on("pageerror", lambda error: page_errors.append(str(error)))
            page.on("response", lambda response: responses.append((response.url, response.status)))
            page.goto(CONTROLLER_ORIGIN + "/ui/login", wait_until="networkidle", timeout=30000)
            page.get_by_label("Username (optional)").fill(
                os.environ["OZMA_MEDIA_QUALIFICATION_OZMA_USERNAME"],
            )
            page.get_by_label("Password").fill(
                os.environ["OZMA_MEDIA_QUALIFICATION_OZMA_PASSWORD"],
            )
            with page.expect_response(
                lambda response: response.url.endswith("/api/v1/auth/token"),
            ) as login:
                page.get_by_role("button", name="Sign in").click()
            report["login_status"] = login.value.status
            if login.value.status != 200:
                raise RuntimeError("Qualification account could not log into the deployed UI.")
            token = login.value.json().get("token")
            if not isinstance(token, str) or not token:
                raise RuntimeError("The deployed UI did not issue a qualification session.")
            profile = requests.get(
                CONTROLLER_ORIGIN + "/api/v1/users/me",
                headers={"Authorization": f"Bearer {token}"}, timeout=20,
            )
            report["profile_status"] = profile.status_code
            report["profile_matches_configured_viewer"] = (
                profile.ok and profile.json().get("id")
                == os.environ["OZMA_MEDIA_ROUTER_PRINCIPAL_USER_ID"]
            )
            if not report["profile_matches_configured_viewer"]:
                raise RuntimeError("The deployed UI session did not match the qualification viewer.")

            baseline_progress = requests.get(
                CONTROLLER_ORIGIN + "/api/v1/media/progress",
                params={"work_id": work_id, "edition_id": edition_id,
                        "provider_item_id": item_id},
                headers={"Authorization": f"Bearer {token}"}, timeout=20,
            )
            report["baseline_progress_status"] = baseline_progress.status_code
            if not baseline_progress.ok:
                raise RuntimeError("Could not read the qualification progress baseline.")
            baseline_value = baseline_progress.json().get("progress")
            report["baseline_progress_ms"] = (
                baseline_value.get("position_ms") if baseline_value else None
            )

            # The UI intentionally keeps its JWT in memory, so navigate within
            # the SPA instead of reloading and clearing the signed-in session.
            page.get_by_role("link", name="Media").click()
            page.get_by_label("Search media").wait_for(state="visible", timeout=15000)
            page.get_by_label("Search media").fill(title)
            with page.expect_response(
                lambda response: "/api/v1/media/catalog/search?" in response.url,
            ) as search:
                page.get_by_role("button", name="Search catalog").click()
            report["search_status"] = search.value.status
            if search.value.status != 200:
                raise RuntimeError("Deployed Media catalog search failed.")
            row = page.locator("li").filter(has_text=title)
            row.wait_for(state="visible", timeout=15000)
            report["exact_search_rows"] = row.count()
            if row.count() != 1:
                raise RuntimeError("The Media UI did not show one exact qualification item.")
            with page.expect_response(
                lambda response: "/api/v1/media/offers/select?" in response.url,
            ) as selection:
                row.get_by_role("button", name="Play").click()
            report["offer_selection_status"] = selection.value.status
            if selection.value.status != 200:
                raise RuntimeError("The Media UI could not select the ready native offer.")
            page.wait_for_function(
                "title => document.body.innerText.includes(`Ready to play ${title}`)",
                arg=title, timeout=15000,
            )
            with page.expect_response(
                lambda response: "/content-ticket" in response.url,
            ) as ticket:
                page.get_by_role("button", name="Start playback").click()
            report["content_ticket_status"] = ticket.value.status
            ticket_body = ticket.value.json()
            content_path = ticket_body["content_url"]
            offer_id = selection.value.json()["offer"]["offer_id"]
            if ticket.value.status != 200 or not content_path.startswith("/api/v1/media/offers/"):
                raise RuntimeError("The Media UI did not receive a valid content ticket.")
            page.wait_for_function(
                "() => { const v=document.querySelector('video'); "
                "return v && v.readyState >= 2 && v.currentTime >= 5 && !v.paused; }",
                timeout=25000,
            )
            video = page.locator("video")
            readback = video.evaluate(
                "v => ({current_time:v.currentTime,duration:v.duration,ready_state:v.readyState,"
                "width:v.videoWidth,height:v.videoHeight,paused:v.paused})",
            )
            report["video_readback"] = readback
            if readback["current_time"] < 5 or (readback["width"], readback["height"]) != (854, 480):
                raise RuntimeError("Chromium did not decode and advance the 854x480 sample.")
            frame = evidence_dir / "decoded-frame.png"
            video.screenshot(path=str(frame))
            frame.chmod(0o600)
            report["authorized_range_status"] = page.evaluate(
                "async path => (await fetch(path,{headers:{Range:'bytes=0-0'}})).status",
                content_path,
            )
            if report["authorized_range_status"] != 206:
                raise RuntimeError("The ticket did not authorize a one-byte range read.")

            sink_inputs = subprocess.run(
                ["pactl", "list", "short", "sink-inputs"], check=True,
                capture_output=True, text=True,
            ).stdout.splitlines()
            report["audio_sink_routed"] = any(
                len(line.split()) > 1 and line.split()[1] == sink_row[0]
                for line in sink_inputs
            )
            if not report["audio_sink_routed"]:
                raise RuntimeError("Chromium audio was not routed to the virtual output.")

            page.get_by_role("button", name="Browse catalog").click()
            page.wait_for_function(
                "() => { const v=document.querySelector('video'); return v && v.paused; }",
                timeout=10000,
            )
            report["ui_stop_confirmed"] = True
            report["ui_stop_readback"] = page.locator("video").evaluate(
                "v => ({paused:v.paused,current_time:v.currentTime,ready_state:v.readyState})",
            )
            progress_restore = requests.post(
                CONTROLLER_ORIGIN + "/api/v1/media/progress",
                headers={"Authorization": f"Bearer {token}"},
                json={"offer_id": offer_id, "position_ms": 0,
                      "duration_ms": max(1000, round(readback["duration"] * 1000))},
                timeout=20,
            )
            report["progress_restore_status"] = progress_restore.status_code
            if not progress_restore.ok:
                raise RuntimeError("Could not restore the test item's prior zero progress.")
            report["grants_revoked"] = revoke_item_grants(item_id)
            if report["grants_revoked"] < 1:
                raise RuntimeError("The qualification offer grant was not revoked.")
            report["post_revoke_content_status"] = page.evaluate(
                "async path => (await fetch(path,{headers:{Range:'bytes=0-0'}})).status",
                content_path,
            )
            if report["post_revoke_content_status"] != 404:
                raise RuntimeError("Revoked browser content ticket did not fail closed.")
            progress = requests.get(
                CONTROLLER_ORIGIN + "/api/v1/media/progress",
                params={"work_id": work_id, "edition_id": edition_id,
                        "provider_item_id": item_id},
                headers={"Authorization": f"Bearer {token}"}, timeout=20,
            )
            report["progress_readback_status"] = progress.status_code
            if progress.ok:
                saved_progress = progress.json().get("progress")
                report["saved_progress_ms"] = (
                    saved_progress.get("position_ms") if saved_progress else None
                )
                if saved_progress is not None and saved_progress.get("position_ms") != 0:
                    raise RuntimeError("Qualification progress was not restored to zero.")
            report["page_errors"] = page_errors
            if page_errors:
                raise RuntimeError("The deployed Media UI reported browser errors.")
            page.get_by_role("button", name="Logout").click()
            page.wait_for_url("**/ui/login", timeout=10000)
            report["logout"] = "returned_to_login"
            report["media_api_responses"] = [
                {"path": "/" + url.split("/", 3)[3].split("?", 1)[0], "status": status}
                for url, status in responses if url.startswith(CONTROLLER_ORIGIN)
                and "/api/v1/media/" in url
            ]

        if capture is not None:
            capture.terminate()
            try:
                capture.wait(timeout=5)
            except subprocess.TimeoutExpired:
                capture.kill()
                capture.wait()
            capture = None
        assert capture_file is not None
        capture_file.close()
        capture_file = None
        raw_audio = audio_path.read_bytes()
        samples = array.array("h")
        samples.frombytes(raw_audio[:len(raw_audio) - len(raw_audio) % 2])
        rms = math.sqrt(sum(sample * sample for sample in samples) / max(1, len(samples)))
        report["virtual_audio"] = {
            "bytes": len(raw_audio), "rms": round(rms, 2),
            "sink": "ozma_browser_qualification",
        }
        if rms < 100:
            raise RuntimeError("Chromium virtual output captured silent audio.")
        audio_path.unlink(missing_ok=True)
        report["cleanup"]["audio_capture_removed"] = not audio_path.exists()
        if subprocess.run(
            ["pactl", "get-default-sink"], check=True, capture_output=True, text=True,
        ).stdout.strip() != previous_default_sink:
            raise RuntimeError("Browser qualification changed the system default audio sink.")
        report["system_default_sink_unchanged"] = True

    except Exception as exc:
        report["error"] = f"{type(exc).__name__}: {exc}"
        raise
    finally:
        if capture is not None:
            capture.terminate()
            try:
                capture.wait(timeout=5)
            except subprocess.TimeoutExpired:
                capture.kill()
                capture.wait()
        if capture_file is not None:
            capture_file.close()
        audio_path.unlink(missing_ok=True)
        if module_id:
            unload = subprocess.run(
                ["pactl", "unload-module", module_id], check=False,
                capture_output=True, text=True,
            )
            remaining_sinks = subprocess.run(
                ["pactl", "list", "short", "sinks"], check=True,
                capture_output=True, text=True,
            ).stdout.splitlines()
            if any(
                len(line.split()) > 1 and line.split()[1] == "ozma_browser_qualification"
                for line in remaining_sinks
            ):
                modules = subprocess.run(
                    ["pactl", "list", "short", "modules"], check=True,
                    capture_output=True, text=True,
                ).stdout.splitlines()
                for line in modules:
                    fields = line.split("\t", 2)
                    if len(fields) == 3 and "sink_name=ozma_browser_qualification" in fields[2]:
                        subprocess.run(
                            ["pactl", "unload-module", fields[0]], check=False,
                            stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
                        )
            remaining_sinks = subprocess.run(
                ["pactl", "list", "short", "sinks"], check=True,
                capture_output=True, text=True,
            ).stdout.splitlines()
            sink_removed = not any(
                len(line.split()) > 1 and line.split()[1] == "ozma_browser_qualification"
                for line in remaining_sinks
            )
            report["cleanup"]["virtual_sink_removed"] = sink_removed
            if unload.returncode != 0 and not sink_removed:
                raise RuntimeError("Qualification virtual sink could not be unloaded.")
        if media.exists():
            shutil.rmtree(directory, ignore_errors=True)
        if registered:
            try:
                report["cleanup"].update(json.loads(controller_python(f"""import json
from pathlib import Path
from media_index import MediaIndex
index = MediaIndex(Path('/opt/ozma/controller/data/media.sqlite3'))
offers = [offer for offer in index.list_delivery_offers({SCOPE!r})
          if offer.provider_item_id == {item_id!r}]
restored = 0
for offer in offers:
    progress = index.get_playback_progress({SCOPE!r}, offer.work_id, offer.edition_id)
    if progress is not None and progress['position_ms'] != 0:
        index.save_playback_progress({SCOPE!r}, offer.work_id, offer.edition_id,
                                     0, progress['duration_ms'])
        restored += 1
revoked = index.revoke_delivery_offer_grants_for_item({SCOPE!r}, {item_id!r})
print(json.dumps({{'progress_records_restored': restored,
                  'grants_revoked_in_finally': revoked}}))
""")))
                report["cleanup"]["empty_library_rescan"] = register_local_library()
                report["cleanup"].update(inspect_catalog(item_id))
                report["cleanup"]["file_removed"] = not media.exists()
                report["cleanup"]["library_empty"] = not any(LIBRARY_ROOT.iterdir())
                if report["cleanup"]["fresh_count"] != 0 or report["cleanup"]["item_freshness"] != "stale":
                    raise RuntimeError("Qualification catalog row did not become stale after cleanup.")
            except Exception as cleanup_error:
                report["cleanup"]["cleanup_error"] = type(cleanup_error).__name__
        report_path = evidence_dir / "report.json"
        report_path.write_text(json.dumps(report, indent=2) + "\n")
        report_path.chmod(0o600)
        print(json.dumps(report, indent=2))
        print(f"protected_evidence={report_path}")

    return 0


if __name__ == "__main__":
    raise SystemExit(main())
