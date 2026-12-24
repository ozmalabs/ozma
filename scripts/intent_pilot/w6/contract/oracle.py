"""Independent expected results for the W6 two-tenant read contract.

This module does not import the fixture server, the browser recorder, or the
Rust replay crate. It computes expected response envelopes, ordered row tuples,
accessible names, keyboard focus order, empty/error views and sanitized L1
trace records directly from the synthetic seed records.
"""

from __future__ import annotations

import copy
import hashlib

from seed import PROFILES, WIRE_TENANT, seed

# Browser focus after an asynchronous busy cycle is not timing-guaranteed:
# a button disabled during the request may keep or lose focus when re-enabled.
# The oracle accepts only these safe, independently specified focus outcomes;
# the keyboard focus order is compared exactly separately.
FOCUS_AFTER_ACTION = {
    "open": {"BODY"},
    "older": {"BODY"},
    "events": {"BODY", "events"},
    "switch_b": {"BODY", "b"},
    "return_a": {"a"},
}


def sha256_text(value: str) -> str:
    return hashlib.sha256(value.encode("utf-8")).hexdigest()


def _history_response(tenant_data: dict, channel: str, cursor: str) -> dict:
    channel_data = tenant_data["channels"][channel]
    page = channel_data["pages"][cursor]
    return {
        "tenant": WIRE_TENANT,
        "channel": channel,
        "seq": channel_data["seq"],
        "rows": copy.deepcopy(page["rows"]),
        "next": page["next"],
    }


def _events_response(tenant_data: dict, after: int) -> dict:
    channel_data = tenant_data["channels"]["a"]
    return {
        "tenant": WIRE_TENANT,
        "channel": "a",
        "events": [
            copy.deepcopy(event)
            for event in channel_data["events"]
            if event["seq"] > after
        ],
    }


def expected_responses(tenant: str, version: str) -> list[dict]:
    """Four response steps for the nominal read-only workflow."""
    data = seed(version)["tenants"][tenant]
    latest = _history_response(data, "a", "")
    older = _history_response(data, "a", "older")
    after = data["channels"]["a"]["seq"]
    events = _events_response(data, after)
    if data["membership"]["b"]:
        b_page = data["channels"]["b"]["pages"][""]
        switch_b = {
            "action": "switch_b",
            "method": "GET",
            "path": "/history",
            "query": {"channel": "b"},
            "status": 200,
            "body": {
                "tenant": WIRE_TENANT,
                "channel": "b",
                "seq": data["channels"]["b"]["seq"],
                "rows": copy.deepcopy(b_page["rows"]),
                "next": b_page["next"],
            },
        }
    else:
        switch_b = {
            "action": "switch_b",
            "method": "GET",
            "path": "/history",
            "query": {"channel": "b"},
            "status": 403,
            "body": {"error": "not a member"},
        }
    return [
        {
            "action": "open",
            "method": "GET",
            "path": "/history",
            "query": {"channel": "a"},
            "status": 200,
            "body": latest,
        },
        {
            "action": "older",
            "method": "GET",
            "path": "/history",
            "query": {"channel": "a", "cursor": "older"},
            "status": 200,
            "body": older,
        },
        {
            "action": "events",
            "method": "GET",
            "path": "/events",
            "query": {"channel": "a", "after": str(after)},
            "status": 200,
            "body": events,
        },
        switch_b,
    ]


def _apply_events(rows: list[dict], events: list[dict]) -> list[dict]:
    by_id = {row["id"]: copy.deepcopy(row) for row in rows}
    for event in events:
        kind = event["kind"]
        if kind == "edit":
            row = event["row"]
            if event["seq"] is None:
                raise AssertionError("event has no sequence")
            by_id[row["id"]] = copy.deepcopy(row)
        elif kind == "delete":
            del by_id[event["id"]]
        elif kind == "add":
            row = event["row"]
            by_id[row["id"]] = copy.deepcopy(row)
        else:
            raise AssertionError(f"unknown event kind {kind}")
    return [by_id[key] for key in sorted(by_id)]


def _tuple(tenant: str, channel: str, row: dict) -> dict:
    return {
        "tenant": tenant,
        "channel": channel,
        "id": row["id"],
        "revision": row["revision"],
        "author": row["author"],
        "text": row["text"],
    }


