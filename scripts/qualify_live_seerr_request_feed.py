#!/usr/bin/env python3
# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""Read-only qualification of Seerr request-feed bootstrap and continuation."""

from __future__ import annotations

import asyncio
from datetime import datetime
import json
import os
from pathlib import Path
import stat
import sys
from urllib.parse import parse_qsl, urlsplit

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT))

from controller.voice_seerr import Seerr


async def qualify() -> dict[str, object]:
    required = (
        "OZMA_SEERR_URL", "OZMA_SEERR_API_KEY",
        "OZMA_MEDIA_QUALIFICATION_SEERR_USER_ID",
    )
    if any(not os.environ.get(key) for key in required):
        raise SystemExit("Load the private Seerr qualification credentials first.")
    credential_file = Path.home() / ".config/ozma/media-qualification/credentials.env"
    if stat.S_IMODE(credential_file.stat().st_mode) != 0o600:
        raise RuntimeError("Qualification credentials must have mode 0600")

    seerr = Seerr(
        os.environ["OZMA_SEERR_URL"].rstrip("/") + "/",
        os.environ["OZMA_SEERR_API_KEY"],
        int(os.environ["OZMA_MEDIA_QUALIFICATION_SEERR_USER_ID"]),
    )
    calls: list[dict[str, object]] = []
    original_call = seerr.call

    async def traced_call(method: str, path: str, **kwargs):
        parsed = urlsplit(path)
        calls.append({
            "method": method,
            "path": parsed.path,
            "query": sorted(parse_qsl(parsed.query, keep_blank_values=True)),
        })
        return await original_call(method, path, **kwargs)

    seerr.call = traced_call
    bootstrap_cursor, historical = await seerr.requested_movies(None)
    if historical:
        raise RuntimeError("Seerr bootstrap unexpectedly replayed historical requests")
    bootstrap_call_count = len(calls)
    next_cursor, eligible_updates = await seerr.requested_movies(bootstrap_cursor)
    if next_cursor < bootstrap_cursor:
        raise RuntimeError("Seerr request cursor moved backwards")
    if any(request_id <= bootstrap_cursor for request_id, _movie, _created in eligible_updates):
        raise RuntimeError("Seerr request feed returned an item at or before its cursor")

    return {
        "date": datetime.now().astimezone().date().isoformat(),
        "qualification": "read-only live Seerr request-feed bootstrap and continuation",
        "credential_fixture_mode": "0o600",
        "bootstrap": {
            "cursor_present": bootstrap_cursor >= 0,
            "historical_items_returned": len(historical),
        },
        "continuation": {
            "cursor_monotonic": next_cursor >= bootstrap_cursor,
            "eligible_viewer_items_returned": len(eligible_updates),
        },
        "provider_calls": calls,
        "bootstrap_call_count": bootstrap_call_count,
        "provider_modified": False,
    }


def main() -> int:
    report = asyncio.run(qualify())
    evidence = Path.home() / ".config/ozma/media-qualification/evidence"
    evidence.mkdir(parents=True, exist_ok=True, mode=0o700)
    path = evidence / f"live-seerr-request-feed-{datetime.now().astimezone():%Y-%m-%d}.json"
    path.write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
    path.chmod(0o600)
    print(json.dumps(report, indent=2))
    print(f"evidence: {path}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
