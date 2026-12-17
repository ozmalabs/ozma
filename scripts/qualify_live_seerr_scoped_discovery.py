#!/usr/bin/env python3
# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""Qualify live Seerr identity discovery against one scoped Jellyfin viewer.

This is a read-only qualification: it searches Seerr, reads its media status,
and searches the linked viewer's Jellyfin catalog. It never submits a request.
"""

from __future__ import annotations

import asyncio
from datetime import datetime
import json
import os
from pathlib import Path
import stat
import sys

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT))

from controller.voice_seerr import Movie, Seerr
from scripts.qualify_jellyfin_delta_selectivity import AUTH_SCHEME, auth_viewer


TITLE = "Big Buck Bunny"
YEAR = "2008"
TMDB_ID = 10378


async def qualify() -> dict[str, object]:
    required = (
        "OZMA_JELLYFIN_URL", "OZMA_JELLYFIN_USER_ID",
        "OZMA_MEDIA_PRINCIPAL_SCOPE",
        "OZMA_MEDIA_QUALIFICATION_JELLYFIN_USERNAME",
        "OZMA_MEDIA_QUALIFICATION_JELLYFIN_PASSWORD",
        "OZMA_SEERR_URL", "OZMA_SEERR_API_KEY",
        "OZMA_MEDIA_QUALIFICATION_SEERR_USER_ID",
    )
    if any(not os.environ.get(key) for key in required):
        raise SystemExit("Load the private media qualification credentials first.")

    credential_file = Path.home() / ".config/ozma/media-qualification/credentials.env"
    if stat.S_IMODE(credential_file.stat().st_mode) != 0o600:
        raise RuntimeError("Qualification credentials must have mode 0600")

    seerr_user_id = int(os.environ["OZMA_MEDIA_QUALIFICATION_SEERR_USER_ID"])
    jellyfin_user_id = os.environ["OZMA_JELLYFIN_USER_ID"]
    seerr = Seerr(
        os.environ["OZMA_SEERR_URL"].rstrip("/") + "/",
        os.environ["OZMA_SEERR_API_KEY"],
        seerr_user_id,
    )
    movie = Movie(TMDB_ID, TITLE, YEAR)
    search_matches = await seerr.find(f"{TITLE} ({YEAR})")
    exact_matches = [
        item for item in search_matches
        if item.id == TMDB_ID and item.title == TITLE and item.year == YEAR
    ]
    if len(exact_matches) != 1:
        raise RuntimeError("Seerr did not return exactly one matching TMDB work")

    linked_user = await seerr.call("GET", f"/user/{seerr_user_id}")
    if str(linked_user.get("jellyfinUserId")) != jellyfin_user_id:
        raise RuntimeError("Seerr qualification user is not linked to the configured Jellyfin viewer")

    status, already_requested_or_available = await seerr.status(movie)
    origin = os.environ["OZMA_JELLYFIN_URL"].rstrip("/")
    token = auth_viewer(
        origin,
        os.environ["OZMA_MEDIA_QUALIFICATION_JELLYFIN_USERNAME"],
        os.environ["OZMA_MEDIA_QUALIFICATION_JELLYFIN_PASSWORD"],
    )
    import requests

    me = requests.get(
        origin + "/Users/Me",
        headers={"Authorization": AUTH_SCHEME + f', Token="{token}"'},
        timeout=20,
    )
    me.raise_for_status()
    if me.json().get("Id") != jellyfin_user_id:
        raise RuntimeError("Jellyfin credential is not bound to the configured viewer")
    viewer_search = requests.get(
        origin + f"/Users/{jellyfin_user_id}/Items",
        headers={"Authorization": AUTH_SCHEME + f', Token="{token}"'},
        params={
            "Recursive": "true", "SearchTerm": TITLE,
            "IncludeItemTypes": "Movie", "Limit": 20,
        },
        timeout=20,
    )
    viewer_search.raise_for_status()
    catalog_matches = viewer_search.json().get("Items", [])

    return {
        "checked_at": datetime.now().astimezone().isoformat(),
        "principal_scope": os.environ["OZMA_MEDIA_PRINCIPAL_SCOPE"],
        "seerr_search_exact_match_count": 1,
        "work_id": f"movie:tmdb:{TMDB_ID}",
        "title": TITLE,
        "year": YEAR,
        "seerr_user_linked_to_viewer": True,
        "seerr_media_status": status,
        "seerr_reports_existing_request_or_available_media": already_requested_or_available,
        "jellyfin_scoped_search_http": viewer_search.status_code,
        "jellyfin_viewer_matches": len(catalog_matches),
        "catalog_availability": "available" if catalog_matches else "unavailable",
        "request_submitted": False,
        "provider_modified": False,
    }


def main() -> int:
    report = asyncio.run(qualify())
    if report["seerr_reports_existing_request_or_available_media"]:
        raise RuntimeError("Seerr reports existing request or availability; refusing to assert unavailable")
    evidence_dir = Path.home() / ".config/ozma/media-qualification/evidence"
    evidence_dir.mkdir(parents=True, exist_ok=True, mode=0o700)
    evidence_path = evidence_dir / f"live-seerr-scoped-discovery-{datetime.now().astimezone():%Y-%m-%d}.json"
    evidence_path.write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
    evidence_path.chmod(0o600)
    print(json.dumps(report, indent=2))
    print(f"evidence: {evidence_path}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
