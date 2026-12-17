#!/usr/bin/env python3
# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""Qualify the deployed Jellyfin five-minute delta overlap in an isolated library."""

from __future__ import annotations

import asyncio
from datetime import datetime, timedelta, timezone
import hashlib
import json
import os
from pathlib import Path
import shutil
import sys
import tempfile
import time
import xml.etree.ElementTree as ET

import requests

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "controller"))
from jellyfin_catalog import JellyfinCatalogAdapter
from media_index import MediaIndex


SAMPLE_URL = "https://download.blender.org/durian/trailer/sintel_trailer-480p.mp4"
SAMPLE_SHA256 = "b670602fa00934ca27c4351bb0efe7ea7a07fae57284e44226025eeed7c51254"
SAMPLE_BYTES = 4_372_373
LIBRARY_ROOT = Path("/bulk/media/ozma-qualification")
AUTH_SCHEME = (
    'MediaBrowser Client="Ozma", Device="Ozma Controller", '
    'DeviceId="ozma-controller", Version="1.0.0"'
)


def auth_viewer(origin: str, username: str, password: str) -> str:
    response = requests.post(
        origin.rstrip("/") + "/Users/AuthenticateByName",
        headers={"Authorization": AUTH_SCHEME, "Content-Type": "application/json"},
        json={"Username": username, "Pw": password}, timeout=20,
    )
    response.raise_for_status()
    return response.json()["AccessToken"]


def viewer_items(origin: str, token: str, user_id: str, search: str) -> list[dict]:
    response = requests.get(
        origin.rstrip("/") + f"/Users/{user_id}/Items",
        headers={"Authorization": AUTH_SCHEME + f', Token="{token}"'},
        params={"Recursive": "true", "SearchTerm": search,
                "IncludeItemTypes": "Movie", "Limit": 20}, timeout=20,
    )
    response.raise_for_status()
    return response.json().get("Items", [])


def admin_items(origin: str, admin_auth: str, search: str) -> list[dict]:
    response = requests.get(
        origin.rstrip("/") + "/Items", headers={"Authorization": admin_auth},
        params={"Recursive": "true", "SearchTerm": search,
                "IncludeItemTypes": "Movie", "Limit": 20}, timeout=20,
    )
    response.raise_for_status()
    return response.json().get("Items", [])


def refresh_library(origin: str, admin_auth: str) -> int:
    response = requests.post(
        origin.rstrip("/") + "/Library/Refresh",
        headers={"Authorization": admin_auth}, timeout=20,
    )
    if response.status_code not in {200, 202, 204}:
        raise RuntimeError(f"Jellyfin library refresh failed: HTTP {response.status_code}")
    return response.status_code


def remove_exact_item(origin: str, admin_auth: str, item_id: str) -> int:
    response = requests.delete(
        origin.rstrip("/") + f"/Items/{item_id}",
        params={"DeleteFileLocation": "false"},
        headers={"Authorization": admin_auth}, timeout=20,
    )
    return response.status_code


def download_sample(destination: Path) -> None:
    digest = hashlib.sha256()
    size = 0
    destination.parent.mkdir(parents=True, exist_ok=True, mode=0o700)
    staged = destination.with_name(destination.name + ".partial")
    with requests.get(SAMPLE_URL, stream=True, timeout=60) as response:
        response.raise_for_status()
        with staged.open("wb") as output:
            for block in response.iter_content(1024 * 1024):
                if block:
                    output.write(block)
                    digest.update(block)
                    size += len(block)
    staged.chmod(0o600)
    if size != SAMPLE_BYTES or digest.hexdigest() != SAMPLE_SHA256:
        staged.unlink(missing_ok=True)
        raise RuntimeError("Downloaded qualification sample failed its pinned size/hash check")
    os.replace(staged, destination)


def write_nfo(directory: Path, title: str, overview: str) -> None:
    directory.mkdir(parents=True, exist_ok=False, mode=0o700)
    movie = ET.Element("movie")
    ET.SubElement(movie, "title").text = title
    ET.SubElement(movie, "year").text = "2026"
    ET.SubElement(movie, "plot").text = overview
    nfo_path = directory / f"{title}.nfo"
    ET.ElementTree(movie).write(nfo_path, encoding="utf-8", xml_declaration=True)
    nfo_path.chmod(0o600)


def save_evidence(report: dict[str, object]) -> Path:
    evidence_dir = Path.home() / ".config/ozma/media-qualification/evidence/jellyfin-delta-selectivity-2026-12-15"
    evidence_dir.mkdir(parents=True, exist_ok=True, mode=0o700)
    evidence = evidence_dir / "production-five-minute-overlap.json"
    evidence.write_text(json.dumps(report, indent=2) + "\n")
    evidence.chmod(0o600)
    return evidence


