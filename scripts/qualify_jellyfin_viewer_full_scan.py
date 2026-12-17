#!/usr/bin/env python3
# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""Qualify an expired-watermark full scan for the dedicated Jellyfin viewer."""

from __future__ import annotations

import argparse
import asyncio
from datetime import datetime, timedelta, timezone
import json
import os
from pathlib import Path
import shutil
import tempfile
import time
from urllib.parse import parse_qs

import httpx

from controller.jellyfin_catalog import JellyfinCatalogAdapter
from controller.media_index import MediaIndex, ProviderMediaItem
from qualify_jellyfin_delta_selectivity import (
    AUTH_SCHEME, LIBRARY_ROOT, admin_items, auth_viewer, download_sample,
    refresh_library, remove_exact_item, viewer_items, write_nfo,
)


INTERVAL_SECONDS = 86_400
SCOPE = "qualification:jellyfin-viewer-full-scan"
TITLE = "Ozma Viewer Full Scan 2026-12-16"
SENTINEL_ID = "ozma-qualification-viewer-full-scan-sentinel"


class FailFirstRequestTransport(httpx.AsyncBaseTransport):
    """Inject one 503 into the scoped delta poll, then use live Jellyfin."""

    def __init__(self) -> None:
        self.delegate = httpx.AsyncHTTPTransport(retries=0)
        self.calls = 0
        self.first_request_had_delta_filter = False
        self.recovery_request_had_delta_filter: bool | None = None
        self.recovery_page_requests = 0

    async def handle_async_request(self, request: httpx.Request) -> httpx.Response:
        self.calls += 1
        query = parse_qs(request.url.query.decode("ascii", errors="ignore"))
        has_delta_filter = "MinDateLastSaved" in query
        if self.calls == 1:
            self.first_request_had_delta_filter = has_delta_filter
            return httpx.Response(503, request=request)
        if self.recovery_request_had_delta_filter is None:
            self.recovery_request_had_delta_filter = has_delta_filter
        self.recovery_page_requests += 1
        return await self.delegate.handle_async_request(request)

    async def aclose(self) -> None:
        # The same transport serves the injected outage and recovery poll.
        return None

    async def close_delegate(self) -> None:
        await self.delegate.aclose()


def save_report(path: Path, report: dict[str, object]) -> None:
    path.parent.mkdir(parents=True, exist_ok=True, mode=0o700)
    temporary = path.with_suffix(path.suffix + ".tmp")
    temporary.write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
    temporary.chmod(0o600)
    temporary.replace(path)


