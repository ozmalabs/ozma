# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""Process-local evidence of controller active-node changes only."""

from collections import deque
import time


MAX_TRANSITIONS = 32


def _valid_id(value: object) -> bool:
    return (isinstance(value, str) and 0 < len(value) <= 255
            and value.isprintable() and value == value.strip())


class FocusHistory:
    """Keep only the uninterrupted tail of one user's global focus changes.

    The first activation establishes an anchor. A different actor cannot
    inherit that anchor even if both actors can access the same nodes.
    """

    def __init__(self) -> None:
        self._user_id: str | None = None
        self._anchor: str | None = None
        self._changes: deque[tuple[str, str, float]] = deque(maxlen=MAX_TRANSITIONS)

    def clear(self) -> None:
        self._user_id = self._anchor = None
        self._changes.clear()

    def forget_node(self, node_id: str) -> None:
        # A re-registration under the same name must not revive old evidence.
        if self._anchor == node_id:
            self.clear()
            return
        for index in range(len(self._changes) - 1, -1, -1):
            if node_id in self._changes[index][:2]:
                for _ in range(index + 1):
                    self._changes.popleft()
                break

    def record(self, previous: str | None, current: str, *, user_id: str | None) -> None:
        if previous == current:
            return
        if not _valid_id(user_id) or not _valid_id(current):
            self.clear()
            return
        if user_id != self._user_id or previous != self._anchor:
            self.clear()
        elif previous is not None:
            self._changes.append((previous, current, time.time()))
        self._user_id = user_id
        self._anchor = current

    def recent(self, *, user_id: str, visible_node_ids: set[str] | frozenset[str],
               active_node_id: str | None) -> list[dict]:
        """Newest first. Supply authenticated identity and current permission scope.

        Stop at the first inaccessible endpoint: skipping over it would imply
        a continuous history that the caller cannot verify.
        """
        if (not _valid_id(user_id) or user_id != self._user_id
                or not isinstance(visible_node_ids, (set, frozenset))
                or active_node_id != self._anchor or active_node_id not in visible_node_ids):
            return []
        result = []
        for previous, current, timestamp in reversed(self._changes):
            if previous not in visible_node_ids or current not in visible_node_ids:
                break
            result.append({
                "evidence": "controller.active_node_changed",
                "from_node_id": previous,
                "to_node_id": current,
                "timestamp": timestamp,
            })
        return result
