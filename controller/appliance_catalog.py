"""One read-only HA sensor for the currently admitted display audience."""

from __future__ import annotations

import asyncio
import math
from collections.abc import Callable
from datetime import datetime, timezone

from .home_assistant_observer import HomeAssistantObserver


class SensorObservation:
    """Publish (text, UTC expiry in milliseconds) to each screen, or ('', 0).

    The owner calls revoke() on audience/grant changes, then explicitly binds a
    fresh scoped observer after admission (also required for entity renames).
    Each sink must replace its old value and enforce expiry even when offline.
    """

    def __init__(self, *screens: Callable[[str, int], None], max_age: float = 60):
        if not screens or not math.isfinite(max_age) or max_age <= 0:
            raise ValueError("Supply screens and a positive maximum age")
        self._screens = screens
        self._age = max_age
        self._task: asyncio.Task | None = None
        self._timer: asyncio.TimerHandle | None = None

    def _publish(self, text: str = "", expires: int = 0) -> None:
        if self._timer:
            self._timer.cancel()
            self._timer = None
        for screen in self._screens:
            try:
                screen(text, expires)
            except Exception:
                # A disconnected display must not prevent withdrawal elsewhere.
                continue

    def revoke(self) -> None:
        if self._task:
            self._task.cancel()
            self._task = None
        self._publish()

    def bind(self, observer: HomeAssistantObserver, entity: str) -> asyncio.Task:
        """Return the running task so the owner can supervise transport failure."""
        self.revoke()
        if observer.entities != {entity} or not entity.startswith(("sensor.", "binary_sensor.")):
            raise ValueError("Expected exactly the admitted sensor")
        self._task = asyncio.create_task(self._observe(observer, entity))
        return self._task

    async def _observe(self, observer: HomeAssistantObserver, entity: str) -> None:
        task = asyncio.current_task()
        try:
            async for record in observer.records():
                if task is not self._task:
                    return
                if record.get("instance") != observer.instance:
                    return
                if record.get("kind") == "snapshot":
                    states = record["states"]
                    state = states[0] if len(states) == 1 else None
                elif record.get("kind") == "state_changed" and record.get("entity_id") == entity:
                    state = record["state"]
                else:
                    return
                if not state or state.get("entity_id") != entity:
                    self._publish()
                    continue
                value = state.get("state")
                updated = datetime.fromisoformat(state["last_updated"])
                age = (datetime.now(timezone.utc) - updated).total_seconds()
                if (not isinstance(value, str) or value in {"", "unknown", "unavailable"}
                        or not 0 <= age < self._age):
                    self._publish()
                    continue
                self._publish(value, int((updated.timestamp() + self._age) * 1000))
                self._timer = asyncio.get_running_loop().call_later(self._age - age, self._publish)
        finally:
            if task is self._task:
                self._task = None
                self._publish()
