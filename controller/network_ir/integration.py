"""Read-only snapshot registry used by the experimental N3 controller surface."""
from __future__ import annotations

from copy import deepcopy
from datetime import datetime, timezone
import json
from pathlib import Path
from typing import Any

from .flow_fixture import FLOW_OPERATIONS, evaluate_fixture_flow
from .linux import import_rtnetlink
from .model import FlowFinding, OperationResult, OperationStatus, Residual, analyze, validate_snapshot
from .routeros import RouterOSProvider


class ReadOnlyNetworkInventory:
    """Batch-published observations; failed refreshes never erase last-good data."""

    def __init__(self) -> None:
        self._snapshots: dict[str, dict[str, Any]] = {}
        self._flow_vectors: dict[str, dict[str, Any]] = {}
        self._refresh_errors: dict[str, str] = {}
        self._generation = 0

    @classmethod
    def from_fixture_directory(cls, directory: Path) -> "ReadOnlyNetworkInventory":
        """Load inventory fixtures and, if present, the shared synthetic flow vector."""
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
        snapshots = {"fixture:linux": linux_snapshot, "fixture:routeros": router_snapshot}
        flow_vectors = {}
        flow_file = directory / "n3-flow-vector.json"
        if flow_file.is_file():
            vector = json.loads(flow_file.read_text())
            providers = vector.pop("providers")
            # This timestamps the fixture replay, never a provider capture.
            replayed_at = datetime.now(timezone.utc).isoformat()
            linux = providers["linux"]
            routeros = providers["routeros"]
            flow_snapshots = {
                linux["scope"]: import_rtnetlink(linux["raw"], scope=linux["scope"], observed_at=replayed_at),
                routeros["scope"]: RouterOSProvider().import_snapshot(routeros["raw"], scope=routeros["scope"]),
            }
            for provider in (linux, routeros):
                evidence = flow_snapshots[provider["scope"]]["evidence"]
                evidence.update(observed_at=replayed_at, revision=vector["version"], synthetic_replay=True)
            snapshots.update(flow_snapshots)
            flow_vectors = {
                provider["scope"]: {**vector, "scope": provider["scope"], "attachments": provider["attachments"]}
                for provider in (linux, routeros)
            }
        registry.publish_batch(snapshots)
        registry._flow_vectors = flow_vectors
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
            self._flow_vectors.pop(key, None)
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
                FlowFinding("indeterminate", "unknown") if operation in FLOW_OPERATIONS else None,
            )
        if operation in FLOW_OPERATIONS:
            return evaluate_fixture_flow(
                snapshot, self._flow_vectors.get(scope), operation=operation, now=now,
                refresh_failed=scope in self._refresh_errors,
            )
        return analyze(snapshot, now=now, operation=operation)
