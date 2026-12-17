#!/usr/bin/env python3
# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""Qualify existing Radarr queue rows through the production adapter.

This qualifier is read-only. It uses the configured Seerr Radarr instance to
read the queue, chooses a bounded sample of distinct rows with TMDB IDs, and
asks the production ``download_status`` adapter for each ID. Titles, IDs, API
keys, and provider payloads are never written to the evidence report.
"""

from __future__ import annotations

import asyncio
import argparse
from collections import Counter
from datetime import datetime
import json
import os
from pathlib import Path
import re
import stat
import sys

import httpx
from yarl import URL

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT))

from controller.voice_seerr import download_status


def configured_radarr(instance: dict) -> tuple[str, str]:
    ssl = instance.get("useSsl")
    hostname = instance.get("hostname")
    if type(ssl) is not bool or not isinstance(hostname, str) or not hostname:
        raise RuntimeError("Configured Radarr instance has invalid connection fields")
    scheme = "https" if ssl else "http"
    default_port = 443 if ssl else 80
    port = instance.get("port") or default_port
    if type(port) is not int or not 1 <= port <= 65535:
        raise RuntimeError("Configured Radarr instance has an invalid port")
    base_url = instance.get("baseUrl", "")
    if not isinstance(base_url, str):
        raise RuntimeError("Configured Radarr instance has an invalid base URL")
    base_url = "/" + base_url.strip("/") if base_url.strip("/") else ""
    origin = f"{scheme}://{hostname}:{port}{base_url}"
    key = instance.get("apiKey", "")
    if not isinstance(key, str):
        raise RuntimeError("Configured Radarr API key is invalid")
    url = URL(origin)
    if (
        url.scheme not in {"http", "https"} or not url.host
        or url.user is not None or url.query_string or url.fragment
        or url.path != "/"
        or (url.scheme == "http" and url.host not in {"localhost", "127.0.0.1", "::1"})
        or not re.fullmatch(r"[!-~]+", key)
    ):
        raise RuntimeError("Configured Radarr endpoint is outside the production adapter's allowed origin profile")
    return str(url).rstrip("/"), key


async def qualify(sample_count: int) -> dict[str, object]:
    required = (
        "OZMA_SEERR_URL", "OZMA_SEERR_API_KEY", "OZMA_SEERR_REQUEST_SERVER_ID",
    )
    if any(not os.environ.get(key) for key in required):
        raise SystemExit("Load the private Seerr qualification credentials first.")
    credential_file = Path.home() / ".config/ozma/media-qualification/credentials.env"
    if stat.S_IMODE(credential_file.stat().st_mode) != 0o600:
        raise RuntimeError("Qualification credentials must have mode 0600")

    seerr_origin = os.environ["OZMA_SEERR_URL"].rstrip("/")
    seerr_headers = {"X-Api-Key": os.environ["OZMA_SEERR_API_KEY"]}
    server_id = os.environ["OZMA_SEERR_REQUEST_SERVER_ID"]
    async with httpx.AsyncClient(timeout=15, trust_env=False) as client:
        settings_response = await client.get(
            seerr_origin + "/api/v1/settings/radarr", headers=seerr_headers,
        )
        settings_response.raise_for_status()
        instances = settings_response.json()
        if not isinstance(instances, list):
            raise RuntimeError("Seerr returned an invalid Radarr settings list")
        instance = next(
            (row for row in instances if isinstance(row, dict)
             and str(row.get("id")) == server_id), None,
        )
        if instance is None:
            raise RuntimeError("Configured Seerr Radarr instance was not found")
        radarr_origin, radarr_key = configured_radarr(instance)
        if not radarr_key:
            raise RuntimeError("Configured Radarr API key is empty")
        queue_url = str(URL(radarr_origin).with_path("/api/v3/queue"))
        queue_response = await client.get(
            queue_url,
            headers={"X-Api-Key": radarr_key},
            params={
                "includeMovie": "true", "pageSize": 100, "page": 1,
            },
        )
        queue_response.raise_for_status()
        queue_document = queue_response.json()

    if not isinstance(queue_document, dict) or not isinstance(queue_document.get("records"), list):
        raise RuntimeError("Radarr returned an invalid queue response")
    candidates: list[tuple[int, int]] = []
    seen_ids: set[int] = set()
    for record in queue_document["records"]:
        if not isinstance(record, dict):
            continue
        movie = record.get("movie")
        if not isinstance(movie, dict):
            continue
        tmdb_id = movie.get("tmdbId")
        if type(tmdb_id) is int and tmdb_id > 0 and tmdb_id not in seen_ids:
            seen_ids.add(tmdb_id)
            tracked = str(record.get("trackedDownloadState", "")).casefold()
            status = str(record.get("status", "")).casefold()
            priority = 0 if tracked in {"importfailed", "failedpending", "failed"} else (
                1 if status == "downloading" else 2
            )
            candidates.append((priority, tmdb_id))
    if not candidates:
        return {
            "checked_at": datetime.now().astimezone().isoformat(),
            "qualification": "read-only live Radarr matching queue observation",
            "provider_mutated": False,
            "preflight_queue_page_records": len(queue_document["records"]),
            "matching_candidate_available": False,
            "result": "not_qualified_no_queue_movie",
        }

    observations: Counter[str] = Counter()
    candidates.sort(key=lambda candidate: candidate[0])
    for _priority, tmdb_id in candidates[:sample_count]:
        observation = await download_status(radarr_origin.rstrip("/"), radarr_key, tmdb_id)
        # The adapter intentionally exposes no provider payload on failure.
        state = observation[0] if observation is not None else "provider_failure"
        observations[state] += 1

    return {
        "checked_at": datetime.now().astimezone().isoformat(),
        "qualification": "read-only live Radarr queue status sample",
        "provider_mutated": False,
        "preflight_queue_page_records": len(queue_document["records"]),
        "matching_candidate_available": True,
        "sampled_distinct_queue_movies": sum(observations.values()),
        "adapter_state_counts": dict(sorted(observations.items())),
        "adapter_did_not_return_provider_payload": True,
        "provider_requests": {
            "seerr_radarr_settings": 1,
            "radarr_queue_preflight": 1,
            "production_adapter_calls": sum(observations.values()),
        },
    }


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--sample-count", type=int, default=5)
    args = parser.parse_args()
    if not 1 <= args.sample_count <= 10:
        parser.error("--sample-count must be between 1 and 10")
    report = asyncio.run(qualify(args.sample_count))
    evidence_dir = Path.home() / ".config/ozma/media-qualification/evidence"
    evidence_dir.mkdir(parents=True, exist_ok=True, mode=0o700)
    output = evidence_dir / f"live-radarr-download-status-{datetime.now().astimezone():%Y-%m-%d-%H%M%S%f}.json"
    payload = json.dumps(report, indent=2) + "\n"
    output_fd = os.open(output, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
    with os.fdopen(output_fd, "w", encoding="utf-8") as stream:
        stream.write(payload)
    print(json.dumps(report, indent=2))
    print(f"protected_evidence={output}")
    return 0 if report["matching_candidate_available"] else 2


if __name__ == "__main__":
    raise SystemExit(main())
