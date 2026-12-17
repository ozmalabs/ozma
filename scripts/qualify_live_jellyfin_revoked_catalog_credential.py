#!/usr/bin/env python3
# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""Verify a revoked Jellyfin viewer token preserves indexed rows as unknown."""

from __future__ import annotations

import asyncio
import atexit
from datetime import datetime, timezone
import json
import os
from pathlib import Path
import secrets
import stat
import sys
import tempfile

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT))

import requests

from controller.jellyfin_catalog import JellyfinCatalogAdapter, JellyfinCatalogError
from controller.media_index import MediaIndex, ProviderMediaItem
from scripts.qualify_jellyfin_delta_selectivity import AUTH_SCHEME, auth_viewer


def main() -> int:
    required = (
        "OZMA_JELLYFIN_URL", "OZMA_JELLYFIN_USER_ID",
        "OZMA_MEDIA_QUALIFICATION_JELLYFIN_USERNAME",
        "OZMA_MEDIA_QUALIFICATION_JELLYFIN_PASSWORD",
    )
    if any(not os.environ.get(key) for key in required):
        raise SystemExit("Load the private media qualification credentials first.")

    credential_file = Path.home() / ".config/ozma/media-qualification/credentials.env"
    if stat.S_IMODE(credential_file.stat().st_mode) != 0o600:
        raise RuntimeError("Qualification credentials must have mode 0600")

    origin = os.environ["OZMA_JELLYFIN_URL"].rstrip("/")
    user_id = os.environ["OZMA_JELLYFIN_USER_ID"]
    token = auth_viewer(
        origin,
        os.environ["OZMA_MEDIA_QUALIFICATION_JELLYFIN_USERNAME"],
        os.environ["OZMA_MEDIA_QUALIFICATION_JELLYFIN_PASSWORD"],
    )
    headers = {"Authorization": AUTH_SCHEME + f', Token="{token}"'}
    logout_confirmed = [False]

    def cleanup_token() -> None:
        if logout_confirmed[0]:
            return
        try:
            response = requests.post(origin + "/Sessions/Logout", headers=headers, timeout=20)
            logout_confirmed[0] = response.status_code in {200, 204}
        except requests.RequestException:
            pass

    atexit.register(cleanup_token)
    me = requests.get(origin + "/Users/Me", headers=headers, timeout=20)
    me.raise_for_status()
    if me.json().get("Id") != user_id:
        raise RuntimeError("Fresh Jellyfin token is not bound to the qualification viewer")

    scope = "qualification:revocation:" + secrets.token_hex(8)
    now = datetime.now(timezone.utc)
    with tempfile.TemporaryDirectory(prefix="ozma-jellyfin-revocation-") as temp:
        root = Path(temp)
        root.chmod(0o700)
        index = MediaIndex(root / "catalog.sqlite")
        generation = secrets.token_urlsafe(18)
        index.begin_scan("jellyfin", scope, generation, 1, started_at=now)
        index.stage_scan_page(
            "jellyfin", scope, generation,
            [ProviderMediaItem(
                provider="jellyfin", provider_item_id="synthetic-revocation-sentinel",
                principal_scope=scope, title="Revocation Sentinel", media_type="movie",
                source_revision="synthetic-revocation-fixture", raw_reference={"fixture": True},
            )],
        )
        index.publish_scan("jellyfin", scope, generation, cursor=now.isoformat(), checked_at=now)
        baseline = index.search(scope, "Revocation Sentinel", provider="jellyfin", include_stale=True)
        if len(baseline) != 1 or baseline[0].get("freshness") != "fresh":
            raise RuntimeError("Synthetic baseline row did not publish as fresh")

        logout = requests.post(
            origin + "/Sessions/Logout", headers=headers, timeout=20,
        )
        if logout.status_code not in {200, 204}:
            raise RuntimeError(f"Jellyfin token logout returned HTTP {logout.status_code}")
        logout_confirmed[0] = True
        after_logout = requests.get(origin + "/Users/Me", headers=headers, timeout=20)
        if after_logout.status_code not in {401, 403}:
            raise RuntimeError("Logged-out token was not rejected by Jellyfin")

        adapter = JellyfinCatalogAdapter(origin, token, user_id, page_size=50, max_items=500)
        try:
            asyncio.run(adapter.sync(index, scope))
        except JellyfinCatalogError:
            pass
        else:
            raise RuntimeError("Catalog sync unexpectedly accepted a logged-out token")

        state = index.sync_state("jellyfin", scope)
        retained = index.search(scope, "Revocation Sentinel", provider="jellyfin", include_stale=True)
        if (
            state is None or state.get("state") != "revoked"
            or len(retained) != 1 or retained[0].get("freshness") != "unknown"
        ):
            raise RuntimeError("Revoked sync did not preserve the row as unknown")

        report = {
            "checked_at": datetime.now().astimezone().isoformat(),
            "viewer_token_was_freshly_issued": True,
            "viewer_identity_verified": True,
            "token_logout_http": logout.status_code,
            "logged_out_token_rejected_http": after_logout.status_code,
            "sync_state_after_rejection": state["state"],
            "synthetic_rows_before_rejection": len(baseline),
            "synthetic_rows_after_rejection": len(retained),
            "retained_row_freshness": retained[0]["freshness"],
            "provider_catalog_modified": False,
            "temporary_index_removed": True,
        }

    evidence_dir = Path.home() / ".config/ozma/media-qualification/evidence"
    evidence_dir.mkdir(parents=True, exist_ok=True, mode=0o700)
    evidence_path = evidence_dir / f"live-jellyfin-revoked-catalog-credential-{datetime.now().astimezone():%Y-%m-%d}.json"
    evidence_path.write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
    evidence_path.chmod(0o600)
    print(json.dumps(report, indent=2))
    print(f"evidence: {evidence_path}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