def _accessibility(
    status_text: str,
    active: str,
    controls: dict,
    rows: list[dict],
    focus_order: list[str],
) -> dict:
    return {
        "banner": {
            "heading": {
                "role": "heading",
                "name": "Demo channels",
                "level": 1,
            },
            "status": {"role": "status", "name": status_text},
        },
        "navigation": {
            "role": "navigation",
            "name": "Channels and actions",
            "buttons": [
                {
                    "id": "a",
                    "role": "button",
                    "name": "Channel a",
                    "pressed": active == "a",
                    "disabled": controls["a"] == "disabled",
                },
                {
                    "id": "b",
                    "role": "button",
                    "name": "Channel b",
                    "pressed": active == "b",
                    "disabled": controls["b"] == "disabled",
                },
                {
                    "id": "events",
                    "role": "button",
                    "name": "Apply events",
                    "pressed": None,
                    "disabled": controls["events"] == "disabled",
                },
            ],
        },
        "main": {
            "role": "main",
            "name": "Channel history",
            "list": {
                "role": "list",
                "name": "Messages",
                "items": [
                    {
                        "role": "listitem",
                        "name": f"{row['author']}: {row['text']}",
                    }
                    for row in rows
                ],
            },
            "older": {
                "id": "older",
                "role": "button",
                "name": "Load older",
                "disabled": controls["older"] == "disabled",
            },
        },
        "focus_order": list(focus_order),
    }


def _focus_order(controls: dict) -> list[str]:
    order = ["a", "b"]
    if controls["events"] == "enabled":
        order.append("events")
    order.append("rows")
    if controls["older"] == "enabled":
        order.append("older")
    return order


def _view(
    action: str,
    tenant: str,
    channel: str,
    rows: list[dict],
    seq: int | None,
    next_cursor: str | None,
    status_text: str,
    status_kind: str,
    controls: dict,
) -> dict:
    active = channel
    focus_order = _focus_order(controls)
    return {
        "action": action,
        "tenant": tenant,
        "channel": channel,
        "rows": [_tuple(tenant, channel, row) for row in rows],
        "seq": seq,
        "next": next_cursor,
        "status_text": status_text,
        "status_kind": status_kind,
        "empty": status_kind == "empty",
        "error": status_kind == "load_failed",
        "controls": copy.deepcopy(controls),
        "accessibility": _accessibility(
            status_text, active, controls, rows, focus_order
        ),
        "focus_order": focus_order,
    }


def expected_views(tenant: str, version: str) -> list[dict]:
    """Expected views after open, older, events, switch_b, cached return."""
    data = seed(version)["tenants"][tenant]
    responses = expected_responses(tenant, version)
    latest_body = responses[0]["body"]
    older_body = responses[1]["body"]
    events_body = responses[2]["body"]
    base_seq = latest_body["seq"]

    latest_rows = latest_body["rows"]
    older_plus_latest = sorted(
        older_body["rows"] + latest_rows, key=lambda row: row["id"]
    )
    after_events = _apply_events(older_plus_latest, events_body["events"])
    after_seq = base_seq + len(events_body["events"])

    views = []
    controls_open = {
        "a": "enabled",
        "b": "enabled",
        "events": "enabled",
        "older": "enabled" if latest_body["next"] else "disabled",
    }
    views.append(
        _view(
            "open",
            tenant,
            "a",
            latest_rows,
            base_seq,
            latest_body["next"],
            f"Channel a — loaded {len(latest_rows)} messages.",
            "loaded",
            controls_open,
        )
    )

    controls_after_older = {
        "a": "enabled",
        "b": "enabled",
        "events": "enabled",
        "older": "disabled",
    }
    views.append(
        _view(
            "older",
            tenant,
            "a",
            older_plus_latest,
            base_seq,
            older_body["next"],
            f"Channel a — {len(older_plus_latest)} messages loaded.",
            "older_loaded",
            controls_after_older,
        )
    )

    views.append(
        _view(
            "events",
            tenant,
            "a",
            after_events,
            after_seq,
            None,
            (
                f"Channel a — applied {len(events_body['events'])} event"
                f"{'' if len(events_body['events']) == 1 else 's'}, "
                f"sequence {after_seq}."
            ),
            "events_applied",
            controls_after_older,
        )
    )

    if data["membership"]["b"]:
        controls_b_empty = {
            "a": "enabled",
            "b": "enabled",
            "events": "enabled",
            "older": "disabled",
        }
        views.append(
            _view(
                "switch_b",
                tenant,
                "b",
                [],
                data["channels"]["b"]["seq"],
                None,
                "Channel b — loaded 0 messages.",
                "empty",
                controls_b_empty,
            )
        )
    else:
        controls_b_error = {
            "a": "enabled",
            "b": "enabled",
            "events": "disabled",
            "older": "disabled",
        }
        views.append(
            _view(
                "switch_b",
                tenant,
                "b",
                [],
                None,
                None,
                "Channel b — load failed: HTTP 403",
                "load_failed",
                controls_b_error,
            )
        )

    views.append(
        _view(
            "return_a",
            tenant,
            "a",
            after_events,
            after_seq,
            None,
            (
                f"Channel a — {len(after_events)} messages, "
                f"sequence {after_seq}."
            ),
            "cached_return",
            controls_after_older,
        )
    )
    return views


