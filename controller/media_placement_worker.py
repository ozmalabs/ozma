# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""One-shot or polling worker for stale durable media placement copies."""

from __future__ import annotations

import argparse
import asyncio
from datetime import datetime, timedelta, timezone
import json
import os
from pathlib import Path
import sqlite3
import stat
import time
from urllib.parse import quote

from .media_index import CatalogError, MediaIndex
from .media_catalog_runtime import configured_runtime, plan_enabled_working_sets
from .media_placement import (
    PlacementError, PlacementJobState, recover_stale_placement_copies,
    run_placement_copy, evict_verified_placement_copy,
)


def recover_batch(
    index: MediaIndex,
    *,
    older_than_seconds: int = 900,
    batch_size: int = 100,
    now: datetime | None = None,
) -> dict[str, int]:
    """Recover stale attempts and summarize states without logging media paths."""
    if older_than_seconds < 60 or not 1 <= batch_size <= 1000:
        raise ValueError("Placement recovery limits are invalid.")
    checked_at = now or datetime.now(timezone.utc)
    if checked_at.tzinfo is None or checked_at.utcoffset() is None:
        raise ValueError("Placement recovery time must include a timezone.")
    cutoff = checked_at.astimezone(timezone.utc) - timedelta(seconds=older_than_seconds)
    recovered = recover_stale_placement_copies(index, before=cutoff, limit=batch_size)
    return {
        "examined": len(recovered),
        "copied": sum(job.state == PlacementJobState.copied for job in recovered),
        "failed": sum(job.state == PlacementJobState.failed for job in recovered),
        "still_copying": sum(job.state == PlacementJobState.copying for job in recovered),
    }


def execute_planned_batch(index: MediaIndex, *, batch_size: int = 100) -> dict[str, int]:
    """Execute persisted placements after rechecking source grants and budgets."""
    if not 1 <= batch_size <= 1000:
        raise ValueError("Placement execution batch must contain 1 to 1000 jobs.")
    jobs = index.list_planned_placement_jobs(limit=batch_size)
    copied = failed = still_copying = 0
    for job in jobs:
        try:
            result = run_placement_copy(index, job.job_id)
        except PlacementError:
            failed += 1
            continue
        if result.state == PlacementJobState.copied:
            copied += 1
        elif result.state == PlacementJobState.failed:
            failed += 1
        elif result.state == PlacementJobState.copying:
            still_copying += 1
    return {
        "examined": len(jobs), "copied": copied,
        "failed": failed, "still_copying": still_copying,
    }


def reconcile_capacity(
    index: MediaIndex,
    destination_root: str | Path,
    *,
    max_files: int = 1_000_000,
) -> dict[str, int]:
    """Publish one complete destination inventory and return its capacity view."""
    return index.reconcile_placement_capacity(destination_root, max_files=max_files)


def recover_eviction_batch(index: MediaIndex, *, batch_size: int = 100) -> dict[str, int]:
    """Finish withdrawals whose durable eviction was interrupted after authorization closed."""
    jobs = index.list_evicting_placement_jobs(limit=batch_size)
    evicted = failed = 0
    for job in jobs:
        try:
            result = evict_verified_placement_copy(index, job.job_id)
        except (CatalogError, PlacementError):
            failed += 1
            continue
        if result.state == PlacementJobState.evicted:
            evicted += 1
    return {"examined": len(jobs), "evicted": evicted, "failed": failed}


