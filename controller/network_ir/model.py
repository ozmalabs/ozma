"""Language-neutral JSON-shaped Network IR and its N1 structural validators.

These dataclasses document the shape; serialized fixtures use ordinary JSON.
Provider input: an operation, its scoped target, and an immutable snapshot.
Provider output: status, affected scope, evidence and residuals; never a bare
success boolean. This package performs no I/O and grants no write authority.
"""

from __future__ import annotations

from dataclasses import dataclass
from datetime import datetime
from enum import Enum
from typing import Any


@dataclass(frozen=True)
class InterfaceRef:
    """Administrative identity is independent of a mutable display name."""

    resource_id: str
    scope: str
    name: str
    connector_id: str | None = None
    directional_ports: tuple[str, ...] = ()


class EvidenceStatus(str, Enum):
    COMPLETE = "complete"
    PARTIAL = "partial"
    UNAVAILABLE = "unavailable"


@dataclass(frozen=True)
class Evidence:
    source: str
    scope: str
    status: EvidenceStatus
    observed_at: str
    max_age_seconds: int
    revision: str | None = None


@dataclass(frozen=True)
class Extension:
    namespace: str
    name: str
    critical: bool
    value: Any


class OperationStatus(str, Enum):
    EXACT = "exact"
    UNSUPPORTED = "unsupported"
    INDETERMINATE = "indeterminate"


@dataclass(frozen=True)
class Residual:
    requirement: str
    reason: str
    recourse: str


@dataclass(frozen=True)
class FlowFinding:
    verdict: str
    coverage: str
    basis: str | None = None
    enforcement_point: str | None = None
    policy_decision: str | None = None


@dataclass(frozen=True)
class OperationResult:
    operation: str
    status: OperationStatus
    residuals: tuple[Residual, ...] = ()
    finding: FlowFinding | None = None


def validate_snapshot(snapshot: dict[str, Any]) -> list[str]:
    """Return deterministic structural/semantic errors; never silently repair."""
    errors: list[str] = []
    for key in ("version", "scope", "interfaces", "evidence", "policy"):
        if key not in snapshot:
            errors.append(f"missing required field: {key}")
    if snapshot.get("version") != "network-ir-experimental-1":
        errors.append("unsupported or missing experimental version")
    refs: set[tuple[str, str]] = set()
    for i, interface in enumerate(snapshot.get("interfaces", [])):
        resource, scope = interface.get("resource_id"), interface.get("scope")
        if not resource or not scope:
            errors.append(f"interfaces[{i}] requires resource_id and scope")
        identity = (scope or "", resource or "")
        if identity in refs:
            errors.append(f"duplicate scoped interface identity: {identity}")
        refs.add(identity)
        if interface.get("connector_id") and not interface.get("directional_ports"):
            errors.append(f"interfaces[{i}] connector requires directional_ports")
    for i, rule in enumerate(snapshot.get("policy", {}).get("rules", [])):
        if rule.get("order") != i:
            errors.append(f"policy.rules[{i}] order must equal list position {i}")
        if "selector" not in rule:
            errors.append(f"policy.rules[{i}] missing selector")
    evidence = snapshot.get("evidence", {})
    if evidence:
        if evidence.get("status") not in {x.value for x in EvidenceStatus}:
            errors.append("evidence.status must be complete, partial, or unavailable")
        if evidence.get("max_age_seconds", -1) < 0:
            errors.append("evidence.max_age_seconds must be non-negative")
    return errors


def evidence_is_fresh(evidence: dict[str, Any], now: str) -> bool:
    try:
        observed = datetime.fromisoformat(evidence["observed_at"].replace("Z", "+00:00"))
        current = datetime.fromisoformat(now.replace("Z", "+00:00"))
        age = (current - observed).total_seconds()
        return observed.utcoffset() is not None and 0 <= age <= evidence["max_age_seconds"]
    except (AttributeError, KeyError, TypeError, ValueError):
        return False


def analyze(snapshot: dict[str, Any], *, now: str, operation: str) -> OperationResult:
    """Conservative shared oracle used by fixtures, not a provider/runtime."""
    residuals: list[Residual] = []
    errors = validate_snapshot(snapshot)
    if errors:
        return OperationResult(operation, OperationStatus.INDETERMINATE,
                               tuple(Residual(operation, e, "Correct the input and re-import.") for e in errors))
    evidence = snapshot["evidence"]
    if evidence.get("status") != "complete" or not evidence_is_fresh(evidence, now):
        residuals.append(Residual(operation, "Evidence is partial or stale.", "Obtain a complete fresh observation."))
    critical = [e for e in snapshot.get("extensions", []) if e.get("critical")]
    if critical:
        residuals.append(Residual(operation, "Unknown critical extension affects semantics.", "Use a provider that understands the extension."))
        return OperationResult(operation, OperationStatus.INDETERMINATE, tuple(residuals))
    deviations = snapshot.get("device_spec", {}).get("deviations", [])
    if any(d.get("operation") == operation and d.get("effect") == "unsupported" for d in deviations):
        residuals.append(Residual(operation, "Applicable model/firmware deviation blocks operation.", "Upgrade firmware or select a supported operation."))
        return OperationResult(operation, OperationStatus.UNSUPPORTED, tuple(residuals))
    if residuals:
        return OperationResult(operation, OperationStatus.INDETERMINATE, tuple(residuals))
    if snapshot.get("operation_support", {}).get(operation) != "exact":
        residuals.append(Residual(operation, "Provider does not declare exact support.", "Add operation-level qualification evidence."))
        return OperationResult(operation, OperationStatus.UNSUPPORTED, tuple(residuals))
    return OperationResult(operation, OperationStatus.EXACT)
