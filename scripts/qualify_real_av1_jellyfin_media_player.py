#!/usr/bin/env python3
# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""Play the real Sintel AV1 optimization candidate in pinned Jellyfin MPV."""

from __future__ import annotations

import argparse
from datetime import datetime
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import time
import xml.etree.ElementTree as ET

import requests
import websocket

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT))
sys.path.insert(0, str(ROOT / "scripts"))

from qualify_jellyfin_delta_selectivity import (
    AUTH_SCHEME, LIBRARY_ROOT, admin_items, auth_viewer, refresh_library,
    remove_exact_item, viewer_items,
)
from jmp_hls_retry_proxy import HlsMasterRetryProxy


RUN_STAMP = datetime.now().astimezone().strftime("%Y%m%dT%H%M%S")
TITLE = f"Ozma Real Sintel AV1 Qualification {RUN_STAMP}"
SOURCE = Path("/tmp/ozma-real-sintel-optimization-2026-12-15/published/sintel-trailer-av1.mp4")
SOURCE_SHA256 = "abb982d9f9b36d795009efdf1d1c0789ccb85c71bf7fb7ec83006d7a4926b4c4"
CDP = "http://127.0.0.1:18766/json/list"
EVIDENCE_ROOT = Path.home() / ".config/ozma/media-qualification/evidence"


def digest(path: Path) -> str:
    import hashlib

    value = hashlib.sha256()
    with path.open("rb") as source:
        for block in iter(lambda: source.read(1024 * 1024), b""):
            value.update(block)
    return value.hexdigest()


def cdp_target() -> dict:
    response = requests.get(CDP, timeout=5)
    response.raise_for_status()
    targets = [row for row in response.json() if row.get("type") == "page"]
    if len(targets) != 1:
        raise RuntimeError("Expected one running Jellyfin Media Player page over CDP")
    return targets[0]


