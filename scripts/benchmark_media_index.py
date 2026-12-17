#!/usr/bin/env python3
"""Measure staged media-index scans and scoped search on synthetic catalogs.

Run from the repository root with:
    python3 scripts/benchmark_media_index.py

The output is JSON Lines, one isolated process per catalog size. SQLite's
``sqlite_stmt.nscan`` reports rows visited by the measured SELECT when the
linked SQLite build enables ``ENABLE_STMTVTAB``.
"""

from __future__ import annotations

import argparse
import json
import os
from pathlib import Path
import statistics
import subprocess
import sys
import tempfile
import threading
import time
from datetime import datetime, timedelta, timezone

try:
    import resource
except ImportError:  # pragma: no cover - Windows uses another RSS API.
    resource = None

sys.path.insert(0, os.fspath(Path(__file__).resolve().parents[1]))

from controller.media_index import MediaIndex, ProviderMediaItem, _escape_like, _title_key


SEARCH_SQL = (
    "SELECT provider,provider_item_id,principal_scope,title,title_key,media_type,release_year,"
    "provider_ids,raw_reference,source_revision,observed_at,freshness "
    "FROM provider_media_items WHERE principal_scope=? AND title_key LIKE ? ESCAPE '\\' "
    "AND freshness='fresh' ORDER BY title_key COLLATE NOCASE,provider,provider_item_id LIMIT ?"
)


def _item(number: int, suffix: str = "") -> ProviderMediaItem:
    item_id = f"item-{number:07d}"
    return ProviderMediaItem(
        provider="jellyfin",
        provider_item_id=item_id,
        principal_scope="benchmark-viewer",
        title=f"Media {number:07d}{suffix}",
        media_type="movie",
        source_revision="benchmark-r1",
        raw_reference={"Id": item_id},
        provider_ids={"tmdb": str(number + 1)},
    )


def _scan(
    index: MediaIndex, count: int, page_size: int, generation: str, suffix: str,
) -> tuple[float, float]:
    index.begin_scan("jellyfin", "benchmark-viewer", generation, count)
    started = time.perf_counter()
    for offset in range(0, count, page_size):
        page = [_item(number, suffix) for number in range(offset, min(offset + page_size, count))]
        index.stage_scan_page("jellyfin", "benchmark-viewer", generation, page)
    staging_seconds = time.perf_counter() - started
    started = time.perf_counter()
    index.publish_scan(
        "jellyfin", "benchmark-viewer", generation,
        cursor=generation, checked_at=datetime.now(timezone.utc),
    )
    return staging_seconds, time.perf_counter() - started


def _percentile(values: list[float], percentile: float) -> float | None:
    if not values:
        return None
    ordered = sorted(values)
    return round(ordered[min(len(ordered) - 1, int(len(ordered) * percentile))], 3)


def _measure_search_work(index: MediaIndex, count: int) -> dict[str, dict[str, object]]:
    results: dict[str, dict[str, object]] = {}
    terminal = f"{count - 1:07d}"
    with index._connect() as db:
        compile_options = {row[0] for row in db.execute("PRAGMA compile_options")}
        supports_scan_count = "ENABLE_STMTVTAB" in compile_options
        db.execute("ANALYZE")
        scope_count = db.execute(
            "SELECT COUNT(*) FROM provider_media_items WHERE principal_scope=?",
            ("benchmark-viewer",),
        ).fetchone()[0]
        for mode, query in (("prefix", f"Media {terminal}"), ("substring", terminal)):
            needle = _escape_like(_title_key(query))
            pattern = needle + "%" if mode == "prefix" else "%" + needle + "%"
            plan = [row[3] for row in db.execute(
                "EXPLAIN QUERY PLAN " + SEARCH_SQL,
                ("benchmark-viewer", pattern, 101),
            )]
            rows = db.execute(SEARCH_SQL, ("benchmark-viewer", pattern, 101)).fetchall()
            full_scan_steps = vm_steps = None
            if supports_scan_count:
                row = db.execute(
                    "SELECT nscan,nstep FROM sqlite_stmt WHERE sql=? ORDER BY run DESC LIMIT 1",
                    (SEARCH_SQL,),
                ).fetchone()
                if row:
                    full_scan_steps, vm_steps = int(row[0]), int(row[1])
            if mode == "prefix":
                estimated_rows_visited = db.execute(
                    "SELECT COUNT(*) FROM provider_media_items "
                    "WHERE principal_scope=? AND title_key LIKE ? ESCAPE '\\'",
                    ("benchmark-viewer", pattern),
                ).fetchone()[0]
            else:
                # This terminal hit forces substring LIKE to inspect the full scope.
                estimated_rows_visited = scope_count
            results[mode] = {
                "rows_returned": len(rows),
                "estimated_rows_visited": int(estimated_rows_visited),
                "sqlite_full_scan_steps": full_scan_steps,
                "sqlite_vm_steps": vm_steps,
                "query_plan": plan,
            }
    identity_started = time.perf_counter()
    identity_rows, identity_truncated = index.get_fresh_catalog_items_for_identity(
        "benchmark-viewer", "movie", "tmdb", str(count), limit=100,
    )
    results["identity_candidates"] = {
        "rows_returned": len(identity_rows),
        "truncated": identity_truncated,
        "latency_ms": round((time.perf_counter() - identity_started) * 1000, 3),
        "matched_terminal_item": any(
            row["provider_item_id"] == f"item-{count - 1:07d}" for row in identity_rows
        ),
    }
    return results


