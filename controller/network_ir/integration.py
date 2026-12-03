"""Read-only snapshot registry used by the experimental N3 controller surface."""
from __future__ import annotations

from copy import deepcopy
import json
from pathlib import Path
from typing import Any

from .model import OperationResult, OperationStatus, Residual, analyze, validate_snapshot
from .linux import import_rtnetlink
from .routeros import RouterOSProvider


class ReadOnlyNetworkInventory:
    """Batch-published observations; failed refreshes never erase last-good data."""

    def __init__(self) -> None:
        self._snapshots: dict[str, dict[str, Any]] = {}
        self._refresh_errors: dict[str, str] = {}
        self._generation = 0

    @classmethod
    def from_fixture_directory(cls, directory: Path) -> "ReadOnlyNetworkInventory":
        """Load the selected successful Linux and RouterOS fixtures only."""
        registry = cls()
        linux_fixture = json.loads((directory / "n2-linux-cases.json").read_text())
        linux_case = next(c for c in linux_fixture["cases"] if c["id"] == "rtnetlink-complete")
        linux_snapshot = import_rtnetlink(
            linux_case["raw"], scope="fixture:linux", observed_at="2026-01-01T00:00:00Z"
        )
        router_fixture = json.loads((directory / "routeros-cases.json").read_text())
        router_case = next(c for c in router_fixture["cases"] if c["id"] == "success")
        router_snapshot = RouterOSProvider().import_snapshot(
            router_case["raw"], scope="fixture:routeros"
        )
        registry.publish_batch({
            "fixture:linux": linux_snapshot,
            "fixture:routeros": router_snapshot,
        })
        return registry

    def publish_batch(self, snapshots: dict[str, dict[str, Any]]) -> None:
        checked: dict[str, dict[str, Any]] = {}
        for key, snapshot in snapshots.items():
            errors = validate_snapshot(snapshot)
            if errors:
                raise ValueError(f"invalid network snapshot {key}: {errors[0]}")
            if snapshot["scope"] != key:
                raise ValueError(f"snapshot scope mismatch for {key}")
            checked[key] = deepcopy(snapshot)
        # Validate the whole batch before publishing any part of it.
        self._snapshots.update(checked)
        for key in checked:
            self._refresh_errors.pop(key, None)
        self._generation += 1

    def record_refresh_failure(self, scope: str, reason: str = "observation refresh failed") -> None:
        """Intentionally retain any prior good snapshot for this scope."""
        self._refresh_errors[scope] = reason

    def refresh_error(self, scope: str) -> str | None:
        return self._refresh_errors.get(scope)

    def get(self, scope: str) -> dict[str, Any] | None:
        snapshot = self._snapshots.get(scope)
        return deepcopy(snapshot) if snapshot is not None else None

    def list(self) -> list[dict[str, Any]]:
        return [deepcopy(snapshot) for _, snapshot in sorted(self._snapshots.items())]

    def refresh_status(self) -> dict[str, str]:
        return dict(self._refresh_errors)

    @property
    def generation(self) -> int:
        return self._generation

    def evaluate(self, scope: str, *, operation: str, now: str) -> OperationResult:
        snapshot = self._snapshots.get(scope)
        if snapshot is None:
            return OperationResult(
                operation, OperationStatus.INDETERMINATE,
                (Residual(operation, "No observation is available for this scope.",
                          "Import a complete scoped observation."),),
            )
        result = analyze(deepcopy(snapshot), now=now, operation=operation)
        if operation in {"display-flow", "management-isolation"}:
            # N1/N2 snapshots presently do not model an end-to-end path claim.
            return OperationResult(
                operation, OperationStatus.INDETERMINATE,
                result.residuals + (Residual(
                    operation,
                    "The current snapshot does not contain explicit end-to-end flow evidence.",
                    "Add scoped topology, selectors, enforcement points, and observation evidence.",
                ),),
            )
        return result
