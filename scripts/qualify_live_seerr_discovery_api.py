#!/usr/bin/env python3
# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""Qualify the real Seerr discovery route against a live viewer-scoped catalog."""

from __future__ import annotations

from datetime import datetime
import json
import os
from pathlib import Path
import shutil
import stat
import sys
import tempfile
import asyncio

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT))
sys.path.insert(0, str(ROOT / "controller"))

from fastapi.testclient import TestClient

from api import build_app
from auth import AuthConfig, create_jwt
from controller.jellyfin_catalog import JellyfinCatalogAdapter
from controller.media_index import MediaIndex
from scenarios import ScenarioManager
from state import AppState
from transport import IdentityKeyPair
from controller.voice_terminal import VoiceConfig


TITLE = "Big Buck Bunny"
YEAR = "2008"
TMDB_ID = 10378


def qualify() -> dict[str, object]:
    required = (
        "OZMA_JELLYFIN_URL", "OZMA_JELLYFIN_API_KEY", "OZMA_JELLYFIN_USER_ID",
        "OZMA_MEDIA_PRINCIPAL_SCOPE", "OZMA_MEDIA_PRINCIPAL_USER_ID",
        "OZMA_SEERR_URL", "OZMA_SEERR_API_KEY",
        "OZMA_MEDIA_QUALIFICATION_SEERR_USER_ID",
    )
    if any(not os.environ.get(key) for key in required):
        raise SystemExit("Load the private Seerr/Jellyfin qualification credentials first.")
    credential_file = Path.home() / ".config/ozma/media-qualification/credentials.env"
    if stat.S_IMODE(credential_file.stat().st_mode) != 0o600:
        raise RuntimeError("Qualification credentials must have mode 0600")

    private_root = Path(tempfile.mkdtemp(prefix="ozma-live-discovery-"))
    private_root.chmod(0o700)
    index_path = private_root / "media.sqlite"
    principal_scope = os.environ["OZMA_MEDIA_PRINCIPAL_SCOPE"]
    principal_user_id = os.environ["OZMA_MEDIA_PRINCIPAL_USER_ID"]
    jellyfin_user_id = os.environ["OZMA_JELLYFIN_USER_ID"]
    seerr_user_id = int(os.environ["OZMA_MEDIA_QUALIFICATION_SEERR_USER_ID"])
    try:
        os.environ["OZMA_MEDIA_INDEX_PATH"] = str(index_path)
        adapter = JellyfinCatalogAdapter(
            os.environ["OZMA_JELLYFIN_URL"], os.environ["OZMA_JELLYFIN_API_KEY"],
            jellyfin_user_id,
        )
        index = MediaIndex(index_path)
        sync = asyncio.run(adapter.sync(index, principal_scope))
        if not sync.completed or not sync.full_scan:
            raise RuntimeError("Viewer-scoped Jellyfin catalog sync did not complete a full scan")

        voice_config = VoiceConfig.model_validate({
            "nemo_origin": "http://127.0.0.1:18030",
            "pending_movies": str(private_root / "movie-watches.sqlite"),
            "jellyfin": {
                "origin": os.environ["OZMA_JELLYFIN_URL"],
                "user_id": jellyfin_user_id,
                "display_socket": str(private_root / "unused-mpv.sock"),
            },
            "seerr": {
                "origin": os.environ["OZMA_SEERR_URL"], "user_id": seerr_user_id,
            },
        })
        os.environ.pop("OZMA_VOICE_CONFIG_PATH", None)
        os.environ.pop("OZMA_MOVIE_WATCH_PRINCIPAL_USER_ID", None)
        state = AppState()
        keypair = IdentityKeyPair.generate()
        app = build_app(
            state, ScenarioManager(private_root / "scenarios.json", state),
            auth_config=AuthConfig(enabled=True),
            jwt_keypair=keypair,
        )
        app.state.movie_watch_runtime = (voice_config, principal_user_id)
        token = create_jwt(keypair, ["read"], 300, subject=principal_user_id)
        with TestClient(app) as client:
            response = client.get(
                "/api/v1/media/discovery/seerr",
                params={"q": f"{TITLE} ({YEAR})"},
                headers={"Authorization": f"Bearer {token}"},
            )
        if response.status_code != 200:
            raise RuntimeError(f"Live controller Seerr discovery returned HTTP {response.status_code}")
        result = response.json()
        matches = [item for item in result.get("items", []) if item.get("work_id") == f"movie:tmdb:{TMDB_ID}"]
        if len(matches) != 1 or matches[0].get("availability") != "not_checked":
            raise RuntimeError("Controller discovery did not return the exact Seerr work")
        if result.get("catalog_projection") != "joined":
            raise RuntimeError("Controller discovery did not use the bound catalog projection")
        catalog_items = matches[0].get("catalog_items")
        if not isinstance(catalog_items, list):
            raise RuntimeError("Controller discovery returned a malformed catalog join")
        return {
            "checked_at": datetime.now().astimezone().isoformat(),
            "qualification": "real authenticated controller Seerr discovery with viewer-scoped Jellyfin index",
            "jellyfin_sync": {
                "completed": sync.completed, "full_scan": sync.full_scan,
                "items_received": sync.received,
            },
            "controller_route": {
                "http_status": response.status_code,
                "catalog_projection": result["catalog_projection"],
                "exact_work_match_count": len(matches),
                "work_id": matches[0]["work_id"],
                "title": matches[0]["title"],
                "availability": matches[0]["availability"],
                "viewer_catalog_matches": len(catalog_items),
            },
            "provider_modified": False,
        }
    finally:
        shutil.rmtree(private_root, ignore_errors=True)


def main() -> int:
    report = qualify()
    evidence = Path.home() / ".config/ozma/media-qualification/evidence"
    evidence.mkdir(parents=True, exist_ok=True, mode=0o700)
    path = evidence / f"live-seerr-discovery-api-{datetime.now().astimezone():%Y-%m-%d}.json"
    path.write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
    path.chmod(0o600)
    print(json.dumps(report, indent=2))
    print(f"evidence: {path}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
