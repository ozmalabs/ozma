#!/usr/bin/env python3
# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""Check deployed Jellyfin metadata projection for an updated qualification item."""

from __future__ import annotations

import asyncio
from datetime import datetime, timezone
import json
import os
from pathlib import Path
import shutil
import sys
import tempfile
import time
import xml.etree.ElementTree as ET

import requests

from qualify_jellyfin_delta_selectivity import (
    AUTH_SCHEME, LIBRARY_ROOT, SAMPLE_SHA256, SAMPLE_URL, SAMPLE_BYTES,
    admin_items, auth_viewer, download_sample, refresh_library, remove_exact_item,
    viewer_items,
)

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "controller"))
from jellyfin_catalog import JellyfinCatalogAdapter
from media_index import MediaIndex


SCOPE = "qualification:jellyfin-metadata-projection"
TITLE = "Ozma Metadata Projection 2026-12-15"
OVERVIEW_BEFORE = "Initial NFO metadata for the isolated qualification item."
OVERVIEW_AFTER = "Updated NFO overview for changed-metadata projection qualification."


def write_nfo(directory: Path, overview: str) -> None:
    directory.mkdir(parents=True, exist_ok=True, mode=0o700)
    root = ET.Element("movie")
    ET.SubElement(root, "title").text = TITLE
    ET.SubElement(root, "year").text = "2026"
    ET.SubElement(root, "plot").text = overview
    path = directory / f"{TITLE}.nfo"
    ET.ElementTree(root).write(path, encoding="utf-8", xml_declaration=True)
    path.chmod(0o600)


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
        raise SystemExit("The isolated Jellyfin qualification library must be empty.")
    directory = LIBRARY_ROOT / TITLE
    media = directory / f"{TITLE}.mp4"
    overview = OVERVIEW_BEFORE
    item_id = None
    work = Path(tempfile.mkdtemp(prefix="ozma-jellyfin-metadata-"))
    work.chmod(0o700)
    report: dict[str, object] = {
        "date": datetime.now().astimezone().date().isoformat(),
        "qualification": "deployed Jellyfin changed-metadata projection",
        "sample_bytes": SAMPLE_BYTES,
        "sample_sha256": SAMPLE_SHA256,
        "adapter": "production JellyfinCatalogAdapter",
        "cleanup": {},
    }
    try:
        write_nfo(directory, overview)
        download_sample(media)
        report["initial_refresh_status"] = refresh_library(origin, admin_auth)
        deadline = time.monotonic() + 90
        item = None
        while time.monotonic() < deadline:
            matches = [row for row in viewer_items(origin, viewer_token, viewer_id, TITLE)
                       if row.get("Name") == TITLE]
            if len(matches) == 1:
                item = matches[0]
                break
            time.sleep(2)
        if item is None:
            raise RuntimeError("Jellyfin did not index the exact metadata sample")
        item_id = item["Id"]
        index = MediaIndex(work / "media-index.sqlite")
        adapter = JellyfinCatalogAdapter(
            origin, viewer_token, viewer_id,
            incremental_overlap_seconds=300, page_size=50, max_items=500,
        )
        baseline = asyncio.run(adapter.sync(index, SCOPE))
        if not baseline.completed or not baseline.full_scan or baseline.received != 1:
            raise RuntimeError("The metadata sample did not establish a one-item full baseline")
        catalog_before = index.get_catalog_item(SCOPE, "jellyfin", item_id)
        if catalog_before is None:
            raise RuntimeError("The baseline catalog item was not published")
        report["baseline"] = {
            "full_scan": baseline.full_scan,
            "received": baseline.received,
            "overview": (catalog_before.get("metadata") or {}).get("Overview"),
        }

        overview = OVERVIEW_AFTER
        write_nfo(directory, overview)
        refresh = requests.post(
            origin + f"/Items/{item_id}/Refresh",
            params={"MetadataRefreshMode": "FullRefresh", "ImageRefreshMode": "Default",
                    "ReplaceAllMetadata": "true"},
            headers={"Authorization": admin_auth}, timeout=20,
        )
        if refresh.status_code not in {200, 202, 204}:
            raise RuntimeError(f"Jellyfin item metadata refresh failed: HTTP {refresh.status_code}")
        deadline = time.monotonic() + 90
        server_overview = None
        while time.monotonic() < deadline:
            response = requests.get(
                origin + f"/Users/{viewer_id}/Items/{item_id}",
                params={"Fields": "Overview"},
                headers={"Authorization": AUTH_SCHEME + f', Token="{viewer_token}"'}, timeout=20,
            )
            response.raise_for_status()
            server_overview = response.json().get("Overview")
            if server_overview == overview:
                break
            time.sleep(2)
        report["server_readback"] = {
            "item_refresh_status": refresh.status_code,
            "overview_matches_update": server_overview == overview,
        }
        if server_overview != overview:
            raise RuntimeError("Jellyfin did not expose the updated NFO overview")
        updated = asyncio.run(adapter.sync_incremental(index, SCOPE))
        catalog_after = index.get_catalog_item(SCOPE, "jellyfin", item_id)
        projected = (
            catalog_after is not None
            and (catalog_after.get("metadata") or {}).get("Overview") == overview
        )
        report["delta"] = {
            "completed": updated.completed,
            "full_scan": updated.full_scan,
            "received": updated.received,
            "stale_marked": updated.stale_marked,
            "updated_overview_projected": projected,
            "source_revision_changed": (
                catalog_after is not None
                and catalog_after.get("source_revision") != catalog_before.get("source_revision")
            ),
        }
        revision_changed = report["delta"]["source_revision_changed"]
        if (
            not updated.completed or updated.full_scan or updated.received != 1
            or not projected or not revision_changed
        ):
            raise RuntimeError("The production delta did not project metadata and advance its revision")
    finally:
        cleanup: dict[str, object] = {}
        if item_id is None:
            matches = [row for row in admin_items(origin, admin_auth, TITLE)
                       if row.get("Name") == TITLE]
            if len(matches) == 1:
                item_id = matches[0]["Id"]
        if item_id is not None:
            cleanup["exact_item_delete_status"] = remove_exact_item(origin, admin_auth, item_id)
        if directory.exists():
            shutil.rmtree(directory)
        refresh_status = refresh_library(origin, admin_auth)
        cleanup["refresh_status"] = refresh_status
        cleanup["admin_matches"] = len(
            [row for row in admin_items(origin, admin_auth, TITLE) if row.get("Name") == TITLE]
        )
        cleanup["qualification_root_empty"] = not any(LIBRARY_ROOT.iterdir())
        report["cleanup"] = cleanup
        shutil.rmtree(work, ignore_errors=True)
    if report["cleanup"].get("admin_matches") or not report["cleanup"].get("qualification_root_empty"):
        raise RuntimeError("Changed-metadata qualification cleanup did not verify empty")
    evidence_dir = Path.home() / ".config/ozma/media-qualification/evidence/jellyfin-delta-selectivity-2026-12-15"
    evidence_dir.mkdir(parents=True, exist_ok=True, mode=0o700)
    evidence = evidence_dir / "changed-metadata-projection.json"
    evidence.write_text(json.dumps(report, indent=2) + "\n")
    evidence.chmod(0o600)
    print(json.dumps(report, indent=2))
    print(f"protected_evidence={evidence}")


if __name__ == "__main__":
    main()
