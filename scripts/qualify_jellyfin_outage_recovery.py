#!/usr/bin/env python3
# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""Simulate one isolated 503, then recover through a live Jellyfin full scan."""

from __future__ import annotations

import argparse
import asyncio
from datetime import datetime, timedelta, timezone
import json
import os
from pathlib import Path
import tempfile
import time
from urllib.parse import parse_qs

import httpx

from controller.jellyfin_auth import jellyfin_authorization_header
from controller.jellyfin_catalog import JellyfinCatalogAdapter, JellyfinCatalogError
from controller.media_index import MediaIndex, ProviderMediaItem


SCOPE = "qualification/outage-recovery"
SENTINEL_ID = "ozma-qualification-outage-recovery-sentinel"


class FailFirstRequestTransport(httpx.AsyncBaseTransport):
    """Return one controlled 503, then delegate requests to live Jellyfin."""

    def __init__(self) -> None:
        self.delegate = httpx.AsyncHTTPTransport(retries=0)
        self.calls = 0
        self.first_request: dict[str, object] | None = None
        self.recovery_first_request: dict[str, object] | None = None
        self.recovery_page_requests = 0

    async def handle_async_request(self, request: httpx.Request) -> httpx.Response:
        self.calls += 1
        query = parse_qs(request.url.query.decode("ascii", errors="ignore"))
        metadata = {
            "method": request.method,
            "path": request.url.path,
            "has_incremental_filter": "MinDateLastSaved" in query,
            "limit": int(query["Limit"][0]) if query.get("Limit") else None,
        }
        if self.calls == 1:
            self.first_request = metadata
            return httpx.Response(503, request=request)
        if self.recovery_first_request is None:
            self.recovery_first_request = metadata
        self.recovery_page_requests += 1
        return await self.delegate.handle_async_request(request)

    async def aclose(self) -> None:
        # The adapter creates and closes a client for each poll. Keep this
        # transport reusable across the failure and subsequent recovery poll.
        return None

    async def close_delegate(self) -> None:
        await self.delegate.aclose()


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
    transport = FailFirstRequestTransport()
    interval_seconds = 86_400

    try:
        with tempfile.TemporaryDirectory(prefix="ozma-jf-outage-recovery-") as temporary:
            index = MediaIndex(Path(temporary) / "qualification-index.sqlite")
            watermark = datetime.now(timezone.utc) - timedelta(minutes=5)
            index.sync(
                "jellyfin", SCOPE,
                [ProviderMediaItem(
                    provider="jellyfin", provider_item_id=SENTINEL_ID,
                    principal_scope=SCOPE, title="Qualification sentinel",
                    media_type="movie", source_revision="pre-outage",
                    raw_reference={"Id": SENTINEL_ID, "Type": "Movie"},
                    observed_at=watermark.isoformat(),
                )],
                cursor=watermark.isoformat(), completed=True, full_scan=True,
                checked_at=watermark,
            )
            adapter = JellyfinCatalogAdapter(
                base, token, user_id, page_size=200,
                full_scan_interval_seconds=interval_seconds,
                timeout_seconds=args.timeout, transport=transport,
            )

            outage_caught = False
            try:
                await adapter.sync_incremental(index, SCOPE)
            except JellyfinCatalogError:
                outage_caught = True
            unavailable_state = index.sync_state("jellyfin", SCOPE)
            unknown_sentinel = index.get_catalog_item(
                SCOPE, "jellyfin", SENTINEL_ID, include_stale=True,
            )
            if (
                not outage_caught
                or unavailable_state is None or unavailable_state["state"] != "unavailable"
                or unknown_sentinel is None or unknown_sentinel["freshness"] != "unknown"
            ):
                raise RuntimeError("The injected outage did not preserve the catalog as unknown.")

            started = time.perf_counter()
            recovered = await adapter.sync_incremental(index, SCOPE)
            recovery_elapsed = time.perf_counter() - started
            sentinel = index.get_catalog_item(
                SCOPE, "jellyfin", SENTINEL_ID, include_stale=True,
            )
            active_items = index.count_catalog_items(SCOPE, provider="jellyfin")
            if (
                not recovered.completed or not recovered.full_scan
                or recovered.received <= 0 or recovered.stale_marked != 1
                or sentinel is None or sentinel["freshness"] != "stale"
                or active_items != recovered.received
                or transport.first_request is None
                or transport.first_request["has_incremental_filter"] is not True
                or transport.recovery_first_request is None
                or transport.recovery_first_request["has_incremental_filter"] is not False
            ):
                raise RuntimeError("The live Jellyfin recovery scan did not reconcile the catalog.")

            return {
                "captured_at": datetime.now(timezone.utc).isoformat(),
                "scope": "Jellyfin administrator-visible catalog; temporary isolated index",
                "configured_viewer_items": "not measured by this admin-scope run",
                "page_size": 200,
                "full_scan_interval_seconds": interval_seconds,
                "first_request": transport.first_request,
                "injected_response_status": 503,
                "outage_caught": outage_caught,
                "state_after_outage": unavailable_state["state"],
                "cached_sentinel_after_outage": unknown_sentinel["freshness"],
                "recovery_first_request": transport.recovery_first_request,
                "recovery_page_requests": transport.recovery_page_requests,
                "recovery_full_scan_completed": recovered.full_scan and recovered.completed,
                "received_items": recovered.received,
                "fresh_indexed_items": active_items,
                "absent_sentinel_after_recovery": sentinel["freshness"],
                "stale_items_marked": recovered.stale_marked,
                "recovery_elapsed_seconds": round(recovery_elapsed, 3),
                "item_records_saved": False,
                "temporary_index_removed": True,
            }
    finally:
        await transport.close_delegate()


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