def _case(count: int, page_size: int, repeats: int, journal_mode: str) -> dict[str, object]:
    with tempfile.TemporaryDirectory(prefix="ozma-media-index-bench-") as directory:
        path = Path(directory) / "catalog.sqlite"
        index = MediaIndex(path)
        with index._connect() as db:
            actual_journal_mode = db.execute(
                f"PRAGMA journal_mode={journal_mode}",
            ).fetchone()[0]
        seed_stage, seed_publish = _scan(index, count, page_size, "seed", "")

        latencies: dict[str, list[float]] = {"prefix": [], "substring": []}
        stop = threading.Event()
        ready = threading.Event()

        def search_foreground() -> None:
            ready.set()
            while not stop.is_set():
                for mode in ("prefix", "substring"):
                    started = time.perf_counter()
                    index.search_page(
                        "benchmark-viewer", "zzzz-no-match", mode=mode, limit=100,
                    )
                    latencies[mode].append((time.perf_counter() - started) * 1000)

        worker = threading.Thread(target=search_foreground, name="media-index-benchmark-search")
        worker.start()
        ready.wait()
        stage_times: list[float] = []
        publish_times: list[float] = []
        for number in range(repeats):
            stage_seconds, publish_seconds = _scan(
                index, count, page_size, f"update-{number}", " revised",
            )
            stage_times.append(stage_seconds)
            publish_times.append(publish_seconds)
        stop.set()
        worker.join()

        search_work = _measure_search_work(index, count)
        abandoned_at = datetime.now(timezone.utc) - timedelta(days=2)
        index.begin_scan(
            "jellyfin", "benchmark-viewer", "abandoned", count, started_at=abandoned_at,
        )
        restart_started = time.perf_counter()
        reopened = MediaIndex(path)
        restart_seconds = time.perf_counter() - restart_started
        cleanup_started = time.perf_counter()
        removed_generations = reopened.cleanup_abandoned_scans(
            older_than=datetime.now(timezone.utc) - timedelta(days=1),
        )
        cleanup_seconds = time.perf_counter() - cleanup_started
        peak_rss_kib = None
        if resource is not None:
            peak_rss_kib = resource.getrusage(resource.RUSAGE_SELF).ru_maxrss
            if sys.platform == "darwin":  # macOS reports bytes rather than KiB.
                peak_rss_kib //= 1024
        return {
            "records": count,
            "journal_mode": actual_journal_mode,
            "page_size": page_size,
            "repeats": repeats,
            "seed_stage_seconds": round(seed_stage, 3),
            "seed_publish_seconds": round(seed_publish, 3),
            "update_stage_seconds_median": round(statistics.median(stage_times), 3),
            "publish_seconds_median": round(statistics.median(publish_times), 3),
            "concurrent_queries": {mode: len(values) for mode, values in latencies.items()},
            "concurrent_search_p95_ms": {
                mode: _percentile(values, 0.95) for mode, values in latencies.items()
            },
            "search_work": search_work,
            "peak_rss_kib": peak_rss_kib,
            "database_bytes": path.stat().st_size,
            "restart_schema_init_seconds": round(restart_seconds, 4),
            "abandoned_cleanup_seconds": round(cleanup_seconds, 4),
            "abandoned_generations_removed": removed_generations,
        }


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--sizes", type=int, nargs="+", default=[1_000, 10_000, 100_000])
    parser.add_argument("--page-size", type=int, default=500)
    parser.add_argument("--repeats", type=int, default=3)
    parser.add_argument("--journal-mode", choices=("delete", "wal"), default="wal")
    parser.add_argument("--case-size", type=int, help=argparse.SUPPRESS)
    args = parser.parse_args()
    if args.page_size < 1 or args.repeats < 1:
        parser.error("--page-size and --repeats must be positive")
    if args.case_size is not None:
        print(json.dumps(_case(
            args.case_size, args.page_size, args.repeats, args.journal_mode,
        ), sort_keys=True))
        return 0
    if any(size < 1 for size in args.sizes):
        parser.error("all catalog sizes must be positive")
    for size in args.sizes:
        result = subprocess.run(
            [sys.executable, os.fspath(Path(__file__).resolve()), "--case-size", str(size),
             "--page-size", str(args.page_size), "--repeats", str(args.repeats),
             "--journal-mode", args.journal_mode],
            check=True, capture_output=True, text=True,
        )
        print(result.stdout.strip())
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