def run(args: argparse.Namespace) -> dict[str, object]:
    required = (
        "OZMA_JELLYFIN_URL", "OZMA_JELLYFIN_ADMIN_API_KEY", "OZMA_JELLYFIN_USER_ID",
        "OZMA_MEDIA_QUALIFICATION_JELLYFIN_USERNAME",
        "OZMA_MEDIA_QUALIFICATION_JELLYFIN_PASSWORD",
    )
    if any(not os.environ.get(name) for name in required):
        raise RuntimeError("Load the private Jellyfin qualification credentials first.")
    origin = os.environ["OZMA_JELLYFIN_URL"].rstrip("/")
    admin_auth = AUTH_SCHEME + f', Token="{os.environ["OZMA_JELLYFIN_ADMIN_API_KEY"]}"'
    viewer_id = os.environ["OZMA_JELLYFIN_USER_ID"]
    viewer_token = auth_viewer(
        origin, os.environ["OZMA_MEDIA_QUALIFICATION_JELLYFIN_USERNAME"],
        os.environ["OZMA_MEDIA_QUALIFICATION_JELLYFIN_PASSWORD"],
    )
    if not LIBRARY_ROOT.is_dir() or any(LIBRARY_ROOT.iterdir()):
        raise RuntimeError("The isolated Jellyfin qualification library must be empty.")

    item_directory = LIBRARY_ROOT / TITLE
    item_path = item_directory / f"{TITLE}.mp4"
    item_id: str | None = None
    cleanup: dict[str, object] = {}
    report: dict[str, object] = {
        "captured_at": datetime.now(timezone.utc).isoformat(),
        "scope": "dedicated Jellyfin qualification viewer and isolated library",
        "page_size": 200,
        "full_scan_interval_seconds": INTERVAL_SECONDS,
        "item_records_saved": False,
        "temporary_index_removed": False,
        "passed": False,
    }
    failure: str | None = None
    phase = "stage_sample"
    try:
        write_nfo(item_directory, TITLE, "Sanitized viewer full-scan sample.")
        download_sample(item_path)
        report["library_refresh_status"] = refresh_library(origin, admin_auth)
        deadline = time.monotonic() + args.viewer_timeout
        match = None
        while time.monotonic() < deadline:
            matches = [
                item for item in viewer_items(origin, viewer_token, viewer_id, TITLE)
                if item.get("Name") == TITLE
            ]
            if len(matches) == 1:
                match = matches[0]
                break
            if len(matches) > 1:
                raise RuntimeError("The isolated sample produced duplicate viewer matches.")
            time.sleep(2)
        if match is None:
            raise RuntimeError("The dedicated viewer did not receive the isolated sample.")
        item_id = match.get("Id")
        if not isinstance(item_id, str) or not item_id:
            raise RuntimeError("The viewer sample had no provider item ID.")

        with tempfile.TemporaryDirectory(prefix="ozma-jf-viewer-full-scan-") as temporary:
            temporary_root = Path(temporary)
            index = MediaIndex(temporary_root / "viewer-index.sqlite")
            watermark = datetime.now(timezone.utc) - timedelta(
                seconds=INTERVAL_SECONDS + 5,
            )
            index.sync(
                "jellyfin", SCOPE,
                [ProviderMediaItem(
                    provider="jellyfin", provider_item_id=SENTINEL_ID,
                    principal_scope=SCOPE, title="Absent viewer sentinel",
                    media_type="movie", source_revision="expired-watermark",
                    raw_reference={"Id": SENTINEL_ID, "Type": "Movie"},
                    observed_at=watermark.isoformat(),
                )],
                cursor=watermark.isoformat(), completed=True, full_scan=True,
                checked_at=watermark,
            )
            adapter = JellyfinCatalogAdapter(
                origin, viewer_token, viewer_id, page_size=200,
                full_scan_interval_seconds=INTERVAL_SECONDS,
            )
            phase = "expired_watermark_full_scan"
            started = time.perf_counter()
            result = asyncio.run(adapter.sync_incremental(index, SCOPE))
            elapsed = time.perf_counter() - started
            sample = index.get_catalog_item(SCOPE, "jellyfin", item_id)
            sentinel = index.get_catalog_item(
                SCOPE, "jellyfin", SENTINEL_ID, include_stale=True,
            )
            fresh_count = index.count_catalog_items(SCOPE, provider="jellyfin")
            if (
                not result.completed or not result.full_scan or result.received != 1
                or result.stale_marked != 1 or sample is None
                or sentinel is None or sentinel["freshness"] != "stale"
                or fresh_count != 1
            ):
                raise RuntimeError("Viewer-scoped full scan did not reconcile the exact one-item fixture.")
            report.update({
                "viewer_items_received": result.received,
                "full_scan_selected": result.full_scan,
                "full_scan_completed": result.completed,
                "fresh_viewer_items": fresh_count,
                "absent_sentinel_marked_stale": sentinel["freshness"] == "stale",
                "stale_items_marked": result.stale_marked,
                "elapsed_seconds": round(elapsed, 3),
                "temporary_index_removed": True,
                "passed": True,
            })

            # Reintroduce one local sentinel without resetting the full-scan
            # watermark, then fail an incremental poll and recover via the
            # live viewer-scoped full scan.
            state = index.sync_state("jellyfin", SCOPE)
            assert state is not None and state["cursor"]
            sentinel_time = datetime.now(timezone.utc)
            index.sync(
                "jellyfin", SCOPE,
                [ProviderMediaItem(
                    provider="jellyfin", provider_item_id=SENTINEL_ID,
                    principal_scope=SCOPE, title="Absent viewer sentinel",
                    media_type="movie", source_revision="pre-outage",
                    raw_reference={"Id": SENTINEL_ID, "Type": "Movie"},
                    observed_at=sentinel_time.isoformat(),
                )],
                cursor=state["cursor"], completed=True, full_scan=False,
                checked_at=sentinel_time,
            )
            fail_once = FailFirstRequestTransport()
            recovery_adapter = JellyfinCatalogAdapter(
                origin, viewer_token, viewer_id, page_size=200,
                full_scan_interval_seconds=INTERVAL_SECONDS,
                transport=fail_once,
            )
            outage_caught = False
            phase = "injected_incremental_outage"
            try:
                asyncio.run(recovery_adapter.sync_incremental(index, SCOPE))
            except Exception as exc:
                from controller.jellyfin_catalog import JellyfinCatalogError
                if not isinstance(exc, JellyfinCatalogError):
                    raise
                outage_caught = True
            unknown_state = index.sync_state("jellyfin", SCOPE)
            unknown_sample = index.get_catalog_item(
                SCOPE, "jellyfin", item_id, include_stale=True,
            )
            unknown_sentinel = index.get_catalog_item(
                SCOPE, "jellyfin", SENTINEL_ID, include_stale=True,
            )
            if (
                not outage_caught or unknown_state is None
                or unknown_state["state"] != "unavailable"
                or unknown_sample is None or unknown_sample["freshness"] != "unknown"
                or unknown_sentinel is None or unknown_sentinel["freshness"] != "unknown"
                or not fail_once.first_request_had_delta_filter
            ):
                raise RuntimeError("Viewer-scoped outage did not preserve both rows as unknown.")

            async def recover_live_catalog():
                recovery_started = time.perf_counter()
                try:
                    recovered_result = await recovery_adapter.sync_incremental(index, SCOPE)
                    return recovered_result, time.perf_counter() - recovery_started
                finally:
                    await fail_once.close_delegate()

            phase = "live_viewer_recovery"
            recovered, recovery_elapsed = asyncio.run(recover_live_catalog())
            recovered_sample = index.get_catalog_item(SCOPE, "jellyfin", item_id)
            recovered_sentinel = index.get_catalog_item(
                SCOPE, "jellyfin", SENTINEL_ID, include_stale=True,
            )
            recovered_count = index.count_catalog_items(SCOPE, provider="jellyfin")
            if (
                not recovered.completed or not recovered.full_scan
                or recovered.received != 1 or recovered.stale_marked != 1
                or recovered_sample is None or recovered_sample["freshness"] != "fresh"
                or recovered_sentinel is None or recovered_sentinel["freshness"] != "stale"
                or recovered_count != 1 or fail_once.recovery_request_had_delta_filter is not False
            ):
                raise RuntimeError("Viewer-scoped live outage recovery did not reconcile one item.")
            report.update({
                "viewer_outage": {
                    "injected_status": 503,
                    "first_request_had_delta_filter": fail_once.first_request_had_delta_filter,
                    "caught": outage_caught,
                    "state_after_outage": unknown_state["state"],
                    "sample_after_outage": unknown_sample["freshness"],
                    "sentinel_after_outage": unknown_sentinel["freshness"],
                    "recovery_request_had_delta_filter": fail_once.recovery_request_had_delta_filter,
                    "recovery_page_requests": fail_once.recovery_page_requests,
                    "full_scan_completed": recovered.completed and recovered.full_scan,
                    "received_items": recovered.received,
                    "fresh_items": recovered_count,
                    "sentinel_after_recovery": recovered_sentinel["freshness"],
                    "recovery_elapsed_seconds": round(recovery_elapsed, 3),
                },
            })
            phase = "temporary_index_cleanup"
        report["cleanup"] = cleanup
    except Exception as exc:
        failure = type(exc).__name__
        report["failure_type"] = failure
        report["failure_phase"] = phase
        report["passed"] = False
    finally:
        try:
            if item_id is None:
                matches = [item for item in admin_items(origin, admin_auth, TITLE)
                           if item.get("Name") == TITLE]
                if len(matches) == 1 and isinstance(matches[0].get("Id"), str):
                    item_id = matches[0]["Id"]
            if item_id is not None:
                cleanup["item_delete_status"] = remove_exact_item(origin, admin_auth, item_id)
            if item_directory.exists():
                shutil.rmtree(item_directory)
            cleanup["refresh_status"] = refresh_library(origin, admin_auth)
            time.sleep(2)
            cleanup["admin_matches_after_cleanup"] = len([
                item for item in admin_items(origin, admin_auth, TITLE)
                if item.get("Name") == TITLE
            ])
            cleanup["qualification_root_empty"] = not any(LIBRARY_ROOT.iterdir())
        except Exception as exc:
            cleanup["cleanup_error_type"] = type(exc).__name__
        report["cleanup"] = cleanup
        report["item_records_saved"] = False
        if (
            report.get("passed") is True
            and not cleanup.get("admin_matches_after_cleanup")
            and cleanup.get("qualification_root_empty") is True
            and "cleanup_error_type" not in cleanup
        ):
            report["cleanup_verified"] = True
        else:
            report["cleanup_verified"] = False
            report["passed"] = False
        save_report(args.output, report)

    if report["passed"] is not True:
        raise SystemExit(f"viewer full-scan qualification failed ({failure or 'cleanup'})")
    print(json.dumps(report, indent=2))


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--viewer-timeout", type=float, default=120)
    parser.add_argument("--output", type=Path, required=True)
    args = parser.parse_args()
    if args.viewer_timeout <= 0:
        parser.error("viewer timeout must be positive")
    run(args)


if __name__ == "__main__":
    main()