def main() -> None:
    required = (
        "OZMA_JELLYFIN_URL", "OZMA_JELLYFIN_ADMIN_API_KEY", "OZMA_JELLYFIN_USER_ID",
        "OZMA_MEDIA_QUALIFICATION_JELLYFIN_USERNAME",
        "OZMA_MEDIA_QUALIFICATION_JELLYFIN_PASSWORD",
    )
    if any(not os.environ.get(name) for name in required):
        raise SystemExit("Load the private media qualification credentials before running.")
    origin = os.environ["OZMA_JELLYFIN_URL"].rstrip("/")
    admin_auth = AUTH_SCHEME + f', Token="{os.environ["OZMA_JELLYFIN_ADMIN_API_KEY"]}"'
    viewer_id = os.environ["OZMA_JELLYFIN_USER_ID"]
    viewer_token = auth_viewer(
        origin, os.environ["OZMA_MEDIA_QUALIFICATION_JELLYFIN_USERNAME"],
        os.environ["OZMA_MEDIA_QUALIFICATION_JELLYFIN_PASSWORD"],
    )
    if not LIBRARY_ROOT.is_dir() or any(LIBRARY_ROOT.iterdir()):
        raise SystemExit("The isolated Jellyfin qualification library must be an empty directory.")

    control_title = "Ozma Delta Control 2026-12-15"
    changed_title = "Ozma Delta New Item 2026-12-15"
    control_overview = "Qualified unchanged control item."
    changed_overview = "Qualified metadata projection for a recently added movie."
    control_dir = LIBRARY_ROOT / control_title
    changed_dir = LIBRARY_ROOT / changed_title
    control_path = control_dir / f"{control_title}.mp4"
    changed_path = changed_dir / f"{changed_title}.mp4"
    report: dict[str, object] = {
        "date": datetime.now().astimezone().date().isoformat(),
        "adapter": "production JellyfinCatalogAdapter",
        "overlap_seconds": 300,
        "sample_bytes": SAMPLE_BYTES,
        "sample_sha256": SAMPLE_SHA256,
        "credential_fixture_mode": oct(
            Path("/home/matt/.config/ozma/media-qualification/credentials.env")
            .stat().st_mode & 0o777
        ),
        "cleanup": {},
    }
    known_items: dict[str, str] = {}
    try:
        write_nfo(control_dir, control_title, control_overview)
        download_sample(control_path)
        report["control_refresh_status"] = refresh_library(origin, admin_auth)
        deadline = time.monotonic() + 90
        control_item = None
        while time.monotonic() < deadline:
            matches = [item for item in viewer_items(origin, viewer_token, viewer_id, control_title)
                       if item.get("Name") == control_title]
            if len(matches) == 1:
                control_item = matches[0]
                break
            time.sleep(2)
        if control_item is None:
            raise RuntimeError("Jellyfin did not index the exact control sample")
        known_items["control"] = control_item["Id"]

        temporary = Path(tempfile.mkdtemp(prefix="ozma-jellyfin-delta-"))
        temporary.chmod(0o700)
        try:
            index = MediaIndex(temporary / "media-index.sqlite")
            adapter = JellyfinCatalogAdapter(
                origin, viewer_token, viewer_id,
                incremental_overlap_seconds=300, page_size=50, max_items=500,
            )
            baseline = asyncio.run(adapter.sync(index, "qualification:jellyfin-delta"))
            if not baseline.completed or not baseline.full_scan or baseline.received != 1:
                raise RuntimeError(
                    f"unexpected full-scan baseline: completed={baseline.completed}, "
                    f"full_scan={baseline.full_scan}, received={baseline.received}"
                )
            baseline_state = index.sync_state("jellyfin", "qualification:jellyfin-delta")
            watermark = datetime.fromisoformat(baseline_state["cursor"].replace("Z", "+00:00"))
            overlap_poll = asyncio.run(
                adapter.sync_incremental(index, "qualification:jellyfin-delta"),
            )
            if not overlap_poll.completed or overlap_poll.full_scan or overlap_poll.received not in {0, 1}:
                raise RuntimeError(
                    f"unexpected immediate overlapping poll: "
                    f"full_scan={overlap_poll.full_scan}, received={overlap_poll.received}"
                )
            overlap_state = index.sync_state("jellyfin", "qualification:jellyfin-delta")
            overlap_watermark = datetime.fromisoformat(
                overlap_state["cursor"].replace("Z", "+00:00"),
            )
            requested_cutoff = overlap_watermark - timedelta(seconds=300)
            control_record_before = index.get_catalog_item(
                "qualification:jellyfin-delta", "jellyfin", known_items["control"],
            )
            control_raw = (control_record_before or {}).get("raw_reference") or {}
            control_changed_at = adapter._parse_timestamp(
                control_raw.get("DateLastSaved") or control_raw.get("DateCreated"),
            )
            if control_changed_at is None:
                raise RuntimeError("The control item has no usable Jellyfin change timestamp")
            cutoff_margin_seconds = 60
            report["baseline"] = {
                "full_scan": baseline.full_scan, "received": baseline.received,
                "control_item_indexed": index.get_catalog_item(
                    "qualification:jellyfin-delta", "jellyfin", known_items["control"],
                ) is not None,
                "first_overlap_poll_received": overlap_poll.received,
                "first_overlap_poll_full_scan": overlap_poll.full_scan,
                "first_overlap_cursor": overlap_watermark.isoformat(),
                "production_delta_cutoff": requested_cutoff.isoformat(),
                "control_change_timestamp": control_changed_at.isoformat(),
                "cutoff_margin_seconds": cutoff_margin_seconds,
            }

            # Advance the provider watermark on a regular cadence. A long idle
            # wait does not move a check-time cursor; without these polls the
            # unchanged control would remain inside the configured overlap.
            watermark_polls = []
            deadline = time.monotonic() + 900
            while True:
                current_state = index.sync_state("jellyfin", "qualification:jellyfin-delta")
                current_watermark = datetime.fromisoformat(
                    current_state["cursor"].replace("Z", "+00:00"),
                )
                current_cutoff = current_watermark - timedelta(seconds=300)
                if current_cutoff > control_changed_at + timedelta(seconds=cutoff_margin_seconds):
                    break
                if time.monotonic() >= deadline:
                    raise RuntimeError("Regular delta polls did not age the control beyond the overlap")
                target_watermark = control_changed_at + timedelta(
                    seconds=300 + cutoff_margin_seconds + 1,
                )
                time.sleep(min(30, max(1, (target_watermark - current_watermark).total_seconds())))
                viewer_token = auth_viewer(
                    origin, os.environ["OZMA_MEDIA_QUALIFICATION_JELLYFIN_USERNAME"],
                    os.environ["OZMA_MEDIA_QUALIFICATION_JELLYFIN_PASSWORD"],
                )
                adapter = JellyfinCatalogAdapter(
                    origin, viewer_token, viewer_id,
                    incremental_overlap_seconds=300, page_size=50, max_items=500,
                )
                poll = asyncio.run(adapter.sync_incremental(index, "qualification:jellyfin-delta"))
                if not poll.completed or poll.full_scan:
                    raise RuntimeError("Watermark-advance poll unexpectedly fell back to a full scan")
                watermark_polls.append({"received": poll.received, "checked_at": poll.checked_at})

            # Probe once at the now-advanced cutoff before introducing the new
            # item. This must exclude the unchanged control in the provider
            # response itself, not merely suppress a duplicate index update.
            viewer_token = auth_viewer(
                origin, os.environ["OZMA_MEDIA_QUALIFICATION_JELLYFIN_USERNAME"],
                os.environ["OZMA_MEDIA_QUALIFICATION_JELLYFIN_PASSWORD"],
            )
            adapter = JellyfinCatalogAdapter(
                origin, viewer_token, viewer_id,
                incremental_overlap_seconds=300, page_size=50, max_items=500,
            )
            before_selectivity_cursor = index.sync_state(
                "jellyfin", "qualification:jellyfin-delta",
            )["cursor"]
            selectivity_request_cutoff = (
                datetime.fromisoformat(before_selectivity_cursor.replace("Z", "+00:00"))
                - timedelta(seconds=300)
            )
            selectivity_poll = asyncio.run(
                adapter.sync_incremental(index, "qualification:jellyfin-delta"),
            )
            report["watermark_advance"] = {
                "poll_count": len(watermark_polls),
                "polls": watermark_polls,
                "cutoff_after_advancement": (
                    datetime.fromisoformat(index.sync_state(
                        "jellyfin", "qualification:jellyfin-delta",
                    )["cursor"].replace("Z", "+00:00")) - timedelta(seconds=300)
                ).isoformat(),
                "selectivity_request_cutoff": selectivity_request_cutoff.isoformat(),
                "cutoff_margin_past_control_timestamp_seconds": round(
                    (selectivity_request_cutoff - control_changed_at).total_seconds(), 3,
                ),
                "unchanged_control_selectivity_poll_received": selectivity_poll.received,
                "selectivity_poll_full_scan": selectivity_poll.full_scan,
            }
            if not selectivity_poll.completed or selectivity_poll.full_scan or selectivity_poll.received != 0:
                raise RuntimeError(
                    "Jellyfin did not exclude the unchanged control after the overlap cutoff advanced"
                )

            write_nfo(changed_dir, changed_title, changed_overview)
            download_sample(changed_path)
            report["new_item_discovery"] = "configured Jellyfin real-time library monitor"
            deadline = time.monotonic() + 90
            changed_item = None
            while time.monotonic() < deadline:
                matches = [item for item in viewer_items(origin, viewer_token, viewer_id, changed_title)
                           if item.get("Name") == changed_title]
                if len(matches) == 1:
                    changed_item = matches[0]
                    break
                time.sleep(2)
            if changed_item is None:
                raise RuntimeError("Jellyfin did not index the exact new sample")
            known_items["new"] = changed_item["Id"]

            delta = asyncio.run(adapter.sync_incremental(index, "qualification:jellyfin-delta"))
            new_record = index.get_catalog_item(
                "qualification:jellyfin-delta", "jellyfin", known_items["new"],
            )
            control_record = index.get_catalog_item(
                "qualification:jellyfin-delta", "jellyfin", known_items["control"],
            )
            if new_record is None or control_record is None:
                raise RuntimeError("incremental sync did not preserve both exact item records")
            metadata = new_record.get("metadata") or {}
            projected = metadata.get("Overview") == changed_overview
            report["delta"] = {
                "completed": delta.completed, "full_scan": delta.full_scan,
                "received": delta.received, "stale_marked": delta.stale_marked,
                "new_item_indexed": new_record is not None,
                "unchanged_control_retained": control_record is not None,
                "new_item_metadata_projected": projected,
                "full_scan_watermark_preserved": (
                    index.sync_state("jellyfin", "qualification:jellyfin-delta")["last_full_scan_at"]
                    == baseline_state["last_full_scan_at"]
                ),
            }
            report["indexed_item_revisions"] = [
                {
                    "provider_item_id": item.get("provider_item_id"),
                    "title": item.get("title"),
                    "date_created": (item.get("raw_reference") or {}).get("DateCreated"),
                    "date_last_saved": (item.get("raw_reference") or {}).get("DateLastSaved"),
                    "source_revision": item.get("source_revision"),
                }
                for item in (control_record, new_record)
            ]
            if not projected:
                report["qualification_error"] = "new_item_metadata_projection_failed"
                raise RuntimeError("the new item's Jellyfin NFO overview was not projected")
            if not delta.completed or delta.full_scan or delta.received != 1:
                report["qualification_error"] = "five_minute_delta_not_selective"
                raise RuntimeError(
                    f"five-minute delta did not exclude the old control: full_scan={delta.full_scan}, "
                    f"received={delta.received}"
                )
        finally:
            shutil.rmtree(temporary, ignore_errors=True)
    finally:
        cleanup: dict[str, object] = {}
        for role, title in (("control", control_title), ("new", changed_title)):
            matches = [item for item in admin_items(origin, admin_auth, title)
                       if item.get("Name") == title]
            if role not in known_items and len(matches) == 1:
                known_items[role] = matches[0]["Id"]
        for role, item_id in known_items.items():
            cleanup[f"{role}_delete_status"] = remove_exact_item(origin, admin_auth, item_id)
        for path in (control_dir, changed_dir):
            if path.exists():
                shutil.rmtree(path)
        cleanup["refresh_status"] = refresh_library(origin, admin_auth)
        time.sleep(2)
        cleanup["control_admin_matches"] = len(
            [item for item in admin_items(origin, admin_auth, control_title)
             if item.get("Name") == control_title]
        )
        cleanup["new_admin_matches"] = len(
            [item for item in admin_items(origin, admin_auth, changed_title)
             if item.get("Name") == changed_title]
        )
        cleanup["qualification_root_empty"] = not any(LIBRARY_ROOT.iterdir())
        report["cleanup"] = cleanup
        save_evidence(report)
    if not report["cleanup"].get("qualification_root_empty"):
        raise RuntimeError("Qualification root was not empty after cleanup")
    if report["cleanup"].get("control_admin_matches") or report["cleanup"].get("new_admin_matches"):
        raise RuntimeError("Temporary Jellyfin items remained visible after cleanup")
    evidence = save_evidence(report)
    print(json.dumps(report, indent=2))
    print(f"protected_evidence={evidence}")


if __name__ == "__main__":
    main()
