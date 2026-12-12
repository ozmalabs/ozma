# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""Deterministic planning over declared media transform capabilities.

This layer plans exact, typed format edges. It does not execute transforms;
providers must supply verified capabilities and executors consume the returned
provider/operation references.
"""

from __future__ import annotations

from dataclasses import dataclass, field
from enum import StrEnum
import heapq
import json
from datetime import datetime
from typing import Any, Mapping

from .formats import Format, check_required_properties


class TransformEvidence(StrEnum):
    declared = "declared"
    discovered = "discovered"
    verified = "verified"


@dataclass(frozen=True)
class TransformCapability:
    """One executable provider operation for exact input/output formats."""

    id: str
    provider: str
    revision: str
    operation: str
    inputs: tuple[Format, ...]
    outputs: tuple[Format, ...]
    evidence: TransformEvidence = TransformEvidence.declared
    quality_loss: float = 0.0
    latency_ms: float = 0.0
    resources: dict[str, float] = field(default_factory=dict)

    def __post_init__(self) -> None:
        if not all((self.id, self.provider, self.revision, self.operation)):
            raise ValueError("Transform identity, provider, revision, and operation are required.")
        if not self.inputs or not self.outputs:
            raise ValueError("A transform must declare at least one input and output format.")
        if not 0 <= self.quality_loss <= 1 or self.latency_ms < 0:
            raise ValueError("Transform quality loss must be between 0 and 1 and latency cannot be negative.")
        if any(value < 0 for value in self.resources.values()):
            raise ValueError("Transform resource requirements cannot be negative.")


@dataclass(frozen=True)
class TransformPlan:
    source: Format
    target: Format
    steps: tuple[TransformCapability, ...]
    formats: tuple[Format, ...]
    total_quality_loss: float
    estimated_latency_ms: float

    def to_dict(self) -> dict[str, Any]:
        return {
            "source": self.source.to_dict(),
            "target": self.target.to_dict(),
            "steps": [
                {
                    "id": step.id,
                    "provider": step.provider,
                    "revision": step.revision,
                    "operation": step.operation,
                    "input_format": self.formats[index].to_dict(),
                    "output_format": self.formats[index + 1].to_dict(),
                    "evidence": step.evidence.value,
                    "quality_loss": step.quality_loss,
                    "latency_ms": step.latency_ms,
                    "resources": dict(step.resources),
                }
                for index, step in enumerate(self.steps)
            ],
            "total_quality_loss": self.total_quality_loss,
            "estimated_latency_ms": self.estimated_latency_ms,
        }


class TransformPlanningError(ValueError):
    """No eligible chain satisfies the requested format and quality budget."""


def _format_key(media_format: Format) -> str:
    payload = media_format.to_dict()
    concrete = payload.get(media_format.media_type.value)
    if concrete is not None:
        # Provenance describes confidence in a property, not a format
        # transformation. A serializer version is likewise not a media change.
        concrete.pop("evidence", None)
        concrete.pop("schema_version", None)
    return json.dumps(payload, sort_keys=True, separators=(",", ":"))


def plan_transforms(
    source: Format,
    target: Format,
    capabilities: tuple[TransformCapability, ...] | list[TransformCapability],
    *,
    max_quality_loss: float = 1.0,
    max_hops: int = 8,
    required_target_properties: Mapping[str, Any] | None = None,
    at: datetime | None = None,
) -> TransformPlan:
    """Choose the deterministic lowest-cost verified exact-format chain.

    Feasible plans rank by transform count, total declared quality loss,
    estimated latency, then stable transform IDs. Unknown or merely declared
    capabilities are never treated as executable.
    """
    if not 0 <= max_quality_loss <= 1 or max_hops < 0:
        raise ValueError("Quality-loss limit must be between 0 and 1 and hop limit cannot be negative.")
    if required_target_properties:
        result = check_required_properties(target, required_target_properties, at=at)
        if not result.satisfied:
            raise TransformPlanningError(
                "Target format does not satisfy hard media properties: "
                + "; ".join(result.violations)
            )
    if _format_key(source) == _format_key(target):
        return TransformPlan(source, target, (), (source,), 0.0, 0.0)

    eligible = tuple(sorted(
        (cap for cap in capabilities if cap.evidence == TransformEvidence.verified),
        key=lambda cap: cap.id,
    ))
    queue: list[tuple[int, float, float, tuple[str, ...], int, Format,
                      tuple[TransformCapability, ...], tuple[Format, ...]]] = []
    sequence = 0
    heapq.heappush(queue, (0, 0.0, 0.0, (), sequence, source, (), (source,)))
    best: dict[str, tuple[int, float, float, tuple[str, ...]]] = {}

    while queue:
        hops, loss, latency, ids, _, current, steps, formats = heapq.heappop(queue)
        current_key = _format_key(current)
        score = (hops, loss, latency, ids)
        if current_key in best and best[current_key] <= score:
            continue
        best[current_key] = score
        if current_key == _format_key(target):
            return TransformPlan(source, target, steps, formats, loss, latency)
        if hops >= max_hops:
            continue

        for capability in eligible:
            if not any(_format_key(candidate) == current_key for candidate in capability.inputs):
                continue
            next_loss = loss + capability.quality_loss
            if next_loss > max_quality_loss:
                continue
            for output in sorted(capability.outputs, key=_format_key):
                sequence += 1
                heapq.heappush(queue, (
                    hops + 1,
                    next_loss,
                    latency + capability.latency_ms,
                    ids + (capability.id,),
                    sequence,
                    output,
                    steps + (capability,),
                    formats + (output,),
                ))

    raise TransformPlanningError("No verified transform chain satisfies the requested formats and quality budget.")
