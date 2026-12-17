#!/usr/bin/env python3
# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""Exercise a temporary Jellyfin offer through the persistent controller and Kodi."""

from __future__ import annotations

from datetime import datetime
import argparse
import array
import hashlib
import json
import math
import os
from pathlib import Path
import shutil
import subprocess
import sys
import struct
import tempfile
import time
import xml.etree.ElementTree as ET
from urllib.parse import urlsplit

import requests

from qualify_jellyfin_delta_selectivity import (
    AUTH_SCHEME, LIBRARY_ROOT, SAMPLE_BYTES, SAMPLE_SHA256, SAMPLE_URL,
    admin_items, auth_viewer, download_sample, refresh_library,
    remove_exact_item, viewer_items,
)

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "controller"))
from media_router import MediaRouter, MediaRouterConfig

CONTROLLER = "http://127.0.0.1:7380"
RECEIVER_ORIGIN = os.environ.get(
    "OZMA_MEDIA_RECEIVER_CONTENT_ORIGIN", "https://media.hrdwrbob.net",
).rstrip("/")
SCOPE = "media-qualification"
DOCKER_SERVICE = "ozma-controller"


def revoke_item_grants(provider_item_id: str) -> int:
    code = (
        "from pathlib import Path; "
        "from media_index import MediaIndex; "
        "i=MediaIndex(Path('/opt/ozma/controller/data/media.sqlite3')); "
        "print(i.revoke_delivery_offer_grants_for_item(" + repr(SCOPE) + ", "
        + repr(provider_item_id) + "))"
    )
    result = subprocess.run(
        ["docker", "exec", DOCKER_SERVICE, "python3", "-c", code],
        check=True, capture_output=True, text=True, timeout=20,
    )
    return int(result.stdout.strip())


def kodi_active(router: MediaRouter) -> list[dict]:
    return asyncio_run(router._kodi("Player.GetActivePlayers"))


def write_sample_nfo(directory: Path, title: str) -> None:
    directory.mkdir(parents=True, exist_ok=True, mode=0o700)
    root = ET.Element("movie")
    ET.SubElement(root, "title").text = "Sintel"
    ET.SubElement(root, "originaltitle").text = "Sintel"
    ET.SubElement(root, "year").text = "2010"
    ET.SubElement(root, "tmdbid").text = "45745"
    ET.SubElement(root, "uniqueid", {"type": "tmdb", "default": "true"}).text = "45745"
    path = directory / f"{title}.nfo"
    ET.ElementTree(root).write(path, encoding="utf-8", xml_declaration=True)
    path.chmod(0o600)


def asyncio_run(value):
    import asyncio
    return asyncio.run(value)