def cdp_call(client, message_id: int, method: str, params: dict | None = None) -> dict:
    client.send(json.dumps({"id": message_id, "method": method, "params": params or {}}))
    deadline = time.monotonic() + 10
    while time.monotonic() < deadline:
        response = json.loads(client.recv())
        if response.get("id") != message_id:
            continue
        if "error" in response:
            raise RuntimeError(f"JMP CDP method failed: {method}")
        return response.get("result", {})
    raise TimeoutError(f"JMP CDP method timed out: {method}")


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--force-video-transcode", action="store_true",
        help="remove video direct-play profiles in the live client and require H.264 transcode selection",
    )
    parser.add_argument(
        "--inject-first-hls-master-503", action="store_true",
        help="return one loopback 503/Retry-After for the native player's HLS master, then forward retries",
    )
    parser.add_argument(
        "--hls-readiness-behavior", choices=("retry-503", "event-playlist"),
        default="retry-503",
        help="serve a retryable master failure or a valid event playlist while HLS is preparing",
    )
    args = parser.parse_args()
    if args.inject_first_hls_master_503 and not args.force_video_transcode:
        raise SystemExit("The HLS readiness injection requires --force-video-transcode.")
    required = (
        "OZMA_JELLYFIN_URL", "OZMA_JELLYFIN_ADMIN_API_KEY", "OZMA_JELLYFIN_USER_ID",
        "OZMA_MEDIA_QUALIFICATION_JELLYFIN_USERNAME",
        "OZMA_MEDIA_QUALIFICATION_JELLYFIN_PASSWORD",
    )
    if any(not os.environ.get(key) for key in required):
        raise SystemExit("Load the private Jellyfin qualification credentials first.")
    fixture = Path.home() / ".config/ozma/media-qualification/credentials.env"
    if fixture.stat().st_mode & 0o777 != 0o600:
        raise RuntimeError("Credential fixture permissions are not 0600")
    if not SOURCE.is_file() or digest(SOURCE) != SOURCE_SHA256:
        raise RuntimeError("The retained AV1 candidate is missing or has changed")
    client_version = subprocess.run(
        ["jellyfinmediaplayer", "--version"], check=True, capture_output=True, text=True, timeout=5,
    ).stdout.strip()
    if client_version != "jellyfinmediaplayer 1.12.0":
        raise RuntimeError(f"Jellyfin Media Player version is outside the pinned profile: {client_version}")
    if not LIBRARY_ROOT.is_dir() or any(LIBRARY_ROOT.iterdir()):
        raise RuntimeError("The isolated Jellyfin qualification library must be empty")

    origin = os.environ["OZMA_JELLYFIN_URL"].rstrip("/")
    viewer_id = os.environ["OZMA_JELLYFIN_USER_ID"]
    admin_auth = AUTH_SCHEME + f', Token="{os.environ["OZMA_JELLYFIN_ADMIN_API_KEY"]}"'
    viewer_token = auth_viewer(
        origin,
        os.environ["OZMA_MEDIA_QUALIFICATION_JELLYFIN_USERNAME"],
        os.environ["OZMA_MEDIA_QUALIFICATION_JELLYFIN_PASSWORD"],
    )
    viewer_auth = {"Authorization": AUTH_SCHEME + f', Token="{viewer_token}"'}
    me = requests.get(origin + "/Users/Me", headers=viewer_auth, timeout=20)
    me.raise_for_status()
    if me.json().get("Id") != viewer_id:
        raise RuntimeError("Jellyfin qualification account does not match the scoped viewer")
    if (
        any(row.get("Name") == TITLE for row in admin_items(origin, admin_auth, TITLE))
        or any(row.get("Name") == TITLE for row in viewer_items(origin, viewer_token, viewer_id, TITLE))
    ):
        raise RuntimeError("A matching Jellyfin qualification item already exists")

    target = cdp_target()
    client = websocket.create_connection(
        target["webSocketDebuggerUrl"], suppress_origin=True, timeout=5,
    )
    try:
        current = cdp_call(client, 1, "Runtime.evaluate", {
            "expression": "JSON.stringify(ApiClient._currentUser || null)",
            "returnByValue": True,
        }).get("result", {}).get("value")
        user = json.loads(current) if current else None
        if not user or user.get("Id") != viewer_id:
            raise RuntimeError("Jellyfin Media Player is not signed in as the qualification viewer")
    finally:
        client.close()

    media_dir = LIBRARY_ROOT / f"Ozma-Real-Sintel-AV1-Qualification-{RUN_STAMP}"
    media_path = media_dir / "Sintel-AV1-Qualification.mp4"
    item_id: str | None = None
    report: dict[str, object] = {
        "date": datetime.now().astimezone().date().isoformat(),
        "qualification": (
            "real AV1 candidate forced to H.264 transcode in Jellyfin Media Player native MPV"
            if args.force_video_transcode
            else "real AV1 candidate through Jellyfin Media Player native MPV"
        ),
        "client_version": client_version,
        "source_candidate_sha256": SOURCE_SHA256,
        "source_candidate_bytes": SOURCE.stat().st_size,
        "credential_fixture_mode": "0o600",
        "cleanup": {},
    }
    playback_result: dict[str, object] = {}
    cleanup_errors: list[str] = []
    hls_retry_proxy = (
        HlsMasterRetryProxy(origin, behavior=args.hls_readiness_behavior)
        if args.inject_first_hls_master_503 else None
    )
    if hls_retry_proxy is not None:
        hls_retry_proxy.start()
    try:
        media_dir.mkdir(mode=0o700, parents=False, exist_ok=False)
        shutil.copyfile(SOURCE, media_path)
        media_path.chmod(0o600)
        movie = ET.Element("movie")
        ET.SubElement(movie, "title").text = TITLE
        ET.SubElement(movie, "originaltitle").text = TITLE
        ET.SubElement(movie, "year").text = "2026"
        nfo = media_dir / "movie.nfo"
        ET.ElementTree(movie).write(nfo, encoding="utf-8", xml_declaration=True)
        nfo.chmod(0o600)
        report["jellyfin_refresh_status"] = refresh_library(origin, admin_auth)

        deadline = time.monotonic() + 90
        matches: list[dict] = []
        while time.monotonic() < deadline:
            matches = [
                row for row in viewer_items(origin, viewer_token, viewer_id, TITLE)
                if row.get("Name") == TITLE
            ]
            if len(matches) == 1:
                break
            time.sleep(1)
        if len(matches) != 1:
            raise RuntimeError("The qualification viewer did not see exactly one indexed AV1 item")
        item_id = matches[0]["Id"]
        report["jellyfin_item_id"] = item_id

        client = websocket.create_connection(
            cdp_target()["webSocketDebuggerUrl"], suppress_origin=True, timeout=5,
        )
        try:
            cdp_call(client, 1, "Page.navigate", {
                "url": f"{origin}/web/#/details?id={item_id}",
            })
            deadline = time.monotonic() + 25
            ready = False
            while time.monotonic() < deadline:
                state = cdp_call(client, 2, "Runtime.evaluate", {
                    "expression": "JSON.stringify({url:location.href,play:!!document.querySelector('.btnPlay:not(.hide)')})",
                    "returnByValue": True,
                }).get("result", {}).get("value")
                page_state = json.loads(state) if state else {}
                if item_id.casefold() in str(page_state.get("url", "")).casefold() and page_state.get("play"):
                    ready = True
                    break
                time.sleep(0.25)
            if not ready:
                raise RuntimeError("Jellyfin Media Player did not load the indexed item details page")
        finally:
            client.close()

        command = [
            sys.executable, str(ROOT / "scripts" / "qualify_jellyfin_media_player_playback.py"),
            "--bootstrap-mpv-extension", "--start-from-beginning", "--seek-seconds", "8",
        ]
        if args.force_video_transcode:
            command.append("--force-video-transcode")
        child_environment = os.environ.copy()
        if hls_retry_proxy is not None:
            child_environment["OZMA_JMP_HLS_RETRY_PROXY_ORIGIN"] = hls_retry_proxy.origin_url
        try:
            completed = subprocess.run(
                command, check=True, capture_output=True, text=True, timeout=90,
                env=child_environment,
            )
        except subprocess.CalledProcessError as exc:
            lines = [line.strip() for line in (exc.stderr or "").splitlines() if line.strip()]
            summary = next(
                (line for line in reversed(lines) if line.startswith(("RuntimeError:", "TimeoutError:"))),
                lines[-1] if lines else "client playback qualifier failed",
            )
            if exc.stdout:
                start = exc.stdout.find("{")
                if start >= 0:
                    try:
                        playback_result, _end = json.JSONDecoder().raw_decode(exc.stdout[start:])
                    except json.JSONDecodeError:
                        playback_result = {}
                    if isinstance(playback_result, dict):
                        report["playback"] = playback_result
            report["playback_error"] = {
                "exit_code": exc.returncode,
                "summary": summary[:4000],
            }
            raise
        decoder = json.JSONDecoder()
        start = completed.stdout.find("{")
        if start < 0:
            raise RuntimeError("Jellyfin Media Player qualifier returned no structured result")
        playback_result, _end = decoder.raw_decode(completed.stdout[start:])
        if playback_result.get("nativePlayer") != "MPV Video Player":
            raise RuntimeError("The optimized AV1 candidate did not use Jellyfin Media Player's native MPV")
        source_summary = playback_result.get("playbackInfo", {}).get("mediaSources", [])
        if args.force_video_transcode:
            if playback_result.get("videoTranscodeSelected") is not True:
                raise RuntimeError("The real client did not select a video transcode")
        elif not any(
            row.get("supportsDirectPlay") is True and "av1" in row.get("videoCodecs", [])
            and "aac" in row.get("audioCodecs", [])
            for row in source_summary
        ):
            raise RuntimeError("Jellyfin did not offer the AV1/AAC candidate for direct play")
        report["playback"] = playback_result
        report["qualifier_output"] = completed.stdout
    finally:
        if hls_retry_proxy is not None:
            report["hls_retry_proxy"] = hls_retry_proxy.report()
            hls_retry_proxy.close()
        if item_id is None:
            try:
                all_items = admin_items(origin, admin_auth, TITLE)
                exact = [
                    row for row in all_items
                    if row.get("Name") == TITLE and row.get("Path") == str(media_path)
                ]
                if len(exact) == 1:
                    item_id = exact[0]["Id"]
            except Exception as exc:
                cleanup_errors.append("jellyfin_item_recovery:" + type(exc).__name__)
        if item_id is not None:
            try:
                report["cleanup"]["item_delete_status"] = remove_exact_item(origin, admin_auth, item_id)
            except Exception as exc:
                cleanup_errors.append("jellyfin_item_delete:" + type(exc).__name__)
        if media_dir.exists():
            try:
                shutil.rmtree(media_dir)
            except Exception as exc:
                cleanup_errors.append("media_remove:" + type(exc).__name__)
        try:
            report["cleanup"]["refresh_status"] = refresh_library(origin, admin_auth)
            report["cleanup"]["viewer_matches_after"] = len(
                [row for row in viewer_items(origin, viewer_token, viewer_id, TITLE) if row.get("Name") == TITLE]
            )
            report["cleanup"]["qualification_root_empty"] = not any(LIBRARY_ROOT.iterdir())
        except Exception as exc:
            cleanup_errors.append("jellyfin_refresh:" + type(exc).__name__)
        report["cleanup"]["errors"] = cleanup_errors
        report["cleanup"]["clean"] = (
            not cleanup_errors
            and report["cleanup"].get("qualification_root_empty") is True
            and report["cleanup"].get("viewer_matches_after") == 0
        )
        evidence_dir = EVIDENCE_ROOT / f"real-media-optimization-{report['date']}"
        evidence_dir.mkdir(parents=True, exist_ok=True, mode=0o700)
        evidence = evidence_dir / f"jellyfin-media-player-native-av1-{RUN_STAMP}.json"
        report["protected_evidence"] = str(evidence)
        evidence.write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
        evidence.chmod(0o600)
    print(json.dumps(report, indent=2))
    if not report["cleanup"].get("clean"):
        raise SystemExit("Jellyfin AV1 qualification cleanup did not verify clean")
    if args.inject_first_hls_master_503:
        proxy_report = report.get("hls_retry_proxy", {})
        if args.hls_readiness_behavior == "retry-503":
            statuses = proxy_report.get("master_statuses", [])
            if statuses[:2] != [503, 200]:
                raise SystemExit(f"Pinned client did not retry the pending HLS master: {statuses}")
        elif (
            len(proxy_report.get("pending_playlist_statuses", [])) < 2
            or proxy_report.get("ready_variant_status") != 200
            or proxy_report.get("forwarded_asset_requests", 0) < 1
        ):
            raise SystemExit(f"Pinned client did not poll and play the ready event playlist: {proxy_report}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
