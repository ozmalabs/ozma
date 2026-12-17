#!/usr/bin/env python3
# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""Observe one production Jellyfin viewer's uninterrupted 24-hour sync cycle.

This is read-only: it samples the deployed controller's persisted sync state
and container health, without making provider requests or changing the index.
"""

from __future__ import annotations

import argparse
from datetime import datetime, timedelta, timezone
import json
import os
from pathlib import Path
import subprocess
import sys
import time
from typing import Any


ROOT = Path(__file__).resolve().parents[1]
DEFAULT_REPORT = (
    Path.home()
    / ".config/ozma/media-qualification/evidence/"
    "jellyfin-continuous-viewer-sync-2026-12-16/report.json"
)
SQLITE_QUERY = r"""
import json, os, sqlite3
path = os.environ.get('OZMA_MEDIA_INDEX_PATH', '')
if not path:
    raise SystemExit('media index path is not configured')
db = sqlite3.connect('file:' + path + '?mode=ro', uri=True, timeout=5)
db.execute('PRAGMA query_only=ON')
rows = db.execute('''
    SELECT s.principal_scope, s.completed_at, s.last_full_scan_at,
           s.state, s.snapshot_revision,
           (SELECT count(*) FROM provider_media_items i
              WHERE i.provider=s.provider
                AND i.principal_scope=s.principal_scope
                AND i.freshness='fresh') AS fresh_items
      FROM media_sync_state s
     WHERE s.provider='jellyfin'
''').fetchall()
if len(rows) != 1:
    raise SystemExit('expected exactly one configured Jellyfin viewer scope')
