#!/usr/bin/env python3
# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""Run the playback lifecycle trace through the Python reference registry.

This is a local-only differential oracle for the Rust parity harness. It
imports controller/media_playback.py, uses an injected deterministic clock,
normalizes opaque session/token values, and never contacts a controller,
provider, receiver, or network endpoint.
"""
from __future__ import annotations

import json
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT))

from controller.media_playback import (  # noqa: E402
    PlaybackError,
    PlaybackOwnerRegistry,
)


def error_value(error: PlaybackError) -> dict:
    return {
        "ok": False,
        "status": error.status_code,
        "message": error.message,
    }


def run_case(case: dict) -> dict:
    clock = [float(case.get("initial_clock", 1000.0))]
    registry = PlaybackOwnerRegistry(
        ttl_seconds=float(case.get("ttl_seconds", 60.0)),
        max_sessions=int(case.get("max_sessions", 4096)),
        clock=lambda: clock[0],
    )
    handles: dict[str, dict] = {}
    results = []
    for step in case["steps"]:
        op = step["op"]
        if op == "advance":
            clock[0] += float(step["seconds"])
            results.append({"ok": True, "clock": clock[0]})
        elif op == "open":
            scope = step.get("scope", "viewer:user-1")
            user = step.get("user", "user-1")
            offer_id = step.get("offer_id")
            owner_id = step.get("owner_id")
            encoder_id = step.get("encoder_id")
            destination_id = step.get("destination_id")
            try:
                opened = registry.open_session(
                    principal_scope=scope,
                    principal_user_id=user,
                    offer_id=offer_id,
                    owner_id=owner_id,
                    encoder_id=encoder_id,
                    destination_id=destination_id,
                    offer_binding=(
                        {"offer_id": offer_id} if isinstance(offer_id, str) else None
                    ),
                )
            except PlaybackError as error:
                results.append(error_value(error))
            else:
                if isinstance(step.get("as"), str):
                    handles[step["as"]] = {
                        "session_id": opened.session_id,
                        "generation": opened.generation,
                        "lease_token": opened.lease_token,
                        "scope": scope,
                        "user": user,
                    }
                results.append({
                    "ok": True,
                    "generation": opened.generation,
                    "session_nonempty": bool(opened.session_id),
                    "token_nonempty": bool(opened.lease_token),
                    "distinct_session_token": opened.session_id != opened.lease_token,
                })
        elif op == "event":
            handle = handles[step["handle"]]
            scope = step.get("scope", handle["scope"])
            user = step.get("user", handle["user"])
            session_id = step.get("session_id", handle["session_id"])
            generation = step.get("generation", handle["generation"])
            lease_token = step.get("lease_token", handle["lease_token"])
            try:
                observed = registry.record_event(
                    principal_scope=scope,
                    principal_user_id=user,
                    session_id=session_id,
                    generation=generation,
                    lease_token=lease_token,
                    sequence=step.get("sequence"),
                    event=step.get("event"),
                    position_ms=step.get("position_ms"),
                )
            except PlaybackError as error:
                results.append(error_value(error))
            else:
                results.append({"ok": True, "response": observed.event_response()})
        elif op == "read":
            handle = handles[step["handle"]]
            scope = step.get("scope", handle["scope"])
            user = step.get("user", handle["user"])
            session_id = step.get("session_id", handle["session_id"])
            try:
                observed = registry.read_session(
                    principal_scope=scope,
                    principal_user_id=user,
                    session_id=session_id,
                )
            except PlaybackError as error:
                results.append(error_value(error))
            else:
                results.append({
                    "ok": True,
                    "state": observed.state,
                    "generation": observed.generation,
                    "sequence": observed.sequence,
                    "position_ms": observed.position_ms,
                    "active": observed.active,
                    "expired": observed.expired,
                    "offer_id": observed.offer_id,
                    "owner_id": observed.owner_id,
                    "encoder_id": observed.encoder_id,
                    "destination_id": observed.destination_id,
                    "session_nonempty": bool(observed.session_id),
                })
        elif op == "invalidate":
            handle = handles[step["handle"]]
            scope = step.get("scope", handle["scope"])
            user = step.get("user", handle["user"])
            session_id = step.get("session_id", handle["session_id"])
            generation = step.get("generation")
            lease_token = step.get("lease_token")
            try:
                invalidated = registry.invalidate_session(
                    principal_scope=scope,
                    principal_user_id=user,
                    session_id=session_id,
                    generation=generation,
                    lease_token=lease_token,
                )
            except PlaybackError as error:
                results.append(error_value(error))
            else:
                results.append({"ok": True, "invalidated": invalidated})
        else:
            raise RuntimeError(f"unsupported playback trace op {op}")
    return {"id": case["id"], "steps": results}


def main() -> int:
    path = Path(sys.argv[1]) if len(sys.argv) > 1 else Path(__file__).resolve().parents[1] / "fixtures" / "playback-lifecycle-trace.json"
    trace = json.loads(path.read_text())
    output = {"cases": [run_case(case) for case in trace["cases"]]}
    json.dump(output, sys.stdout, separators=(",", ":"))
    sys.stdout.write("\n")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
