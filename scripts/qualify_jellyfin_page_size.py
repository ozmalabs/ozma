#!/usr/bin/env python3
"""Measure complete read-only Jellyfin catalog pagination without saving items."""

from __future__ import annotations

import argparse
import asyncio
from datetime import datetime, timezone
import hashlib
import json
import os
from pathlib import Path
import statistics
import time

import httpx

from controller.jellyfin_auth import jellyfin_authorization_header


FIELDS = (
    "ProductionYear,DateCreated,DateLastSaved,Overview,Genres,Tags,Studios,People,"
    "ImageTags,BackdropImageTags,OriginalTitle,SortName,OfficialRating,"
    "CommunityRating,PremiereDate,RunTimeTicks,ProviderIds,UserData,IndexNumber,"
    "ParentIndexNumber,SeriesId,SeasonId,SeriesName,SeasonName,ParentId"
)


async def survey_page_size(
    client: httpx.AsyncClient,
    origin: str,
    user_id: str,
    page_size: int,
    *,
    delay_seconds: float,
    body_limit: int,
) -> dict[str, object]:
    start = 0
    total: int | None = None
    seen: set[str] = set()
    byte_lengths: list[int] = []
    durations_ms: list[float] = []
    short_pages = 0

    while total is None or start < total:
        params = {
            "UserId": user_id,
            "Recursive": "true",
            "IncludeItemTypes": "Movie,Series,Episode",
            "EnableUserData": "true",
            "Fields": FIELDS,
            "StartIndex": start,
            "Limit": page_size,
        }
        started = time.perf_counter()
        response = await client.get(f"{origin}/Items", params=params)
        elapsed_ms = (time.perf_counter() - started) * 1000
        response.raise_for_status()
        body = response.content
        if len(body) > body_limit:
            raise RuntimeError(
                f"page size {page_size} at offset {start} was {len(body)} bytes; "
                f"cap is {body_limit} bytes"
            )
        document = response.json()
        items = document.get("Items") if isinstance(document, dict) else None
        reported_total = document.get("TotalRecordCount") if isinstance(document, dict) else None
        if not isinstance(items, list) or type(reported_total) is not int or reported_total < 0:
            raise RuntimeError(f"malformed catalog page at offset {start}")
        if total is None:
            total = reported_total
        elif reported_total != total:
            raise RuntimeError("catalog total changed during pagination")
        if len(items) > page_size or (start < total and not items):
            raise RuntimeError(f"inconsistent page at offset {start}")
        if start + len(items) < total and len(items) != page_size:
            short_pages += 1
            raise RuntimeError(f"short page before end of catalog at offset {start}")
        for item in items:
            item_id = item.get("Id") if isinstance(item, dict) else None
            if not isinstance(item_id, str) or not item_id:
                raise RuntimeError(f"catalog item has no valid ID at offset {start}")
            if item_id in seen:
                raise RuntimeError("duplicate item ID across catalog pages")
            seen.add(item_id)
        byte_lengths.append(len(body))
        durations_ms.append(elapsed_ms)
        start += len(items)
        if delay_seconds and start < total:
            await asyncio.sleep(delay_seconds)

    assert total is not None
    if start != total or len(seen) != total:
        raise RuntimeError(f"pagination returned {start} unique items; provider reported {total}")
    return {
        "page_size": page_size,
        "reported_items": total,
        "received_items": start,
        "unique_ids": len(seen),
        "pages": len(byte_lengths),
        "max_body_bytes": max(byte_lengths, default=0),
        "median_body_bytes": int(statistics.median(byte_lengths)) if byte_lengths else 0,
        "max_page_ms": round(max(durations_ms, default=0), 2),
        "median_page_ms": round(statistics.median(durations_ms), 2) if durations_ms else 0,
        "short_pages_before_end": short_pages,
        "all_pages_under_body_limit": all(length <= body_limit for length in byte_lengths),
    }


async def run(args: argparse.Namespace) -> dict[str, object]:
    base = os.environ["OZMA_JELLYFIN_URL"].rstrip("/")
    token = os.environ["OZMA_JELLYFIN_ADMIN_API_KEY"]
    headers = {"Authorization": jellyfin_authorization_header(token)}
    async with httpx.AsyncClient(
        timeout=args.timeout,
        follow_redirects=False,
        trust_env=False,
        headers=headers,
    ) as client:
        users_response = await client.get(f"{base}/Users")
        users_response.raise_for_status()
        users = users_response.json()
        admins = [
            user for user in users
            if isinstance(user, dict)
            and user.get("Policy", {}).get("IsAdministrator") is True
            and isinstance(user.get("Id"), str)
        ]
        if not admins:
            raise RuntimeError("the admin credential returned no administrator user")

        candidates: list[tuple[str, int]] = []
        for admin in admins:
            response = await client.get(
                f"{base}/Items",
                params={
                    "UserId": admin["Id"], "StartIndex": 0, "Limit": 1,
                    "Recursive": "true", "IncludeItemTypes": "Movie,Series,Episode",
                    "EnableUserData": "true", "Fields": FIELDS,
                },
            )
            response.raise_for_status()
            total = response.json().get("TotalRecordCount")
            if type(total) is int and total >= 0:
                candidates.append((admin["Id"], total))
        if not candidates:
            raise RuntimeError("administrator catalog totals could not be read")
        user_id, initial_total = max(candidates, key=lambda candidate: candidate[1])

        results = []
        for page_size in args.page_sizes:
            result = await survey_page_size(
                client, base, user_id, page_size,
                delay_seconds=args.delay_seconds,
                body_limit=args.body_limit,
            )
            if result["reported_items"] != initial_total:
                raise RuntimeError("catalog total changed between page-size runs")
            results.append(result)
        return {
            "captured_at": datetime.now(timezone.utc).isoformat(),
            "scope": "Jellyfin administrator-visible catalog; configured qualification viewer remains separate",
            "total_visible_items": initial_total,
            "fields": FIELDS,
            "page_sizes": results,
            "delay_between_pages_seconds": args.delay_seconds,
            "page_body_limit_bytes": args.body_limit,
            "item_records_saved": False,
            "credentials_saved": False,
        }


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--page-sizes", nargs="+", type=int, default=[100, 200, 500, 1000])
    parser.add_argument("--delay-seconds", type=float, default=0.1)
    parser.add_argument("--body-limit", type=int, default=4 * 1024 * 1024)
    parser.add_argument("--timeout", type=float, default=30)
    parser.add_argument("--output", type=Path, required=True)
    args = parser.parse_args()
    if any(size < 1 or size > 1000 for size in args.page_sizes):
        parser.error("page sizes must be between 1 and 1000")
    if args.delay_seconds < 0 or args.body_limit < 1 or args.timeout <= 0:
        parser.error("delay, body limit, or timeout is invalid")

    report = asyncio.run(run(args))
    args.output.parent.mkdir(parents=True, exist_ok=True, mode=0o700)
    temporary = args.output.with_suffix(args.output.suffix + ".tmp")
    temporary.write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
    temporary.chmod(0o600)
    temporary.replace(args.output)
    digest = hashlib.sha256(args.output.read_bytes()).hexdigest()
    print(json.dumps({"output": str(args.output), "sha256": digest, "results": report["page_sizes"]}, indent=2))


if __name__ == "__main__":
    main()
