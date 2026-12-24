#!/usr/bin/env python3
"""In-memory synthetic provider observer for J13 capture.

Parses only structured JSON message content to recover exact fixture marker
IDs and roles. Stores no request bodies, headers, message text, credentials or
paths; only numeric IDs, counts, roles, sizes and typed evidence flags.
"""

from __future__ import annotations

import io
import json
import re
import threading
from contextlib import contextmanager
from http.server import BaseHTTPRequestHandler  # noqa: F401

MARKER_RE = re.compile(r"(?<![A-Za-z0-9_])(?:CTXMARK_(\d{4})|ENDREPLY(\d{4}))(?![0-9])")
RAW_MARKER_RE = re.compile(rb"(?:CTXMARK_(\d{4})|ENDREPLY(\d{4}))")
SAFE_TYPE_RE = re.compile(r"^[A-Za-z0-9_-]{1,32}$")


def _safe_type(value) -> str:
    if isinstance(value, str) and SAFE_TYPE_RE.match(value):
        return value
    return "other"


def _iter_content_strings(value):
    if isinstance(value, str):
        yield value
    elif isinstance(value, list):
        for item in value:
            yield from _iter_content_strings(item)
    elif isinstance(value, dict):
        for item in value.values():
            yield from _iter_content_strings(item)


def _scan_markers(text: str) -> tuple[list[int], list[int]]:
    prompt_ids: list[int] = []
    reply_ids: list[int] = []
    for match in MARKER_RE.finditer(text):
        if match.group(1) is not None:
            prompt_ids.append(int(match.group(1)))
        else:
            reply_ids.append(int(match.group(2)))
    return prompt_ids, reply_ids