def qualify_virtual_output(content_url: str, cookie: str, evidence_dir: Path) -> dict[str, object]:
    """Play the persistent grant URL in mpv and retain decoded A/V evidence."""
    for tool in ("mpv", "xvfb-run", "pactl", "parec"):
        if shutil.which(tool) is None:
            raise RuntimeError(f"Required virtual-output tool is missing: {tool}")

    from urllib.parse import urlsplit

    work = Path(tempfile.mkdtemp(prefix="ozma-persistent-media-output-"))
    work.chmod(0o700)
    sink = "ozma_persistent_media_virtual"
    ipc_path = work / "mpv.sock"
    frame_path = work / "decoded-frame.png"
    audio_path = work / "audio.raw"
    cookie_path = work / "cookies.txt"
    parsed_url = urlsplit(content_url)
    if parsed_url.scheme != "https" or not parsed_url.hostname or not parsed_url.path:
        shutil.rmtree(work)
        raise RuntimeError("Persistent virtual-output playback requires a verified HTTPS content URL")
    cookie_path.write_text(
        "# Netscape HTTP Cookie File\n"
        f"{parsed_url.hostname}\tFALSE\t{parsed_url.path}\tTRUE\t0\t"
        f"ozma_media_content\t{cookie}\n"
    )
    cookie_path.chmod(0o600)

    prior_default = subprocess.run(
        ["pactl", "get-default-sink"], check=True, capture_output=True, text=True,
    ).stdout.strip()
    module = None
    capture = None
    audio_file = None
    player = None
    try:
        module = subprocess.run(
            ["pactl", "load-module", "module-null-sink", f"sink_name={sink}",
             "sink_properties=device.description=OzmaPersistentMediaVirtual"],
            check=True, capture_output=True, text=True,
        ).stdout.strip()
        sinks = subprocess.run(
            ["pactl", "list", "short", "sinks"], check=True, capture_output=True, text=True,
        ).stdout
        if not any(line.split()[1:2] == [sink] for line in sinks.splitlines()):
            raise RuntimeError("PipeWire did not expose the persistent-playback virtual sink")
        audio_file = audio_path.open("wb")
        capture = subprocess.Popen(
            ["parec", f"--device={sink}.monitor", "--format=s16le", "--rate=48000",
             "--channels=2"], stdout=audio_file, stderr=subprocess.DEVNULL,
        )
        player = subprocess.Popen([
            "xvfb-run", "-a", "-s", "-screen 0 1280x720x24", "mpv", "--no-config",
            "--vo=x11", "--ao=pulse", f"--audio-device=pulse/{sink}", "--cookies=yes",
            f"--cookies-file={cookie_path}", "--really-quiet", "--no-terminal",
            f"--input-ipc-server={ipc_path}", content_url,
        ], stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.PIPE,
        text=True)
        avsync = subprocess.run(
            [sys.executable, str(ROOT / "scripts/capture_mpv_avsync.py"),
             str(ipc_path), str(frame_path), "mpv"],
            check=True, capture_output=True, text=True, timeout=12,
        )
        controls = subprocess.run(
            [sys.executable, str(ROOT / "scripts/qualify_mpv_seek_resume.py"),
             str(ipc_path), "5"],
            check=True, capture_output=True, text=True, timeout=35,
        )
        player.wait(timeout=8)
        if player.returncode != 0:
            details = (player.stderr.read() if player.stderr else "")[-1200:]
            raise RuntimeError(f"mpv exited unsuccessfully: {details}")
        capture.terminate()
        capture.wait(timeout=5)
        audio_file.close()
        audio_file = None

        raw_audio = audio_path.read_bytes()
        samples = array.array("h")
        samples.frombytes(raw_audio[:len(raw_audio) - len(raw_audio) % 2])
        rms = math.sqrt(sum(sample * sample for sample in samples) / max(1, len(samples)))
        if len(samples) < 48000 or rms < 100:
            raise RuntimeError(f"Persistent virtual audio capture is silent or too short: RMS={rms:.1f}")
        if not frame_path.is_file() or frame_path.stat().st_size < 1024:
            raise RuntimeError("mpv did not capture a persistent-route decoded frame")
        frame = frame_path.read_bytes()
        if not frame.startswith(b"\x89PNG\r\n\x1a\n"):
            raise RuntimeError("Persistent-route frame capture is not a PNG")
        width, height = struct.unpack(">II", frame[16:24])
        if width != 854 or height != 480:
            raise RuntimeError(f"Unexpected persistent-route frame dimensions: {width}x{height}")
        default_after = subprocess.run(
            ["pactl", "get-default-sink"], check=True, capture_output=True, text=True,
        ).stdout.strip()
        if default_after != prior_default:
            raise RuntimeError("Persistent virtual-output qualification changed the default sink")

        evidence_dir.mkdir(parents=True, exist_ok=True, mode=0o700)
        retained = {}
        for name, path in (("decoded_frame", frame_path), ("virtual_audio", audio_path)):
            target = evidence_dir / f"persistent-{path.name}"
            shutil.copyfile(path, target)
            target.chmod(0o600)
            retained[name] = {
                "file": target.name,
                "bytes": target.stat().st_size,
                "sha256": hashlib.sha256(target.read_bytes()).hexdigest(),
            }
        return {
            "player": "mpv",
            "transport": "persistent HTTPS controller offer and path-scoped content cookie",
            "frame": {"width": width, "height": height, "bytes": frame_path.stat().st_size},
            "audio": {"bytes": len(raw_audio), "rms": round(rms, 2), "sink": sink},
            "avsync": avsync.stdout.strip(),
            "controls": controls.stdout.strip(),
            "system_default_sink_unchanged": True,
            "retained_captures": retained,
        }
    finally:
        if player is not None and player.poll() is None:
            player.terminate()
            try:
                player.wait(timeout=5)
            except subprocess.TimeoutExpired:
                player.kill()
                player.wait()
        if capture is not None and capture.poll() is None:
            capture.terminate()
            try:
                capture.wait(timeout=5)
            except subprocess.TimeoutExpired:
                capture.kill()
                capture.wait()
        if audio_file is not None:
            audio_file.close()
        if module:
            subprocess.run(["pactl", "unload-module", module], check=False,
                           stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        shutil.rmtree(work, ignore_errors=True)


def qualify_provider_browser(
    title: str, expected_provider_item_id: str, expected_offer_id: str,
    evidence_dir: Path,
) -> dict[str, object]:
    """Play an imported Jellyfin offer in the deployed Media UI and Chromium."""
    from playwright.sync_api import sync_playwright

    chrome = Path.home() / ".cache/ms-playwright/chromium-1255/chrome-linux64/chrome"
    if not chrome.is_file():
        raise RuntimeError("The qualified Chromium 159 executable is unavailable")
    sink = f"ozma_provider_browser_{os.getpid()}"
    prior_default = subprocess.run(
        ["pactl", "get-default-sink"], check=True, capture_output=True, text=True,
    ).stdout.strip()
    module = subprocess.run(
        ["pactl", "load-module", "module-null-sink", f"sink_name={sink}",
         "sink_properties=device.description=OzmaProviderBrowserVirtual"],
        check=True, capture_output=True, text=True,
    ).stdout.strip()
    work = Path(tempfile.mkdtemp(prefix="ozma-provider-browser-"))
    work.chmod(0o700)
    frame_path, audio_path = work / "frame.png", work / "audio.raw"
    audio_file = audio_path.open("wb")
    capture = subprocess.Popen(
        ["parec", f"--device={sink}.monitor", "--format=s16le", "--rate=48000",
         "--channels=2"], stdout=audio_file, stderr=subprocess.DEVNULL,
    )
    browser = None
    report: dict[str, object] = {}
    try:
        with sync_playwright() as playwright:
            browser = playwright.chromium.launch(
                headless=True, executable_path=str(chrome),
                args=["--autoplay-policy=no-user-gesture-required", "--disable-dev-shm-usage"],
                ignore_default_args=["--mute-audio"], env={**os.environ, "PULSE_SINK": sink},
            )
            page = browser.new_page(viewport={"width": 1440, "height": 1000})
            errors: list[str] = []
            page.on("pageerror", lambda error: errors.append(str(error)))
            page.goto(RECEIVER_ORIGIN + "/ui/login", wait_until="networkidle", timeout=30000)
            page.get_by_label("Username (optional)").fill(
                os.environ["OZMA_MEDIA_QUALIFICATION_OZMA_USERNAME"],
            )
            page.get_by_label("Password").fill(
                os.environ["OZMA_MEDIA_QUALIFICATION_OZMA_PASSWORD"],
            )
            with page.expect_response(lambda response: response.url.endswith("/api/v1/auth/token")) as login:
                page.get_by_role("button", name="Sign in").click()
            report["login_status"] = login.value.status
            if login.value.status != 200:
                raise RuntimeError("Chromium could not log into the deployed controller")
            browser_token = login.value.json().get("token")
            if not isinstance(browser_token, str) or not browser_token:
                raise RuntimeError("Chromium login did not return an authenticated token")
            profile_response = requests.get(
                RECEIVER_ORIGIN + "/api/v1/users/me",
                headers={"Authorization": f"Bearer {browser_token}"}, timeout=20,
            )
            profile = profile_response.json() if profile_response.ok else {}
            report["viewer_matches"] = profile.get("id") == os.environ[
                "OZMA_MEDIA_ROUTER_PRINCIPAL_USER_ID"
            ]
            if not report["viewer_matches"]:
                raise RuntimeError("Chromium session is not the configured qualification viewer")
            page.get_by_role("link", name="Media").click()
            page.get_by_label("Search media").wait_for(state="visible", timeout=15000)
            page.get_by_label("Search media").fill(title)
            with page.expect_response(
                lambda response: "/api/v1/media/catalog/search?" in response.url,
            ) as search:
                page.get_by_role("button", name="Search catalog").click()
            report["catalog_search_status"] = search.value.status
            if search.value.status != 200:
                raise RuntimeError("Media UI could not search the Jellyfin catalog item")
            search_items = search.value.json().get("items", [])
            matching_indexes = [
                index for index, item in enumerate(search_items)
                if item.get("provider") == "jellyfin"
                and str(item.get("provider_item_id")) == expected_provider_item_id
            ]
            report["search_match_count"] = len(matching_indexes)
            report["same_title_result_count"] = sum(
                1 for item in search_items if item.get("title") == title
            )
            if len(matching_indexes) != 1:
                raise RuntimeError("Media UI search did not return one exact Jellyfin provider item")
            play_buttons = page.get_by_role("button", name="Play")
            if play_buttons.count() != len(search_items):
                raise RuntimeError("Media UI Play buttons do not align with its catalog result page")
            with page.expect_response(
                lambda response: "/api/v1/media/offers/select?" in response.url,
            ) as selection:
                play_buttons.nth(matching_indexes[0]).click()
            selected_offer_id = selection.value.json().get("offer", {}).get("offer_id")
            report["offer_selection_status"] = selection.value.status
            report["offer_matches_preflight"] = selected_offer_id == expected_offer_id
            if selection.value.status != 200 or selected_offer_id != expected_offer_id:
                raise RuntimeError("Media UI selected a different offer than provider preflight")
            page.wait_for_function(
                "title => document.body.innerText.includes(`Ready to play ${title}`)",
                arg=title, timeout=15000,
            )
            with page.expect_response(
                lambda response: "/content-ticket" in response.url,
            ) as ticket:
                page.get_by_role("button", name="Start playback").click()
            report["content_ticket_status"] = ticket.value.status
            if ticket.value.status != 200:
                raise RuntimeError("Media UI failed to obtain the provider content ticket")
            page.wait_for_function(
                "() => { const v=document.querySelector('video'); "
                "return v && v.readyState >= 2 && v.currentTime >= 5 && !v.paused; }",
                timeout=25000,
            )
            video = page.locator("video")
            readback = video.evaluate(
                "v => ({current_time:v.currentTime,duration:v.duration,width:v.videoWidth,"
                "height:v.videoHeight,paused:v.paused})",
            )
            report["video_readback"] = readback
            if readback["current_time"] < 5 or (readback["width"], readback["height"]) != (854, 480):
                raise RuntimeError("Chromium did not decode and advance the provider sample")
            video.screenshot(path=str(frame_path))
            sink_rows = subprocess.run(
                ["pactl", "list", "short", "sinks"], check=True,
                capture_output=True, text=True,
            ).stdout.splitlines()
            sink_row = next((line.split() for line in sink_rows
                             if len(line.split()) > 1 and line.split()[1] == sink), None)
            if sink_row is None:
                raise RuntimeError("Chromium qualification virtual sink disappeared")
            sink_inputs = subprocess.run(
                ["pactl", "list", "short", "sink-inputs"], check=True,
                capture_output=True, text=True,
            ).stdout.splitlines()
            report["audio_routed_to_virtual_sink"] = any(
                len(fields := line.split()) > 1 and fields[1] == sink_row[0]
                for line in sink_inputs
            )
            if not report["audio_routed_to_virtual_sink"]:
                raise RuntimeError("Chromium audio did not reach the virtual sink")
            page.get_by_role("button", name="Browse catalog").click()
            page.wait_for_function(
                "() => { const v=document.querySelector('video'); return v && v.paused; }",
                timeout=10000,
            )
            report["ui_stop_confirmed"] = True
            report["page_errors"] = errors
            if errors:
                raise RuntimeError("Media UI reported browser errors")
            page.get_by_role("button", name="Logout").click()
            page.wait_for_url("**/ui/login", timeout=10000)
        capture.terminate()
        capture.wait(timeout=5)
        audio_file.close()
        raw_audio = audio_path.read_bytes()
        samples = array.array("h")
        samples.frombytes(raw_audio[:len(raw_audio) - len(raw_audio) % 2])
        rms = math.sqrt(sum(sample * sample for sample in samples) / max(1, len(samples)))
        if len(samples) < 48000 or rms < 100:
            raise RuntimeError(f"Chromium virtual audio was silent or too short: RMS={rms:.1f}")
        frame = frame_path.read_bytes()
        if not frame.startswith(b"\x89PNG\r\n\x1a\n"):
            raise RuntimeError("Chromium did not capture a decoded frame")
        if len(frame) < 1024:
            raise RuntimeError("Chromium's decoded frame capture is unexpectedly small")
        width, height = readback["width"], readback["height"]
        evidence_dir.mkdir(parents=True, exist_ok=True, mode=0o700)
        captures = []
        for name, source in (("browser-frame.png", frame_path), ("browser-audio.raw", audio_path)):
            target = evidence_dir / name
            shutil.copyfile(source, target)
            target.chmod(0o600)
            captures.append({"file": name, "bytes": target.stat().st_size,
                             "sha256": hashlib.sha256(target.read_bytes()).hexdigest()})
        report["frame"] = {"width": width, "height": height}
        report["virtual_audio"] = {"bytes": len(raw_audio), "rms": round(rms, 2), "sink": sink}
        report["captures"] = captures
        report["system_default_sink_unchanged"] = subprocess.run(
            ["pactl", "get-default-sink"], check=True, capture_output=True, text=True,
        ).stdout.strip() == prior_default
        if not report["system_default_sink_unchanged"]:
            raise RuntimeError("Browser qualification changed the system default audio sink")
        return report
    finally:
        # `with sync_playwright()` owns and closes the browser before control
        # reaches here, including the exception path.
        if capture.poll() is None:
            capture.terminate()
            capture.wait(timeout=5)
        if not audio_file.closed:
            audio_file.close()
        subprocess.run(["pactl", "unload-module", module], check=False,
                       stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        shutil.rmtree(work, ignore_errors=True)


def main() -> None:
    parser = argparse.ArgumentParser(
        description="Exercise a temporary Jellyfin offer through the persistent controller and Kodi."
    )
    parser.add_argument(
        "--virtual-output-only", action="store_true",
        help="play the provider-backed offer through mpv virtual outputs without querying or controlling Kodi",
    )
    parser.add_argument(
        "--browser-only", action="store_true",
        help="play the provider-backed offer in Chromium Media UI without querying or controlling Kodi",
    )
    args = parser.parse_args()
    if args.virtual_output_only and args.browser_only:
        parser.error("choose only one non-Kodi playback mode")
    required = (
        "OZMA_JELLYFIN_URL", "OZMA_JELLYFIN_ADMIN_API_KEY", "OZMA_JELLYFIN_USER_ID",
        "OZMA_MEDIA_QUALIFICATION_JELLYFIN_USERNAME",
        "OZMA_MEDIA_QUALIFICATION_JELLYFIN_PASSWORD",
        "OZMA_MEDIA_QUALIFICATION_OZMA_USERNAME",
        "OZMA_MEDIA_QUALIFICATION_OZMA_PASSWORD",
        "OZMA_MEDIA_ROUTER_PRINCIPAL_USER_ID", "OZMA_SEERR_URL", "OZMA_SEERR_API_KEY",
        "OZMA_MEDIA_QUALIFICATION_SEERR_USER_ID",
        "OZMA_KODI_URL", "OZMA_KODI_USER", "OZMA_KODI_PASSWORD",
        "OZMA_MEDIA_RECEIVER_CONTENT_ORIGIN",
    )
    if any(not os.environ.get(key) for key in required):
        raise SystemExit("Load the private media qualification credentials first.")
    fixture = Path.home() / ".config/ozma/media-qualification/credentials.env"
    if fixture.stat().st_mode & 0o777 != 0o600:
        raise RuntimeError("Credential fixture permissions are not 0600")
    if not LIBRARY_ROOT.is_dir() or any(LIBRARY_ROOT.iterdir()):
        raise RuntimeError("The isolated Jellyfin qualification library must be empty")

    jellyfin = os.environ["OZMA_JELLYFIN_URL"].rstrip("/")
    seerr = os.environ["OZMA_SEERR_URL"].rstrip("/")
    title = f"Ozma Persistent Kodi Sample {datetime.now().astimezone():%Y%m%d%H%M%S}"
    directory = LIBRARY_ROOT / title
    media = directory / f"{title}.mp4"
    item_id = None
    offer_id = None
    provider_item_id = None
    cleanup: dict[str, object] = {}
    qualification_play_requested = False
    qualification_player_id = None
    content_url = None
    report: dict[str, object] = {
        "date": datetime.now().astimezone().date().isoformat(),
        "qualification": (
            "persistent authenticated controller to grant-bound provider playback"
            if args.virtual_output_only else
            "persistent authenticated controller to grant-bound provider browser playback"
            if args.browser_only else
            "persistent authenticated controller to grant-bound Kodi playback"
        ),
        "sample_url": SAMPLE_URL,
        "sample_bytes_expected": SAMPLE_BYTES,
        "sample_sha256_expected": SAMPLE_SHA256,
        "controller_host_health": None,
        "controller_lan_health": None,
        "receiver_origin_scheme": urlsplit(RECEIVER_ORIGIN).scheme,
        "receiver_tls_certificate_verified": False,
        "jellyfin_viewer_auth": None,
        "seerr_status": None,
        "seerr_user_linked": None,
        "ozma_test_login": None,
        "ozma_scopes": [],
        "catalog_item_visible": False,
        "offer_readiness": None,
        "playback_confirmed": False,
        "virtual_output": None,
        "control_readback": [],
        "cleanup": cleanup,
    }
    admin_auth = AUTH_SCHEME + f', Token="{os.environ["OZMA_JELLYFIN_ADMIN_API_KEY"]}"'
    router = MediaRouter(MediaRouterConfig.from_env())
    api_session = requests.Session()
    viewer_token = None
    try:
        host_health = requests.get(CONTROLLER + "/health", timeout=10)
        host_health.raise_for_status()
        report["controller_host_health"] = host_health.status_code
        lan_health = requests.get(RECEIVER_ORIGIN + "/health", timeout=10)
        lan_health.raise_for_status()
        report["controller_lan_health"] = lan_health.status_code
        report["receiver_tls_certificate_verified"] = (
            urlsplit(RECEIVER_ORIGIN).scheme == "https"
        )

        viewer_token = auth_viewer(
            jellyfin, os.environ["OZMA_MEDIA_QUALIFICATION_JELLYFIN_USERNAME"],
            os.environ["OZMA_MEDIA_QUALIFICATION_JELLYFIN_PASSWORD"],
        )
        report["jellyfin_viewer_auth"] = 200
        me = requests.get(
            jellyfin + "/Users/Me",
            headers={"Authorization": AUTH_SCHEME + f', Token="{viewer_token}"'},
            timeout=20,
        )
        me.raise_for_status()
        if me.json().get("Id") != os.environ["OZMA_JELLYFIN_USER_ID"]:
            raise RuntimeError("Jellyfin viewer does not match the configured catalog identity")

        seerr_headers = {"X-Api-Key": os.environ["OZMA_SEERR_API_KEY"]}
        status = requests.get(seerr + "/api/v1/status", headers=seerr_headers, timeout=20)
        status.raise_for_status()
        report["seerr_status"] = status.status_code
        seerr_user = requests.get(
            seerr + "/api/v1/user/" + os.environ["OZMA_MEDIA_QUALIFICATION_SEERR_USER_ID"],
            headers=seerr_headers, timeout=20,
        )
        seerr_user.raise_for_status()
        report["seerr_user_linked"] = (
            str(seerr_user.json().get("jellyfinUserId"))
            == os.environ["OZMA_JELLYFIN_USER_ID"]
        )
        if not report["seerr_user_linked"]:
            raise RuntimeError("Seerr test account is not linked to the Jellyfin viewer")

        login = requests.post(CONTROLLER + "/api/v1/auth/token", json={
            "username": os.environ["OZMA_MEDIA_QUALIFICATION_OZMA_USERNAME"],
            "password": os.environ["OZMA_MEDIA_QUALIFICATION_OZMA_PASSWORD"],
        }, timeout=20)
        login.raise_for_status()
        login_data = login.json()
        report["ozma_test_login"] = login.status_code
        report["ozma_scopes"] = login_data.get("scopes", [])
        api_session.headers["Authorization"] = "Bearer " + login_data["token"]

        write_sample_nfo(directory, title)
        download_sample(media)
        report["sample_bytes"] = media.stat().st_size
        report["sample_sha256"] = SAMPLE_SHA256
        if report["sample_bytes"] != SAMPLE_BYTES or hashlib.sha256(media.read_bytes()).hexdigest() != SAMPLE_SHA256:
            raise RuntimeError("Downloaded trailer does not match its pinned digest")
        report["jellyfin_refresh_status"] = refresh_library(jellyfin, admin_auth)

        deadline = time.monotonic() + 120
        while time.monotonic() < deadline:
            matches = [item for item in viewer_items(jellyfin, viewer_token,
                         os.environ["OZMA_JELLYFIN_USER_ID"], title)
                       if item.get("Name") == title]
            if len(matches) == 1:
                item_id = matches[0]["Id"]
                provider_item_id = str(item_id)
                break
            time.sleep(2)
        if item_id is None:
            raise RuntimeError("Jellyfin viewer did not see exactly one sample")
        metadata_refresh = requests.post(
            jellyfin + f"/Items/{item_id}/Refresh",
            params={"MetadataRefreshMode": "FullRefresh", "ImageRefreshMode": "Default",
                    "ReplaceAllMetadata": "true"},
            headers={"Authorization": admin_auth}, timeout=20,
        )
        if metadata_refresh.status_code not in {200, 202, 204}:
            raise RuntimeError("Jellyfin metadata refresh failed")
        provider_update = requests.post(
            jellyfin + f"/Items/{item_id}",
            json={"ProviderIds": {"Tmdb": "45745"}},
            headers={"Authorization": admin_auth, "Content-Type": "application/json"},
            timeout=20,
        )
        if provider_update.status_code not in {200, 204}:
            raise RuntimeError("Jellyfin did not accept the qualification item's TMDB identity")
        deadline = time.monotonic() + 60
        provider_ids = {}
        while time.monotonic() < deadline:
            metadata = requests.get(
                jellyfin + f"/Users/{os.environ['OZMA_JELLYFIN_USER_ID']}/Items/{item_id}",
                headers={"Authorization": AUTH_SCHEME + f', Token="{viewer_token}"'},
                timeout=20,
            )
            metadata.raise_for_status()
            provider_ids = metadata.json().get("ProviderIds") or {}
            if any(str(key).casefold() == "tmdb" and str(value) == "45745"
                   for key, value in provider_ids.items()):
                break
            time.sleep(2)
        report["tmdb_provider_identity_readback"] = any(
            str(key).casefold() == "tmdb" and str(value) == "45745"
            for key, value in provider_ids.items()
        )
        if not report["tmdb_provider_identity_readback"]:
            raise RuntimeError("Jellyfin did not read back the sample's NFO TMDB identity")

        deadline = time.monotonic() + 150
        catalog_item = None
        while time.monotonic() < deadline:
            response = api_session.get(
                CONTROLLER + f"/api/v1/media/catalog/items/jellyfin/{item_id}", timeout=20,
            )
            if response.status_code == 200:
                catalog_item = response.json().get("item")
                if catalog_item:
                    report["catalog_item_visible"] = True
                    break
            elif response.status_code not in {404, 409}:
                response.raise_for_status()
            if catalog_item:
                break
            time.sleep(3)
        if catalog_item is None:
            raise RuntimeError("Persistent catalog did not import the indexed Jellyfin item")
        identity = catalog_item.get("media_identity") or {}
        work_id = identity.get("work_id")
        if not isinstance(work_id, str) or not work_id:
            raise RuntimeError("Indexed Jellyfin item has no usable media work identity")

        selection_started = time.monotonic()
        deadline = selection_started + 480
        selection_attempts = 0
        selected = None
        while time.monotonic() < deadline:
            selection_attempts += 1
            selection = api_session.get(
                CONTROLLER + "/api/v1/media/offers/select",
                params={"work_id": work_id, "min_width": 1, "min_height": 1},
                timeout=20,
            )
            if selection.status_code == 200:
                candidate = selection.json()
                if candidate.get("readiness") == "ready":
                    selected = candidate
                    break
            elif selection.status_code not in {404, 409}:
                selection.raise_for_status()
            time.sleep(2)
        report["offer_selection_attempts"] = selection_attempts
        report["offer_selection_wait_seconds"] = round(time.monotonic() - selection_started, 2)
        if selected is None:
            raise RuntimeError("Persistent catalog did not publish a ready source offer within 480 seconds")
        offer_id = selected["offer"]["offer_id"]
        report["offer_readiness"] = selected.get("readiness")

        ticket = api_session.post(
            RECEIVER_ORIGIN + f"/api/v1/media/offers/{offer_id}/content-ticket", timeout=20,
        )
        ticket.raise_for_status()
        content_url = RECEIVER_ORIGIN + ticket.json()["content_url"]
        if not api_session.cookies:
            raise RuntimeError("Persistent content ticket cookie was not set")
        stale_head = requests.Session()
        stale_head.cookies.update(api_session.cookies)

        discovery = api_session.get(
            CONTROLLER + "/api/v1/media/discovery/seerr",
            params={"q": "Sintel (2010)"}, timeout=30,
        )
        discovery.raise_for_status()
        discovery_body = discovery.json()
        exact_work_id = "movie:tmdb:45745"
        exact_work = [
            item for item in discovery_body.get("items", [])
            if item.get("work_id") == exact_work_id
        ]
        if discovery_body.get("catalog_projection") != "joined" or len(exact_work) != 1:
            raise RuntimeError("Live Seerr discovery did not return one joined Sintel work")
        joined_items = [
            item for item in exact_work[0].get("catalog_items", [])
            if item.get("provider") == "jellyfin"
            and str(item.get("provider_item_id")) == str(provider_item_id)
            and item.get("freshness") == "fresh"
            and item.get("source_revision") == catalog_item.get("source_revision")
        ]
        if len(joined_items) != 1:
            raise RuntimeError("Live Seerr discovery did not join the exact fresh viewer item")
        joined_offers = [
            offer for offer in joined_items[0].get("offers", [])
            if offer.get("offer_id") == offer_id
            and offer.get("readiness_observed") == "ready"
            and offer.get("playback_authorized") is True
        ]
        if len(joined_offers) != 1:
            raise RuntimeError("Live Seerr discovery did not include the selected authorized offer")
        report["seerr_positive_catalog_offer_join"] = {
            "http_status": discovery.status_code,
            "catalog_projection": discovery_body["catalog_projection"],
            "work_id": exact_work_id,
            "provider": "jellyfin",
            "provider_item_id": str(provider_item_id),
            "freshness": joined_items[0]["freshness"],
            "source_revision_matches": True,
            "offer_id": offer_id,
            "readiness_observed": joined_offers[0]["readiness_observed"],
            "playback_authorized": joined_offers[0]["playback_authorized"],
            "availability": exact_work[0].get("availability"),
            "provider_modified_by_discovery": False,
        }

        if args.virtual_output_only:
            content_cookie = api_session.cookies.get("ozma_media_content")
            if not content_cookie:
                raise RuntimeError("Persistent virtual-output ticket did not set its scoped cookie")
            report["virtual_output"] = qualify_virtual_output(
                content_url, content_cookie,
                Path.home() / ".config/ozma/media-qualification/evidence/"
                "persistent-kodi-granted-offer-2026-12-15/virtual-output",
            )
            report["provider_playback_confirmed"] = True
            report["kodi_touched"] = False
        elif args.browser_only:
            offer = selected["offer"]
            progress_params = {
                "work_id": offer["work_id"], "edition_id": offer["edition_id"],
                "provider_item_id": offer["provider_item_id"],
            }
            baseline_response = api_session.get(
                CONTROLLER + "/api/v1/media/progress", params=progress_params, timeout=20,
            )
            baseline_response.raise_for_status()
            baseline_progress = baseline_response.json().get("progress")
            baseline_position_ms = int((baseline_progress or {}).get("position_ms") or 0)
            baseline_duration_ms = int((baseline_progress or {}).get("duration_ms") or 0)
            report["progress_baseline_ms"] = baseline_position_ms
            report["browser_playback"] = qualify_provider_browser(
                str(catalog_item.get("title") or title),
                str(selected["offer"]["provider_item_id"]), offer_id,
                Path.home() / ".config/ozma/media-qualification/evidence/"
                "persistent-kodi-granted-offer-2026-12-15/browser",
            )
            browser_duration_ms = max(1000, round(
                report["browser_playback"]["video_readback"]["duration"] * 1000
            ))
            restore_progress = api_session.post(
                CONTROLLER + "/api/v1/media/progress",
                json={"offer_id": offer_id, "position_ms": baseline_position_ms,
                      "duration_ms": baseline_duration_ms or browser_duration_ms},
                timeout=20,
            )
            report["progress_restore_status"] = restore_progress.status_code
            if not restore_progress.ok:
                raise RuntimeError("Could not restore provider sample playback progress")
            restored_progress_response = api_session.get(
                CONTROLLER + "/api/v1/media/progress", params=progress_params, timeout=20,
            )
            restored_progress_response.raise_for_status()
            restored_progress = restored_progress_response.json().get("progress")
            report["progress_restored_ms"] = int((restored_progress or {}).get("position_ms") or 0)
            if report["progress_restored_ms"] != baseline_position_ms:
                raise RuntimeError("Provider sample playback progress did not restore exactly")
            report["provider_playback_confirmed"] = True
            report["kodi_touched"] = False
        else:
            before = kodi_active(router)
            if before:
                raise RuntimeError("Kodi is not idle; refusing to interrupt an existing session")
            play = api_session.post(
                CONTROLLER + f"/api/v1/media/offers/{offer_id}/play",
                json={"target": "lounge"}, timeout=30,
            )
            play.raise_for_status()
            if play.json().get("status") != "playing":
                raise RuntimeError("Persistent controller did not confirm Kodi playback")
            qualification_play_requested = True
            report["playback_confirmed"] = True

            deadline = time.monotonic() + 12
            player_id = None
            position = None
            while time.monotonic() < deadline:
                active = kodi_active(router)
                if active:
                    player_id = active[0]["playerid"]
                    item = asyncio_run(router._kodi("Player.GetItem", {"playerid": player_id}))
                    position_data = asyncio_run(router._kodi(
                        "Player.GetProperties", {"playerid": player_id, "properties": ["time", "speed"]}
                    ))
                    value = position_data.get("time") or {}
                    position = (value.get("minutes", 0) * 60 + value.get("seconds", 0))
                    if item.get("item", {}).get("file") == content_url and position >= 1:
                        qualification_player_id = player_id
                        break
                time.sleep(0.3)
            if player_id is None or position is None or position < 1:
                raise RuntimeError("Kodi did not read the exact content URL and advance playback")
            report["playback_position_seconds"] = position
            report["receiver_content_url_readback"] = True
            report["receiver_media_fetch_confirmed"] = True

            for action in ("pause", "resume", "stop"):
                control = api_session.post(
                    CONTROLLER + "/api/v1/media/control",
                    json={"action": action, "target": "lounge", "offer_id": offer_id},
                    timeout=20,
                )
                control.raise_for_status()
                report["control_readback"].append({
                    "action": action, "status": control.json().get("status"),
                })
                expected_status = "stopped" if action == "stop" else "confirmed"
                if control.json().get("status") != expected_status:
                    raise RuntimeError(f"Kodi did not confirm {action}")
                if action == "pause":
                    time.sleep(0.5)
                    paused = asyncio_run(router._kodi(
                        "Player.GetProperties", {"playerid": player_id, "properties": ["time", "speed"]}
                    ))
                    report["pause_speed"] = paused.get("speed")
                    if paused.get("speed") != 0:
                        raise RuntimeError("Kodi did not read back paused playback")
                elif action == "resume":
                    time.sleep(0.5)
                    resumed = asyncio_run(router._kodi(
                        "Player.GetProperties", {"playerid": player_id, "properties": ["time", "speed"]}
                    ))
                    report["resume_speed"] = resumed.get("speed")
                    if resumed.get("speed") != 1:
                        raise RuntimeError("Kodi did not read back resumed playback")
            report["active_players_after_stop"] = len(kodi_active(router))
            if report["active_players_after_stop"] != 0:
                raise RuntimeError("Kodi did not return to idle after stop")

            mpv_ticket = api_session.post(
                RECEIVER_ORIGIN + f"/api/v1/media/offers/{offer_id}/content-ticket",
                timeout=20,
            )
            mpv_ticket.raise_for_status()
            mpv_cookie = mpv_ticket.cookies.get("ozma_media_content")
            if not mpv_cookie:
                raise RuntimeError("Persistent mpv content ticket did not set its scoped cookie")
            report["virtual_output"] = qualify_virtual_output(
                content_url, mpv_cookie,
                Path.home() / ".config/ozma/media-qualification/evidence/"
                "persistent-kodi-granted-offer-2026-12-15/virtual-output",
            )

        report["cleanup"]["stale_head_status_before_revoke"] = stale_head.head(content_url, timeout=15).status_code
    except Exception as exc:
        report["error"] = f"{type(exc).__name__}: {exc}"
        raise
    finally:
        if item_id is not None:
            try:
                cleanup["item_delete_status"] = remove_exact_item(jellyfin, admin_auth, str(item_id))
            except Exception as exc:
                cleanup["item_delete_error"] = type(exc).__name__
        if directory.exists():
            shutil.rmtree(directory)
        cleanup["library_refresh_status"] = refresh_library(jellyfin, admin_auth)
        cleanup["library_root_empty"] = not any(LIBRARY_ROOT.iterdir())
        cleanup["media_path_removed"] = not media.exists()
        if provider_item_id is not None:
            try:
                cleanup["revoked_grants"] = revoke_item_grants(provider_item_id)
            except Exception as exc:
                cleanup["grant_revocation_error"] = type(exc).__name__
        if item_id is not None:
            cleanup["admin_search_matches"] = len(
                [item for item in admin_items(jellyfin, admin_auth, title)
                 if item.get("Name") == title]
            )
        if offer_id and "stale_head" in locals():
            cleanup["post_revocation_head_status"] = stale_head.head(content_url, timeout=15).status_code
        try:
            # Never stop a session that existed before this qualifier, or one
            # another viewer started while it was running. Stop only the exact
            # Kodi player and URL this run observed advancing.
            if qualification_play_requested and qualification_player_id is not None and content_url:
                active = kodi_active(router)
                owned = next((player for player in active
                              if player.get("playerid") == qualification_player_id), None)
                if owned is not None:
                    item = asyncio_run(router._kodi(
                        "Player.GetItem", {"playerid": qualification_player_id},
                    ))
                    if item.get("item", {}).get("file") == content_url:
                        asyncio_run(router._kodi(
                            "Player.Stop", {"playerid": qualification_player_id},
                        ))
                active_after = kodi_active(router)
                cleanup["active_kodi_players"] = len(active_after)
                cleanup["qualification_player_active_after_cleanup"] = any(
                    player.get("playerid") == qualification_player_id
                    for player in active_after
                )
            elif args.virtual_output_only or args.browser_only:
                cleanup["active_kodi_players"] = None
                cleanup["kodi_checked"] = False
                cleanup["qualification_player_active_after_cleanup"] = False
            else:
                cleanup["active_kodi_players"] = len(kodi_active(router))
                cleanup["qualification_player_active_after_cleanup"] = (
                    None if qualification_play_requested else False
                )
        except Exception as exc:
            cleanup["kodi_cleanup_error"] = type(exc).__name__
        evidence_dir = Path.home() / ".config/ozma/media-qualification/evidence/persistent-kodi-granted-offer-2026-12-15"
        evidence_dir.mkdir(parents=True, exist_ok=True, mode=0o700)
        evidence = evidence_dir / "report.json"
        evidence.write_text(json.dumps(report, indent=2) + "\n")
        evidence.chmod(0o600)
        print(json.dumps(report, indent=2))
        print(f"protected_evidence={evidence}")

    cleanup = report["cleanup"]
    if (
        cleanup.get("library_root_empty") is not True
        or cleanup.get("media_path_removed") is not True
        or cleanup.get("admin_search_matches") != 0
        or (qualification_play_requested and
            cleanup.get("qualification_player_active_after_cleanup") is not False)
        or cleanup.get("revoked_grants", 0) < 1
        or cleanup.get("post_revocation_head_status") != 404
    ):
        raise RuntimeError("Persistent Kodi qualification cleanup did not fully verify")


if __name__ == "__main__":
    main()
