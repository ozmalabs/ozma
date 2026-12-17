#!/usr/bin/env python3
# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""Verify scoped Jellyfin/Seerr test credentials and isolated sample cleanup."""

from __future__ import annotations

from datetime import datetime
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
    viewer_items,
)


def main() -> None:
    required = (
        "OZMA_JELLYFIN_URL", "OZMA_JELLYFIN_ADMIN_API_KEY", "OZMA_JELLYFIN_USER_ID",
        "OZMA_MEDIA_QUALIFICATION_JELLYFIN_USERNAME",
        "OZMA_MEDIA_QUALIFICATION_JELLYFIN_PASSWORD", "OZMA_SEERR_URL",
        "OZMA_SEERR_API_KEY", "OZMA_MEDIA_QUALIFICATION_SEERR_USER_ID",
    )
    if any(not os.environ.get(key) for key in required):
        raise SystemExit("Load the private media qualification credentials before running.")

    jellyfin = os.environ["OZMA_JELLYFIN_URL"].rstrip("/")
    seerr = os.environ["OZMA_SEERR_URL"].rstrip("/")
    viewer_id = os.environ["OZMA_JELLYFIN_USER_ID"]
    seerr_user_id = os.environ["OZMA_MEDIA_QUALIFICATION_SEERR_USER_ID"]
    admin_auth = AUTH_SCHEME + f', Token="{os.environ["OZMA_JELLYFIN_ADMIN_API_KEY"]}"'
    fixture = Path.home() / ".config/ozma/media-qualification/credentials.env"
    if fixture.stat().st_mode & 0o777 != 0o600:
        raise RuntimeError("Credential fixture permissions are not 0600")
    if not LIBRARY_ROOT.is_dir() or any(LIBRARY_ROOT.iterdir()):
        raise RuntimeError("Isolated qualification library must be empty")

    title = f"Ozma Credential Sample {datetime.now().astimezone():%Y%m%d%H%M%S}"
    directory = LIBRARY_ROOT / title
    media = directory / f"{title}.mp4"
    item_id = None
    report: dict[str, object] = {
        "date": datetime.now().astimezone().date().isoformat(),
        "qualification": "Jellyfin and Seerr test credentials plus isolated sample ingestion and cleanup",
        "sample_url": SAMPLE_URL,
        "sample_bytes_expected": SAMPLE_BYTES,
        "sample_sha256_expected": SAMPLE_SHA256,
        "credential_fixture_mode": "0o600",
        "cleanup": {},
    }
    try:
        viewer_token = auth_viewer(
            jellyfin,
            os.environ["OZMA_MEDIA_QUALIFICATION_JELLYFIN_USERNAME"],
            os.environ["OZMA_MEDIA_QUALIFICATION_JELLYFIN_PASSWORD"],
        )
        report["viewer_auth_status"] = 200
        me = requests.get(
            jellyfin + "/Users/Me",
            headers={"Authorization": AUTH_SCHEME + f', Token="{viewer_token}"'}, timeout=20,
        )
        me.raise_for_status()
        report["viewer_id_matches_fixture"] = me.json().get("Id") == viewer_id
        if not report["viewer_id_matches_fixture"]:
            raise RuntimeError("Authenticated Jellyfin viewer does not match fixture identity")

        seerr_headers = {"X-Api-Key": os.environ["OZMA_SEERR_API_KEY"]}
        status = requests.get(seerr + "/api/v1/status", headers=seerr_headers, timeout=20)
        status.raise_for_status()
        report["seerr_status"] = status.status_code
        user = requests.get(
            seerr + f"/api/v1/user/{seerr_user_id}", headers=seerr_headers, timeout=20,
        )
        user.raise_for_status()
        user_data = user.json()
        report["seerr_user_status"] = user.status_code
        report["seerr_user_id_matches_fixture"] = str(user_data.get("id")) == seerr_user_id
        report["seerr_user_linked_to_jellyfin_viewer"] = (
            str(user_data.get("jellyfinUserId")) == viewer_id
        )
        if not report["seerr_user_id_matches_fixture"] or not report["seerr_user_linked_to_jellyfin_viewer"]:
            raise RuntimeError("Seerr qualification account is not linked to the fixture Jellyfin viewer")

        download_sample(media)
        report["sample_bytes"] = media.stat().st_size
        report["sample_sha256"] = SAMPLE_SHA256
        report["library_refresh_status"] = refresh_library(jellyfin, admin_auth)
        deadline = time.monotonic() + 90
        while time.monotonic() < deadline:
            matches = [item for item in viewer_items(jellyfin, viewer_token, viewer_id, title)
                       if item.get("Name") == title]
            if len(matches) == 1:
                item_id = matches[0]["Id"]
                break
            time.sleep(2)
        if item_id is None:
            raise RuntimeError("Viewer did not see exactly one indexed qualification sample")
        report["viewer_search_matches"] = 1
    finally:
        cleanup: dict[str, object] = {}
        if item_id is None:
            matches = [item for item in admin_items(jellyfin, admin_auth, title)
                       if item.get("Name") == title]
            if len(matches) == 1:
                item_id = matches[0]["Id"]
        if item_id is not None:
            cleanup["item_delete_status"] = remove_exact_item(jellyfin, admin_auth, item_id)
        if directory.exists():
            shutil.rmtree(directory)
        cleanup["refresh_status"] = refresh_library(jellyfin, admin_auth)
        cleanup["admin_search_matches"] = len(
            [item for item in admin_items(jellyfin, admin_auth, title)
             if item.get("Name") == title]
        )
        cleanup["qualification_root_empty"] = not any(LIBRARY_ROOT.iterdir())
        cleanup["path_removed"] = not media.exists()
        report["cleanup"] = cleanup

    cleanup = report["cleanup"]
    if cleanup.get("admin_search_matches") != 0 or not cleanup.get("qualification_root_empty") or not cleanup.get("path_removed"):
        raise RuntimeError("Qualification sample cleanup did not verify empty")
    evidence_dir = Path.home() / ".config/ozma/media-qualification/evidence/jellyfin-seerr-test-media-2026-12-15"
    evidence_dir.mkdir(parents=True, exist_ok=True, mode=0o700)
    evidence = evidence_dir / "credential-and-sample-cleanup.json"
    evidence.write_text(json.dumps(report, indent=2) + "\n")
    evidence.chmod(0o600)
    print(json.dumps(report, indent=2))
    print(f"protected_evidence={evidence}")


if __name__ == "__main__":
    main()