scope, completed, full_scan, state, revision, fresh_items = rows[0]
print(json.dumps({
    'scope_configured': bool(scope), 'completed_at': completed,
    'last_full_scan_at': full_scan, 'state': state,
    'snapshot_revision': revision, 'fresh_items': fresh_items,
}))
"""


def run(command: list[str], *, timeout: int = 15) -> str:
    result = subprocess.run(
        command, cwd=ROOT, check=True, capture_output=True, text=True,
        timeout=timeout,
    )
    return result.stdout.strip()


def parse_time(value: str) -> datetime:
    parsed = datetime.fromisoformat(value.replace("Z", "+00:00"))
    if parsed.tzinfo is None or parsed.utcoffset() is None:
        raise ValueError("sync timestamps must include a timezone")
    return parsed.astimezone(timezone.utc)


def observation_targets(
    started_at: datetime,
    baseline_full_scan: datetime,
    *,
    full_scan_interval_seconds: int,
    minimum_observation_seconds: int,
) -> tuple[datetime, datetime]:
    """Return the scheduled scan and minimum observation completion times."""
    return (
        baseline_full_scan + timedelta(seconds=full_scan_interval_seconds),
        started_at + timedelta(seconds=minimum_observation_seconds),
    )


def qualification_complete(
    *,
    now: datetime,
    full_scan: datetime,
    baseline_full_scan: datetime,
    scheduled_scan: datetime,
    minimum_observation_until: datetime,
) -> bool:
    """Require both one due full scan and the complete continuous window."""
    return (
        full_scan > baseline_full_scan
        and full_scan >= scheduled_scan
        and now >= minimum_observation_until
    )


def container_snapshot() -> tuple[str, str]:
    container_id = run(["docker", "compose", "ps", "-q", "controller"])
    if not container_id:
        raise RuntimeError("controller container is not running")
    state = run([
        "docker", "inspect", "--format",
        "{{.State.StartedAt}}|{{if .State.Health}}{{.State.Health.Status}}{{else}}none{{end}}",
        container_id,
    ])
    started_at, health = state.split("|", 1)
    return started_at, health


def sync_snapshot() -> dict[str, Any]:
    output = run([
        "docker", "compose", "exec", "-T", "controller", "python",
        "-c", SQLITE_QUERY,
    ])
    value = json.loads(output)
    if not isinstance(value, dict) or not value.get("scope_configured"):
        raise RuntimeError("configured Jellyfin viewer sync state is unavailable")
    return value


def write_report(path: Path, report: dict[str, Any]) -> None:
    path.parent.mkdir(parents=True, exist_ok=True, mode=0o700)
    path.parent.chmod(0o700)
    temporary = path.with_suffix(path.suffix + ".tmp")
    temporary.write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
    temporary.chmod(0o600)
    temporary.replace(path)
    path.chmod(0o600)


def record_failure(path: Path, error_type: str) -> None:
    report: dict[str, Any] = {
        "schema": "org.ozma.media-qualification.continuous-viewer-sync/1",
    }
    try:
        loaded = json.loads(path.read_text(encoding="utf-8"))
        if isinstance(loaded, dict):
            report = loaded
    except (OSError, json.JSONDecodeError):
        pass
    report.update({
        "finished_at": datetime.now(timezone.utc).isoformat(),
        "passed": False,
        "failure": error_type,
    })
    write_report(path, report)


def observe(args: argparse.Namespace) -> dict[str, Any]:
    started_at = datetime.now(timezone.utc)
    container_started, health = container_snapshot()
    if health != "healthy":
        raise RuntimeError(f"controller is not healthy at monitor start: {health}")
    baseline = sync_snapshot()
    if baseline["state"] != "complete":
        raise RuntimeError("Jellyfin sync is not complete at monitor start")
    baseline_full = parse_time(str(baseline["last_full_scan_at"]))
    scheduled_scan, minimum_observation_until = observation_targets(
        started_at,
        baseline_full,
        full_scan_interval_seconds=args.full_scan_interval_seconds,
        minimum_observation_seconds=args.minimum_observation_seconds,
    )
    deadline = max(scheduled_scan, minimum_observation_until) + timedelta(
        seconds=args.maximum_lateness_seconds,
    )
    report: dict[str, Any] = {
        "schema": "org.ozma.media-qualification.continuous-viewer-sync/1",
        "started_at": started_at.isoformat(),
        "container_started_at": container_started,
        "baseline_last_full_scan_at": baseline_full.isoformat(),
        "target_next_full_scan_at": scheduled_scan.isoformat(),
        "minimum_observation_seconds": args.minimum_observation_seconds,
        "minimum_observation_until": minimum_observation_until.isoformat(),
        "full_scan_interval_seconds": args.full_scan_interval_seconds,
        "poll_interval_seconds": args.poll_interval_seconds,
        "maximum_observed_poll_gap_seconds": 0.0,
        "sync_state": baseline["state"],
        "snapshot_revision": baseline["snapshot_revision"],
        "fresh_items_at_start": baseline["fresh_items"],
        "passed": False,
        "failure": None,
        "observations": [],
    }
    previous_completed = parse_time(str(baseline["completed_at"]))
    previous_observed = started_at
    deadline_mono = time.monotonic() + max(0.0, (deadline - started_at).total_seconds())

    while True:
        now = datetime.now(timezone.utc)
        current_container_started, current_health = container_snapshot()
        if current_container_started != container_started:
            raise RuntimeError("controller restarted during the qualification window")
        if current_health != "healthy":
            raise RuntimeError(f"controller health changed during qualification: {current_health}")

        current = sync_snapshot()
        completed = parse_time(str(current["completed_at"]))
        full_scan = parse_time(str(current["last_full_scan_at"]))
        elapsed_gap = (now - previous_completed).total_seconds()
        observed_gap = (now - previous_observed).total_seconds()
        report["maximum_observed_poll_gap_seconds"] = round(
            max(float(report["maximum_observed_poll_gap_seconds"]), observed_gap), 3,
        )
        report["sync_state"] = current["state"]
        report["snapshot_revision"] = current["snapshot_revision"]
        report["fresh_items_latest"] = current["fresh_items"]
        report["last_completed_at"] = completed.isoformat()
        report["last_full_scan_at"] = full_scan.isoformat()

        if current["state"] != "complete":
            raise RuntimeError(f"Jellyfin sync entered state {current['state']}")
        if observed_gap > args.maximum_poll_gap_seconds:
            raise RuntimeError(
                f"continuous sync observation gap exceeded the limit ({observed_gap:.1f}s)"
            )
        if elapsed_gap > args.maximum_poll_gap_seconds:
            raise RuntimeError(
                f"Jellyfin poll completion gap exceeded the limit ({elapsed_gap:.1f}s)"
            )
        if completed < previous_completed:
            raise RuntimeError("Jellyfin sync completion timestamp moved backwards")

        observations = report["observations"]
        if not observations or completed > previous_completed:
            observations.append({
                "observed_at": now.isoformat(),
                "completed_at": completed.isoformat(),
                "last_full_scan_at": full_scan.isoformat(),
                "state": current["state"],
                "snapshot_revision": current["snapshot_revision"],
                "fresh_items": current["fresh_items"],
            })
        previous_completed = completed
        previous_observed = now
        write_report(args.report, report)

        if qualification_complete(
            now=now,
            full_scan=full_scan,
            baseline_full_scan=baseline_full,
            scheduled_scan=scheduled_scan,
            minimum_observation_until=minimum_observation_until,
        ):
            report["finished_at"] = now.isoformat()
            report["elapsed_seconds"] = round((now - started_at).total_seconds(), 3)
            report["passed"] = True
            report["failure"] = None
            write_report(args.report, report)
            return report
        remaining = deadline_mono - time.monotonic()
        if remaining <= 0:
            raise RuntimeError("next full scan did not complete before the deadline")
        time.sleep(min(args.poll_interval_seconds, remaining))


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--report", type=Path, default=DEFAULT_REPORT)
    parser.add_argument("--poll-interval-seconds", type=int, default=60)
    parser.add_argument("--maximum-poll-gap-seconds", type=int, default=180)
    parser.add_argument("--maximum-lateness-seconds", type=int, default=3600)
    parser.add_argument("--full-scan-interval-seconds", type=int, default=86400)
    parser.add_argument("--minimum-observation-seconds", type=int, default=86400)
    args = parser.parse_args()
    if min(args.poll_interval_seconds, args.maximum_poll_gap_seconds,
           args.maximum_lateness_seconds, args.full_scan_interval_seconds,
           args.minimum_observation_seconds) <= 0:
        parser.error("all interval arguments must be positive")
    try:
        report = observe(args)
    except KeyboardInterrupt:
        record_failure(args.report, "Interrupted")
        print("continuous sync observation interrupted", file=sys.stderr)
        return 130
    except Exception as exc:
        record_failure(args.report, type(exc).__name__)
        print(f"qualification failed: {type(exc).__name__}", file=sys.stderr)
        return 1
    print(json.dumps({
        "passed": report["passed"],
        "started_at": report["started_at"],
        "finished_at": report["finished_at"],
        "baseline_last_full_scan_at": report["baseline_last_full_scan_at"],
        "last_full_scan_at": report["last_full_scan_at"],
        "maximum_observed_poll_gap_seconds": report["maximum_observed_poll_gap_seconds"],
        "report": str(args.report),
    }, indent=2))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
