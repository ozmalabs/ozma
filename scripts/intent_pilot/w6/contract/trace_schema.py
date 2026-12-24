"""Independent Python validator for the sanitized browser-local L1 trace."""

from __future__ import annotations

import json
import re
from pathlib import Path

HERE = Path(__file__).resolve().parent
SCHEMA = json.loads((HERE / "recorder_schema.json").read_text(encoding="utf-8"))
SHA256_RE = re.compile(SCHEMA["sha256_pattern"])


def _plain(value) -> bool:
    return isinstance(value, dict)


def _exact_keys(obj, keys, required=None) -> bool:
    if not _plain(obj):
        return False
    required = keys if required is None else required
    return set(obj) <= set(keys) and set(required) <= set(obj)


def _string(value, max_len=None) -> bool:
    return (
        isinstance(value, str)
        and len(value) <= (max_len or SCHEMA["max_string"])
        and "\r" not in value
        and "\n" not in value
    )


def _no_forbidden(value) -> bool:
    if isinstance(value, list):
        return all(_no_forbidden(item) for item in value)
    if not _plain(value):
        return True
    for key, item in value.items():
        if key in SCHEMA["forbidden_keys"]:
            return False
        if not _no_forbidden(item):
            return False
    return True


def _row_ok(row, keys) -> bool:
    if not _exact_keys(row, keys):
        return False
    return (
        isinstance(row.get("id"), int)
        and not isinstance(row.get("id"), bool)
        and row["id"] > 0
        and isinstance(row.get("revision"), int)
        and row["revision"] >= 0
        and isinstance(row.get("author_sha256"), str)
        and SHA256_RE.fullmatch(row["author_sha256"]) is not None
        and isinstance(row.get("text_sha256"), str)
        and SHA256_RE.fullmatch(row["text_sha256"]) is not None
        and isinstance(row.get("text_length"), int)
        and row["text_length"] >= 0
        and (
            "accessible_name_sha256" not in keys
            or (
                isinstance(row.get("accessible_name_sha256"), str)
                and SHA256_RE.fullmatch(row["accessible_name_sha256"]) is not None
            )
        )
    )


def _history_body_ok(body) -> bool:
    if not _exact_keys(body, ["tenant", "channel", "seq", "next", "rows"]):
        return False
    return (
        _string(body.get("tenant"), 32)
        and _string(body.get("channel"), 32)
        and isinstance(body.get("seq"), int)
        and body["seq"] >= 0
        and (body.get("next") is None or _string(body.get("next"), 64))
        and isinstance(body.get("rows"), list)
        and len(body["rows"]) <= 256
        and all(_row_ok(row, SCHEMA["row_keys"]) for row in body["rows"])
    )


def _events_body_ok(body) -> bool:
    if not _exact_keys(body, ["tenant", "channel", "events"]):
        return False
    if not (
        _string(body.get("tenant"), 32)
        and _string(body.get("channel"), 32)
        and isinstance(body.get("events"), list)
        and len(body["events"]) <= 256
    ):
        return False
    for event in body["events"]:
        if not _plain(event):
            return False
        if event.get("kind") == "delete":
            if not _exact_keys(event, ["kind", "seq", "id"]):
                return False
            if not (
                isinstance(event.get("seq"), int)
                and isinstance(event.get("id"), int)
                and event["id"] > 0
            ):
                return False
        elif event.get("kind") in ("edit", "add"):
            if not _exact_keys(event, ["kind", "seq", "row"]):
                return False
            if not isinstance(event.get("seq"), int):
                return False
            if not _row_ok(event.get("row"), SCHEMA["row_keys"]):
                return False
        else:
            return False
    return True


def _request_ok(entry) -> bool:
    allowed = SCHEMA["common_entry_keys"] + SCHEMA["kinds"]["request"]
    if not _exact_keys(entry, allowed):
        return False
    if entry.get("method") not in SCHEMA["allowed_methods"]:
        return False
    if entry.get("route") not in SCHEMA["allowed_routes"]:
        return False
    qkeys = entry.get("query_keys")
    if not isinstance(qkeys, list) or any(
        key not in SCHEMA["allowed_query_keys"] for key in qkeys
    ):
        return False
    query = entry.get("query")
    if not _exact_keys(query, qkeys):
        return False
    if not all(_string(query[key], 64) for key in qkeys):
        return False
    status = entry.get("status")
    if not isinstance(status, int) or isinstance(status, bool) or not 0 <= status <= 599:
        return False
    body = entry.get("body_sanitized")
    if not _plain(body):
        return False
    if "error_code" in body:
        return (
            _exact_keys(body, ["status", "error_code"])
            and isinstance(body.get("status"), int)
            and not isinstance(body.get("status"), bool)
            and _string(body["error_code"], 64)
        )
    if entry["route"] == "/history":
        return _history_body_ok(body)
    if entry["route"] == "/events":
        return _events_body_ok(body)
    return False


def _view_ok(entry) -> bool:
    allowed = SCHEMA["common_entry_keys"] + SCHEMA["kinds"]["view"]
    if not _exact_keys(entry, allowed):
        return False
    if not all(
        _string(entry.get(key), limit)
        for key, limit in (
            ("action", 32),
            ("channel", 32),
            ("aria_pressed", 32),
            ("status_kind", 32),
            ("status_text", 256),
            ("focus", 32),
        )
    ):
        return False
    rows = entry.get("rows")
    if not isinstance(rows, list) or len(rows) > 256:
        return False
    if not all(_row_ok(row, SCHEMA["view_row_keys"]) for row in rows):
        return False
    controls = entry.get("controls")
    if not _exact_keys(controls, SCHEMA["control_keys"]):
        return False
    return all(controls[key] in ("enabled", "disabled") for key in SCHEMA["control_keys"])


def validate_trace(trace) -> bool:
    if not _exact_keys(trace, SCHEMA["top_keys"]):
        return False
    if trace.get("schema_version") != SCHEMA["schema_version"]:
        return False
    binding = trace.get("binding")
    if not _exact_keys(binding, SCHEMA["binding_keys"]):
        return False
    if not (
        _string(binding.get("tenant"), 64) and _string(binding.get("profile"), 128)
    ):
        return False
    entries = trace.get("entries")
    if not isinstance(entries, list) or len(entries) > SCHEMA["max_entries"]:
        return False
    if not _no_forbidden(trace):
        return False
    for entry in entries:
        if not _plain(entry):
            return False
        if entry.get("tenant") != binding["tenant"] or entry.get(
            "profile"
        ) != binding["profile"]:
            return False
        kind = entry.get("kind")
        if kind == "gesture":
            allowed = SCHEMA["common_entry_keys"] + SCHEMA["kinds"]["gesture"]
            if not _exact_keys(entry, allowed) or not _string(entry.get("action"), 32):
                return False
        elif kind == "request":
            if not _request_ok(entry):
                return False
        elif kind == "view":
            if not _view_ok(entry):
                return False
        else:
            return False
    return True
