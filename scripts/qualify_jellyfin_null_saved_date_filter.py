#!/usr/bin/env python3
# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""Probe Jellyfin MinDateLastSaved behavior when an item omits DateLastSaved."""

from __future__ import annotations

from datetime import datetime, timedelta, timezone
import json
import os
from pathlib import Path
import shutil
import sys
import time

import requests

from qualify_jellyfin_delta_selectivity import (
    AUTH_SCHEME, LIBRARY_ROOT, SAMPLE_BYTES, SAMPLE_SHA256, SAMPLE_URL,
    admin_items, auth_viewer, download_sample, refresh_library, remove_exact_item,
)

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "controller"))
from jellyfin_catalog import _JELLYFIN_CATALOG_METADATA_FIELDS


def main() -> None:
    required = (
        "OZMA_JELLYFIN_URL", "OZMA_JELLYFIN_ADMIN_API_KEY", "OZMA_JELLYFIN_USER_ID",
        "OZMA_MEDIA_QUALIFICATION_JELLYFIN_USERNAME",
        "OZMA_MEDIA_QUALIFICATION_JELLYFIN_PASSWORD",
    )
    if any(not os.environ.get(key) for key in required):
        raise SystemExit("Load the private media qualification credentials before running.")
    origin = os.environ["OZMA_JELLYFIN_URL"].rstrip("/")
    user_id = os.environ["OZMA_JELLYFIN_USER_ID"]
    admin_auth = AUTH_SCHEME + f', Token="{os.environ["OZMA_JELLYFIN_ADMIN_API_KEY"]}"'
    viewer_token = auth_viewer(
        origin, os.environ["OZMA_MEDIA_QUALIFICATION_JELLYFIN_USERNAME"],
        os.environ["OZMA_MEDIA_QUALIFICATION_JELLYFIN_PASSWORD"],
    )
    if not LIBRARY_ROOT.is_dir() or any(LIBRARY_ROOT.iterdir()):
        raise SystemExit("The isolated Jellyfin qualification library must be empty.")

    title = f"Ozma Null Saved Date Filter {datetime.now(timezone.utc):%Y%m%d%H%M%S}"
    directory = LIBRARY_ROOT / title
    media = directory / f"{title}.mp4"
    item_id = None
    report: dict[str, object] = {
        "date": datetime.now().astimezone().date().isoformat(),
        "qualification": "Jellyfin MinDateLastSaved behavior with omitted DateLastSaved",
        "query_shape": "production JellyfinCatalogAdapter /Items parameters",
        "sample_bytes_expected": SAMPLE_BYTES,
        "sample_sha256_expected": SAMPLE_SHA256,
        "cleanup": {},
    }

    def query(cutoff: datetime | None, cutoff_field: str = "MinDateLastSaved") -> list[dict]:
        params = {
            "UserId": user_id, "Recursive": "true",
            "IncludeItemTypes": "Movie,Series,Episode",
            "Fields": "ProductionYear," + ",".join(_JELLYFIN_CATALOG_METADATA_FIELDS),
            "StartIndex": 0, "Limit": 50,
        }
        if cutoff is not None:
            params[cutoff_field] = cutoff.isoformat()
        response = requests.get(
            origin + "/Items",
            headers={"Authorization": AUTH_SCHEME + f', Token="{viewer_token}"'},
            params=params, timeout=20,
        )
        response.raise_for_status()
        rows = response.json().get("Items", [])
        return [row for row in rows if row.get("Name") == title]

    try:
        download_sample(media)
        report["refresh_status"] = refresh_library(origin, admin_auth)
        deadline = time.monotonic() + 90
        while time.monotonic() < deadline:
            matches = [row for row in admin_items(origin, admin_auth, title) if row.get("Name") == title]
            if len(matches) == 1:
                item_id = matches[0]["Id"]
                break
            time.sleep(2)
        if item_id is None:
            raise RuntimeError("Jellyfin did not index the exact filter probe item")
        detail = requests.get(
            origin + f"/Users/{user_id}/Items/{item_id}",
            headers={"Authorization": AUTH_SCHEME + f', Token="{viewer_token}"'},
            params={"Fields": "DateCreated,DateLastSaved"}, timeout=20,
        )
        detail.raise_for_status()
        created = datetime.fromisoformat(detail.json()["DateCreated"].replace("Z", "+00:00"))
        saved = detail.json().get("DateLastSaved")
        unfiltered = query(None)
        last_saved_before = query(created - timedelta(seconds=10))
        last_saved_after = query(created + timedelta(seconds=60))
        created_before = query(created - timedelta(seconds=10), "MinDateCreated")
        created_after = query(created + timedelta(seconds=60), "MinDateCreated")
        future = query(datetime.now(timezone.utc) + timedelta(days=30))
        future_created = query(
            datetime.now(timezone.utc) + timedelta(days=30), "MinDateCreated",
        )
        report.update({
            "provider_dates": {"date_created": created.isoformat(), "date_last_saved": saved},
            "unfiltered_matches": len(unfiltered),
            "min_date_last_saved_before_created_matches": len(last_saved_before),
            "min_date_last_saved_after_created_matches": len(last_saved_after),
            "min_date_created_before_created_matches": len(created_before),
            "min_date_created_after_created_matches": len(created_after),
            "min_date_created_future_matches": len(future_created),
            "future_cutoff_matches": len(future),
            "null_saved_date_excluded_by_created_plus_60_seconds": (
                saved is None and len(unfiltered) == 1 and len(last_saved_after) == 0
            ),
            "min_date_created_filter_honored": len(created_before) == 1 and len(future_created) == 0,
        })
    finally:
        cleanup: dict[str, object] = {}
        if item_id is None:
            matches = [row for row in admin_items(origin, admin_auth, title) if row.get("Name") == title]
            if len(matches) == 1:
                item_id = matches[0]["Id"]
        if item_id is not None:
            cleanup["item_delete_status"] = remove_exact_item(origin, admin_auth, item_id)
        if directory.exists():
            shutil.rmtree(directory)
        cleanup["refresh_status"] = refresh_library(origin, admin_auth)
        cleanup["admin_search_matches"] = len(
            [row for row in admin_items(origin, admin_auth, title) if row.get("Name") == title]
        )
        cleanup["qualification_root_empty"] = not any(LIBRARY_ROOT.iterdir())
        report["cleanup"] = cleanup

    if report["cleanup"].get("admin_search_matches") or not report["cleanup"].get("qualification_root_empty"):
        raise RuntimeError("Null-DateLastSaved probe cleanup did not verify empty")
    evidence_dir = Path.home() / ".config/ozma/media-qualification/evidence/jellyfin-delta-selectivity-2026-12-15"
    evidence_dir.mkdir(parents=True, exist_ok=True, mode=0o700)
    evidence = evidence_dir / "null-date-last-saved-filter.json"
    evidence.write_text(json.dumps(report, indent=2) + "\n")
    evidence.chmod(0o600)
    print(json.dumps(report, indent=2))
    print(f"protected_evidence={evidence}")


if __name__ == "__main__":
    main()
