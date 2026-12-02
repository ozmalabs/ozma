# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""Bounded, owner-scoped in-memory queue for node clipboard synchronization."""

from __future__ import annotations

from collections import deque
from dataclasses import dataclass

MAX_CLIPBOARD_BYTES = 64 * 1024
MAX_EVENTS_PER_OWNER = 50


@dataclass(frozen=True)
class ClipboardSyncEvent:
    cursor: int
    source_node: str
    text: str


class ClipboardSyncQueue:
    """Keep only recent text updates, separated by explicit node owner."""

    def __init__(self, max_events_per_owner: int = MAX_EVENTS_PER_OWNER):
        self._max_events = max(1, int(max_events_per_owner))
        self._events: dict[str, deque[ClipboardSyncEvent]] = {}
        self._next_cursor: dict[str, int] = {}
        self._last_revision: dict[tuple[str, str], int] = {}
        self._last_payload: dict[tuple[str, str], tuple[int, str, int]] = {}
        self._last_text: dict[str, str] = {}

    def publish(self, owner_id: str, node_id: str, revision: int, text: str) -> int:
        if not owner_id:
            raise ValueError("clipboard sync requires an explicitly owned node")
        if not node_id:
            raise ValueError("node id must not be empty")
        if revision < 1:
            raise ValueError("revision must be a positive integer")
        if "\x00" in text:
            raise ValueError("clipboard text must not contain NUL bytes")
        if len(text.encode("utf-8")) > MAX_CLIPBOARD_BYTES:
            raise ValueError(f"clipboard text exceeds {MAX_CLIPBOARD_BYTES} bytes")

        revision_key = (owner_id, node_id)
        previous_revision = self._last_revision.get(revision_key, 0)
        if revision == previous_revision:
            previous = self._last_payload.get(revision_key)
            if previous is not None and previous[1] == text:
                return previous[2]
            raise ValueError("clipboard revision was already used for different text")
        self._last_revision[revision_key] = revision

        # A peer applying this update will report the same text on its next
        # poll. Advance its revision but do not enqueue an echo.
        if self._last_text.get(owner_id) == text:
            cursor = self._next_cursor.get(owner_id, 0)
            self._last_payload[revision_key] = (revision, text, cursor)
            return cursor

        cursor = self._next_cursor.get(owner_id, 0) + 1
        self._next_cursor[owner_id] = cursor
        queue = self._events.setdefault(owner_id, deque(maxlen=self._max_events))
        queue.append(ClipboardSyncEvent(cursor, node_id, text))
        self._last_text[owner_id] = text
        self._last_payload[revision_key] = (revision, text, cursor)
        return cursor

    def poll(self, owner_id: str, node_id: str, after: int) -> tuple[int, list[ClipboardSyncEvent]]:
        cursor = self._next_cursor.get(owner_id, 0)
        queue = self._events.get(owner_id, ())
        latest = queue[-1] if queue else None
        # Clipboard state is latest-value data; replaying stale intermediate
        # clips after a disconnected node returns would be surprising.
        events = [latest] if latest and latest.cursor > after and latest.source_node != node_id else []
        return cursor, events