def parse_request_body(body: bytes) -> dict:
    """Return only derived marker/order/type/size evidence for one request."""
    input_tokens = max(1, len(body) // 4)
    missing: list[str] = []
    ambiguous: list[str] = []
    messages: list[dict] = []
    content_type_counts: dict[str, int] = {}
    system_present = False
    excluded_system_markers = 0
    try:
        data = json.loads(body.decode("utf-8"))
    except (UnicodeDecodeError, ValueError):
        return {
            "input_tokens": input_tokens,
            "messages": [],
            "ok": False,
            "missing": ["json_decode_error"],
            "ambiguous": [],
            "content_type_counts": {},
            "system_present": False,
            "excluded_system_marker_count": 0,
            "role_marker_conflict_count": 0,
            "quoted_prompt_marker_count": 0,
            "quoted_reply_marker_count": 0,
            "prompt_marker_count": 0,
            "reply_marker_count": 0,
            "message_count": 0,
            "raw_only_marker_count": 0,
        }
    if not isinstance(data, dict):
        return {
            "input_tokens": input_tokens,
            "messages": [],
            "ok": False,
            "missing": ["json_not_object"],
            "ambiguous": [],
            "content_type_counts": {},
            "system_present": False,
            "excluded_system_marker_count": 0,
            "role_marker_conflict_count": 0,
            "quoted_prompt_marker_count": 0,
            "quoted_reply_marker_count": 0,
            "prompt_marker_count": 0,
            "reply_marker_count": 0,
            "message_count": 0,
            "raw_only_marker_count": 0,
        }
    system_present = "system" in data
    if system_present:
        system_value = data.get("system")
        for text in _iter_content_strings(system_value):
            p_ids, r_ids = _scan_markers(text)
            excluded_system_markers += len(p_ids) + len(r_ids)
    raw_messages = data.get("messages")
    if not isinstance(raw_messages, list):
        missing.append("messages_missing_or_not_list")
        raw_messages = []
    elif not raw_messages:
        missing.append("messages_empty")

    all_prompt_ids: list[int] = []
    all_reply_ids: list[int] = []
    direct_user_prompt_ids: list[int] = []
    for raw_msg in raw_messages:
        if not isinstance(raw_msg, dict):
            missing.append("invalid_message_entry")
            role = "other"
            content = None
        else:
            role_raw = raw_msg.get("role")
            if role_raw in ("user", "assistant"):
                role = role_raw
            else:
                role = "other"
            content = raw_msg.get("content")
        message_types: dict[str, int] = {}
        if isinstance(content, str):
            message_types["text"] = 1
            strings = [content]
        elif isinstance(content, list):
            strings = []
            for block in content:
                if isinstance(block, dict):
                    block_type = _safe_type(block.get("type"))
                elif isinstance(block, str):
                    block_type = "text"
                else:
                    block_type = "other"
                message_types[block_type] = message_types.get(block_type, 0) + 1
                strings.extend(_iter_content_strings(block))
        elif isinstance(content, dict):
            block_type = _safe_type(content.get("type"))
            message_types[block_type] = 1
            strings = list(_iter_content_strings(content))
        else:
            strings = []
        prompt_ids: list[int] = []
        reply_ids: list[int] = []
        content_chars = 0
        for text in strings:
            content_chars += len(text)
            p_ids, r_ids = _scan_markers(text)
            prompt_ids.extend(p_ids)
            reply_ids.extend(r_ids)
        direct_prompt_ids = prompt_ids if role == "user" else []
        direct_reply_ids = reply_ids if role == "assistant" else []
        quoted_prompt_ids = prompt_ids if role != "user" else []
        quoted_reply_ids = reply_ids if role != "assistant" else []
        role_marker_conflict = bool(
            (role == "user" and reply_ids)
            or (role == "assistant" and prompt_ids)
            or (role == "other" and (prompt_ids or reply_ids))
        )
        all_prompt_ids.extend(prompt_ids)
        all_reply_ids.extend(reply_ids)
        direct_user_prompt_ids.extend(direct_prompt_ids)
        for key, count in message_types.items():
            content_type_counts[key] = content_type_counts.get(key, 0) + count
        messages.append(
            {
                "role": role,
                "prompt_ids": prompt_ids,
                "reply_ids": reply_ids,
                "direct_prompt_ids": direct_prompt_ids,
                "direct_reply_ids": direct_reply_ids,
                "quoted_prompt_ids": quoted_prompt_ids,
                "quoted_reply_ids": quoted_reply_ids,
                "role_marker_conflict": role_marker_conflict,
                "content_types": message_types,
                "content_chars": content_chars,
            }
        )

    raw_only_ids: set[int] = set()
    for match in RAW_MARKER_RE.finditer(body):
        if match.group(1) is not None:
            raw_only_ids.add(int(match.group(1)))
        else:
            raw_only_ids.add(int(match.group(2)))
    json_ids = set(all_prompt_ids) | set(all_reply_ids)
    raw_only_marker_count = len(raw_only_ids - json_ids)

    # Turn evidence is checked by the observer at append time against record
    # last_turn (supplied by the unchanged sustained server).
    role_marker_conflict_count = sum(
        1 for m in messages if m["role_marker_conflict"]
    )
    quoted_prompt_marker_count = sum(
        len(m["quoted_prompt_ids"]) for m in messages
    )
    quoted_reply_marker_count = sum(
        len(m["quoted_reply_ids"]) for m in messages
    )
    if quoted_prompt_marker_count or quoted_reply_marker_count:
        ambiguous.append("markers_outside_direct_roles")
    if raw_only_marker_count:
        ambiguous.append("markers_outside_json_messages")
    if excluded_system_markers:
        ambiguous.append("system_markers_excluded")
    ok = not missing
    return {
        "input_tokens": input_tokens,
        "messages": messages,
        "ok": ok,
        "missing": missing,
        "ambiguous": ambiguous,
        "content_type_counts": content_type_counts,
        "system_present": system_present,
        "excluded_system_marker_count": excluded_system_markers,
        "role_marker_conflict_count": role_marker_conflict_count,
        "quoted_prompt_marker_count": quoted_prompt_marker_count,
        "quoted_reply_marker_count": quoted_reply_marker_count,
        "prompt_marker_count": len(all_prompt_ids),
        "reply_marker_count": len(all_reply_ids),
        "message_count": len(messages),
        "raw_only_marker_count": raw_only_marker_count,
        "direct_user_prompt_ids": direct_user_prompt_ids,
    }


def finalize_observation(observation: dict, turn) -> dict:
    """Apply turn-consistency evidence once record last_turn is known."""
    obs = dict(observation)
    missing = list(obs.get("missing", []))
    ambiguous = list(obs.get("ambiguous", []))
    all_prompt_ids: list[int] = []
    for msg in obs.get("messages", []):
        all_prompt_ids.extend(msg.get("prompt_ids", []))
    direct_user = obs.get("direct_user_prompt_ids", [])
    if not isinstance(turn, int):
        missing.append("turn_missing")
    else:
        if turn not in all_prompt_ids:
            missing.append("turn_marker_missing_from_json_messages")
        elif turn not in direct_user:
            ambiguous.append("turn_marker_not_in_direct_user_role")
    obs.pop("direct_user_prompt_ids", None)
    obs["missing"] = missing
    obs["ambiguous"] = sorted(set(ambiguous))
    obs["ok"] = not missing
    return obs


class ObservingHistory(list):
    def __init__(self, observer, thread_state):
        super().__init__()
        self._observer = observer
        self._thread_state = thread_state

    def append(self, record):
        observation = getattr(self._thread_state, "observation", None)
        if observation is not None:
            self._observer.add(record, observation)
            self._thread_state.observation = None
        super().append(record)


class ObserverState:
    def __init__(self, arm: str):
        self.arm = arm
        self.lock = threading.Lock()
        self.requests: list[dict] = []

    def add(self, record: dict, observation: dict) -> None:
        final = finalize_observation(observation, record.get("last_turn"))
        entry = {
            "index": int(record.get("request_index", len(self.requests) + 1)) - 1,
            "turn": record.get("last_turn"),
            "request_bytes": int(record.get("request_bytes", 0)),
            "input_tokens": int(final.get("input_tokens", 1)),
            "messages": final.get("messages", []),
            "ok": bool(final.get("ok")),
            "kind": record.get("kind", "other"),
            "message_count": int(final.get("message_count", 0)),
            "content_type_counts": final.get("content_type_counts", {}),
            "prompt_marker_count": int(final.get("prompt_marker_count", 0)),
            "reply_marker_count": int(final.get("reply_marker_count", 0)),
            "role_marker_conflict_count": int(
                final.get("role_marker_conflict_count", 0)
            ),
            "quoted_prompt_marker_count": int(
                final.get("quoted_prompt_marker_count", 0)
            ),
            "quoted_reply_marker_count": int(
                final.get("quoted_reply_marker_count", 0)
            ),
            "system_present": bool(final.get("system_present")),
            "excluded_system_marker_count": int(
                final.get("excluded_system_marker_count", 0)
            ),
            "raw_only_marker_count": int(final.get("raw_only_marker_count", 0)),
            "missing": final.get("missing", []),
            "ambiguous": final.get("ambiguous", []),
        }
        with self.lock:
            self.requests.append(entry)

    def sidecar(self) -> dict:
        with self.lock:
            requests = list(self.requests)
        return {"schema": 1, "arm": self.arm, "requests": requests}

    def summary(self) -> dict:
        with self.lock:
            requests = list(self.requests)
        return {
            "arm": self.arm,
            "request_count": len(requests),
            "ok_count": sum(1 for r in requests if r["ok"]),
            "not_ok_count": sum(1 for r in requests if not r["ok"]),
            "missing_codes": sorted(
                {code for r in requests for code in r.get("missing", [])}
            ),
            "ambiguous_codes": sorted(
                {code for r in requests for code in r.get("ambiguous", [])}
            ),
            "content_type_counts": {
                key: sum(r.get("content_type_counts", {}).get(key, 0) for r in requests)
                for key in sorted(
                    {
                        key
                        for r in requests
                        for key in r.get("content_type_counts", {})
                    }
                )
            },
            "missing_request_count": sum(
                1 for r in requests if r.get("missing")
            ),
            "ambiguous_request_count": sum(
                1 for r in requests if r.get("ambiguous")
            ),
        }


def make_observing_model(base_model):
    thread_state = threading.local()

    class ObservingModel(base_model):
        def do_POST(self):
            try:
                length = int(self.headers.get("Content-Length", "0"))
                if length < 0:
                    raise ValueError
            except (ValueError, TypeError):
                return super().do_POST()
            try:
                body = self.rfile.read(length) if length else b""
            except Exception:
                return super().do_POST()
            observation = parse_request_body(body)
            original_rfile = self.rfile
            self.rfile = io.BytesIO(body)
            thread_state.observation = observation
            try:
                super().do_POST()
            finally:
                self.rfile = original_rfile
                thread_state.observation = None

    return ObservingModel, thread_state


def make_observing_model_server(sustained, observer: ObserverState):
    model_class, thread_state = make_observing_model(sustained.SustainedModel)

    @contextmanager
    def observing_model_server(lines: int):
        server = sustained.SustainedHTTPServer(("127.0.0.1", 0), model_class)
        server.lines = lines
        server.history = ObservingHistory(observer, thread_state)
        server.history_lock = threading.Lock()
        server.fixture_issues = []
        server.fixture_lock = threading.Lock()
        server.fallback_reply = "OK"
        thread = threading.Thread(target=server.serve_forever, daemon=True)
        thread.start()
        try:
            yield server
        finally:
            server.shutdown()
            server.server_close()
            thread.join(timeout=3)

    return observing_model_server