def _existing_media_index(path: Path) -> Path:
    try:
        info = path.lstat()
        if not stat.S_ISREG(info.st_mode):
            raise ValueError("Media index must be an existing regular file.")
        resolved = path.resolve(strict=True)
        uri = f"file:{quote(str(resolved), safe='/')}?mode=ro"
        with sqlite3.connect(uri, uri=True) as db:
            tables = {row[0] for row in db.execute(
                "SELECT name FROM sqlite_master WHERE type='table'",
            )}
        if "media_placement_jobs" not in tables or "media_index_meta" not in tables:
            raise ValueError("Database is not an initialized Ozma media index.")
    except (OSError, sqlite3.Error) as exc:
        raise ValueError("Media index is unavailable or invalid.") from exc
    return resolved


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--database", type=Path, default=os.environ.get("OZMA_MEDIA_INDEX_PATH"),
        help="Existing media index SQLite file (or OZMA_MEDIA_INDEX_PATH).",
    )
    parser.add_argument("--older-than-seconds", type=int, default=900)
    parser.add_argument("--batch-size", type=int, default=100)
    parser.add_argument("--watch", action="store_true", help="Repeat recovery on a polling interval.")
    parser.add_argument(
        "--execute-planned", action="store_true",
        help="Execute a bounded batch of durable planned copies after authorization recheck.",
    )
    parser.add_argument(
        "--plan-policies", action="store_true",
        help="Refresh the configured viewer catalog and plan enabled working-set policies.",
    )
    parser.add_argument("--poll-seconds", type=int, default=60)
    parser.add_argument(
        "--reconcile-capacity-root", type=Path,
        help="Read-only inventory of one configured destination root.",
    )
    parser.add_argument("--inventory-max-files", type=int, default=1_000_000)
    parser.add_argument("--inventory-interval-seconds", type=int, default=3600)
    args = parser.parse_args()
    if args.database is None:
        parser.error("--database or OZMA_MEDIA_INDEX_PATH is required")
    if not 1 <= args.inventory_max_files <= 10_000_000:
        parser.error("--inventory-max-files must be between 1 and 10000000")
    if args.watch and args.poll_seconds < 10:
        parser.error("--poll-seconds must be at least 10")
    if args.execute_planned and args.reconcile_capacity_root is not None and not args.watch:
        parser.error("--execute-planned and one-shot capacity reconciliation are separate commands")
    if args.watch and args.reconcile_capacity_root is not None and args.inventory_interval_seconds < 60:
        parser.error("--inventory-interval-seconds must be at least 60")
    try:
        database = _existing_media_index(args.database)
    except ValueError as exc:
        parser.error(str(exc))

    index = MediaIndex(database)
    if args.plan_policies:
        runtime = configured_runtime()
        if runtime is None or runtime[1] is None:
            parser.error("--plan-policies requires the configured Jellyfin catalog runtime")
        runtime_index, adapter, principal_scope, _principal_user_id = runtime
        if runtime_index.path.resolve() != database.resolve():
            parser.error("--plan-policies requires --database to match OZMA_MEDIA_INDEX_PATH")

        async def plan_once() -> int:
            jobs = await plan_enabled_working_sets(
                index, adapter, principal_scope=principal_scope,
            )
            return len(jobs)

        if not args.watch:
            planned = asyncio.run(plan_once())
            if args.execute_planned:
                report = execute_planned_batch(index, batch_size=args.batch_size)
                print(json.dumps({
                    "at": datetime.now(timezone.utc).isoformat(),
                    "planned": planned, "execution": report,
                }, sort_keys=True), flush=True)
            else:
                print(json.dumps({
                    "at": datetime.now(timezone.utc).isoformat(), "planned": planned,
                }, sort_keys=True), flush=True)
            return
    if args.execute_planned and not args.watch and args.reconcile_capacity_root is None:
        result = execute_planned_batch(index, batch_size=args.batch_size)
        print(json.dumps({"at": datetime.now(timezone.utc).isoformat(), **result}, sort_keys=True), flush=True)
        return
    if args.reconcile_capacity_root is not None and not args.watch:
        capacity = reconcile_capacity(
            index, args.reconcile_capacity_root, max_files=args.inventory_max_files,
        )
        print(json.dumps({
            "capacity_inventory": "complete", **capacity,
        }, sort_keys=True), flush=True)
        return
    next_inventory_at = 0.0
    while True:
        planned = 0
        if args.plan_policies:
            planned = asyncio.run(plan_once())
        if args.reconcile_capacity_root is not None and time.monotonic() >= next_inventory_at:
            capacity = reconcile_capacity(
                index, args.reconcile_capacity_root, max_files=args.inventory_max_files,
            )
            print(json.dumps({
                "capacity_inventory": "complete", **capacity,
            }, sort_keys=True), flush=True)
            next_inventory_at = time.monotonic() + args.inventory_interval_seconds
        report = recover_batch(
            index, older_than_seconds=args.older_than_seconds, batch_size=args.batch_size,
        )
        report["evictions"] = recover_eviction_batch(index, batch_size=args.batch_size)
        if args.execute_planned:
            report["execution"] = execute_planned_batch(index, batch_size=args.batch_size)
        if args.plan_policies:
            report["planned"] = planned
        print(json.dumps({"at": datetime.now(timezone.utc).isoformat(), **report}, sort_keys=True), flush=True)
        if not args.watch:
            return
        time.sleep(args.poll_seconds)


if __name__ == "__main__":
    main()
