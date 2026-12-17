#!/usr/bin/env python3
# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""Exercise the expired-watermark full scan against Jellyfin using a temp index."""

from __future__ import annotations

import argparse
import asyncio
from datetime import datetime, timedelta, timezone
import json
import os
from pathlib import Path
import tempfile
import time

import httpx

from controller.jellyfin_auth import jellyfin_authorization_header
from controller.jellyfin_catalog import JellyfinCatalogAdapter
from controller.media_index import MediaIndex, ProviderMediaItem


INTERVAL_SECONDS = 86_400
SCOPE = "qualification/full-scan-cadence"
SENTINEL_ID = "ozma-qualification-expired-watermark-sentinel"


async def choose_admin_user(base: str, token: str, timeout: float) -> str:
    async with httpx.AsyncClient(
        timeout=timeout, follow_redirects=False, trust_env=False,
        headers={"Authorization": jellyfin_authorization_header(token)},
    ) as client:
        response = await client.get(f"{base}/Users")
        response.raise_for_status()
        users = response.json()
        admins = [
            user for user in users
            if isinstance(user, dict)
            and user.get("Policy", {}).get("IsAdministrator") is True
            and isinstance(user.get("Id"), str)
        ]
        if not admins:
            raise RuntimeError("No Jellyfin administrator user is visible to the admin credential.")
        candidates = []
        for user in admins:
            page = await client.get(
                f"{base}/Items",
                params={
                    "UserId": user["Id"], "StartIndex": 0, "Limit": 1,
                    "Recursive": "true", "IncludeItemTypes": "Movie,Series,Episode",
                    "EnableUserData": "true",
                    "Fields": "ProductionYear,DateCreated,DateLastSaved,Overview",
                },
            )
            page.raise_for_status()
            total = page.json().get("TotalRecordCount")
            if type(total) is int and total >= 0:
                candidates.append((user["Id"], total))
        if not candidates:
            raise RuntimeError("Could not read an administrator catalog total.")
        return max(candidates, key=lambda item: item[1])[0]


async def run(args: argparse.Namespace) -> dict[str, object]:
    base = os.environ["OZMA_JELLYFIN_URL"].rstrip("/")
    token = os.environ["OZMA_JELLYFIN_ADMIN_API_KEY"]
    user_id = await choose_admin_user(base, token, args.timeout)
    interval = timedelta(seconds=INTERVAL_SECONDS)
    watermark_time = datetime.now(timezone.utc) - interval - timedelta(seconds=5)

    with tempfile.TemporaryDirectory(prefix="ozma-jf-full-scan-") as temporary:
        index = MediaIndex(Path(temporary) / "qualification-index.sqlite")
        index.sync(
            "jellyfin", SCOPE,
            [ProviderMediaItem(
                provider="jellyfin", provider_item_id=SENTINEL_ID,
                principal_scope=SCOPE, title="Qualification sentinel",
                media_type="movie", source_revision="expired-watermark",
                raw_reference={"Id": SENTINEL_ID, "Type": "Movie"},
                observed_at=watermark_time.isoformat(),
            )],
            cursor=watermark_time.isoformat(), completed=True, full_scan=True,
            checked_at=watermark_time,
        )
        adapter = JellyfinCatalogAdapter(
            base, token, user_id, page_size=200,
            full_scan_interval_seconds=INTERVAL_SECONDS,
            timeout_seconds=args.timeout,
        )
        started = time.perf_counter()
        result = await adapter.sync_incremental(index, SCOPE)
        elapsed = time.perf_counter() - started
        sentinel = index.get_catalog_item(SCOPE, "jellyfin", SENTINEL_ID, include_stale=True)
        active_items = index.count_catalog_items(SCOPE, provider="jellyfin")
        if (
            not result.completed or not result.full_scan
            or result.received <= 0 or result.stale_marked != 1
            or sentinel is None or sentinel["freshness"] != "stale"
            or active_items != result.received
        ):
            raise RuntimeError("Expired-watermark scan did not reconcile the complete catalog as expected.")
        return {
            "captured_at": datetime.now(timezone.utc).isoformat(),
            "scope": "Jellyfin administrator-visible catalog; temporary isolated index",
            "configured_viewer_items": "not measured by this admin-scope run",
            "page_size": 200,
            "interval_seconds": INTERVAL_SECONDS,
            "stored_full_scan_age_at_report_seconds": round(
                (datetime.now(timezone.utc) - watermark_time).total_seconds(), 3
            ),
            "full_scan_selected": result.full_scan,
            "full_scan_completed": result.completed,
            "received_items": result.received,
            "fresh_indexed_items": active_items,
            "absent_sentinel_marked_stale": sentinel["freshness"] == "stale",
            "stale_items_marked": result.stale_marked,
            "elapsed_seconds": round(elapsed, 3),
            "item_records_saved": False,
            "temporary_index_removed": True,
        }


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--timeout", type=float, default=30)
    parser.add_argument("--output", type=Path, required=True)
    args = parser.parse_args()
    if args.timeout <= 0:
        parser.error("timeout must be positive")
    report = asyncio.run(run(args))
    args.output.parent.mkdir(parents=True, exist_ok=True, mode=0o700)
    temporary = args.output.with_suffix(args.output.suffix + ".tmp")
    temporary.write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
    temporary.chmod(0o600)
    temporary.replace(args.output)
    print(json.dumps(report, indent=2))


if __name__ == "__main__":
    main()