def _sanitize_row(row: dict) -> dict:
    return {
        "id": row["id"],
        "revision": row["revision"],
        "author_sha256": sha256_text(row["author"]),
        "text_sha256": sha256_text(row["text"]),
        "text_length": len(row["text"]),
    }


def expected_sanitized_body(step: dict) -> dict:
    if step["status"] != 200:
        return {"status": step["status"], "error_code": "not_a_member"}
    body = step["body"]
    if step["path"] == "/history":
        return {
            "tenant": body["tenant"],
            "channel": body["channel"],
            "seq": body["seq"],
            "next": body["next"],
            "rows": [_sanitize_row(row) for row in body["rows"]],
        }
    events = []
    for event in body["events"]:
        item = {"kind": event["kind"], "seq": event["seq"]}
        if event["kind"] == "delete":
            item["id"] = event["id"]
        else:
            item["row"] = _sanitize_row(event["row"])
        events.append(item)
    return {
        "tenant": body["tenant"],
        "channel": body["channel"],
        "events": events,
    }


def expected_sanitized_requests(tenant: str, version: str) -> list[dict]:
    requests = []
    for step in expected_responses(tenant, version):
        query = step["query"]
        requests.append(
            {
                "kind": "request",
                "tenant": tenant,
                "profile": PROFILES[tenant],
                "method": "GET",
                "route": step["path"],
                "query_keys": sorted(query),
                "query": copy.deepcopy(query),
                "status": step["status"],
                "body_sanitized": expected_sanitized_body(step),
            }
        )
    return requests


def expected_sanitized_views(tenant: str, version: str) -> list[dict]:
    views = []
    for view in expected_views(tenant, version):
        if view["action"] == "return_a":
            # No network request on cached return; recorder still captures view.
            pass
        rows = []
        for row in view["rows"]:
            name = f"{row['author']}: {row['text']}"
            rows.append(
                {
                    "id": row["id"],
                    "revision": row["revision"],
                    "author_sha256": sha256_text(row["author"]),
                    "text_sha256": sha256_text(row["text"]),
                    "accessible_name_sha256": sha256_text(name),
                    "text_length": len(row["text"]),
                }
            )
        views.append(
            {
                "kind": "view",
                "tenant": tenant,
                "profile": PROFILES[tenant],
                "action": view["action"],
                "channel": view["channel"],
                "aria_pressed": view["channel"],
                "rows": rows,
                "status_kind": view["status_kind"],
                "status_text": view["status_text"],
                "controls": copy.deepcopy(view["controls"]),
                # focus is checked against FOCUS_AFTER_ACTION separately
            }
        )
    return views


def expected_server_snapshot(tenant: str, version: str) -> dict:
    data = seed(version)["tenants"][tenant]
    return {
        "read_markers": copy.deepcopy(data["read_markers"]),
        "presence": copy.deepcopy(data["presence"]),
        "mutation_log": copy.deepcopy(data["mutation_log"]),
    }
