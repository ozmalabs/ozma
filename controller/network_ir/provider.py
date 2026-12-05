"""N1 provider boundary: JSON-compatible input and explicit operation result."""
from __future__ import annotations

from typing import Any, Protocol

from .model import OperationResult


class Provider(Protocol):
    """Adapters import provider data to a snapshot, then lower one operation.

    ``import_snapshot(raw, scope)`` returns a validated JSON-shaped snapshot;
    it must preserve unknown data, set evidence status/freshness, and never
    turn read failure into an empty complete snapshot. ``evaluate(snapshot,
    operation, now)`` returns exact/unsupported/indeterminate with residuals.
    No method here implies authorization or performs writes.
    """

    def import_snapshot(self, raw: Any, *, scope: str) -> dict[str, Any]: ...

    def evaluate(self, snapshot: dict[str, Any], *, operation: str,
                 now: str) -> OperationResult: ...
