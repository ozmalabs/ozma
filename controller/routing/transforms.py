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
import math
from datetime import datetime
from typing import Any, Mapping

from .formats import Format, PropertyEvidence, check_required_properties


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
    execution_instance_id: str | None = None
    evidence: TransformEvidence = TransformEvidence.declared
    quality_loss: float = 0.0
    latency_ms: float = 0.0
    resources: dict[str, float] = field(default_factory=dict)
    latency_evidence: PropertyEvidence | None = None
    verification_evidence: PropertyEvidence | None = None
    verification_scope: str | None = None
    quality_loss_evidence: PropertyEvidence | None = None

    def __post_init__(self) -> None:
        if not all((self.id, self.provider, self.revision, self.operation)):
            raise ValueError("Transform identity, provider, revision, and operation are required.")
        if not self.inputs or not self.outputs:
            raise ValueError("A transform must declare at least one input and output format.")
        if (
            not math.isfinite(self.quality_loss)
            or not math.isfinite(self.latency_ms)
            or not 0 <= self.quality_loss <= 1
            or self.latency_ms < 0
        ):
            raise ValueError("Transform quality loss must be between 0 and 1 and latency cannot be negative.")
        if any(not math.isfinite(value) or value < 0 for value in self.resources.values()):
            raise ValueError("Transform resource requirements must be finite and non-negative.")
        if self.evidence == TransformEvidence.verified:
            if not self.execution_instance_id:
                raise ValueError("Verified transforms require an exact execution instance.")
            if (
                self.verification_evidence is None
                or self.verification_evidence.observed_at is None
                or not self.verification_scope
            ):
                raise ValueError("Verified transforms require timestamped verification evidence and scope.")
            if self.latency_evidence is None or self.latency_evidence.observed_at is None:
                raise ValueError("Verified transforms require timestamped latency evidence.")
            if self.quality_loss > 0 and (
                self.quality_loss_evidence is None
                or self.quality_loss_evidence.observed_at is None
            ):
                raise ValueError("Lossy verified transforms require timestamped quality-loss evidence.")


@dataclass(frozen=True)
class TransformPlan:
    source: Format
    target: Format
    steps: tuple[TransformCapability, ...]
    formats: tuple[Format, ...]
    total_quality_loss: float
    estimated_latency_ms: float
    total_resources: dict[str, float] = field(default_factory=dict)

    def to_dict(self) -> dict[str, Any]:
        from .sdk_media_profile import to_sdk_transform_capability, to_sdk_transform_plan

        sdk_operations = {
            "passthrough", "remux", "video_encode", "audio_encode", "video_color_convert",
            "color_convert", "video_tone_map", "tone_map", "subtitle_convert", "subtitle_burn_in",
        }
        result = {
            "source": self.source.to_dict(),
            "target": self.target.to_dict(),
            "steps": [
                {
                    "id": step.id,
                    "provider": step.provider,
                    "revision": step.revision,
                    "operation": step.operation,
                    "execution_instance_id": step.execution_instance_id,
                    "input_format": self.formats[index].to_dict(),
                    "output_format": self.formats[index + 1].to_dict(),
                    "evidence": step.evidence.value,
                    "quality_loss": step.quality_loss,
                    "latency_ms": step.latency_ms,
                    "resources": dict(step.resources),
                    **({"sdk_profile": to_sdk_transform_capability(step)}
                       if step.operation in sdk_operations else {}),
                }
                for index, step in enumerate(self.steps)
            ],
            "total_quality_loss": self.total_quality_loss,
            "estimated_latency_ms": self.estimated_latency_ms,
            "total_resources": dict(sorted(self.total_resources.items())),
        }
        if all(step.operation in sdk_operations for step in self.steps):
            result["sdk_profile"] = to_sdk_transform_plan(self)
        return result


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
    for track in payload.get("subtitle_tracks", []):
        track.pop("evidence", None)
        track.pop("schema_version", None)
    return json.dumps(payload, sort_keys=True, separators=(",", ":"))


def same_format(left: Format, right: Format) -> bool:
    """Compare concrete representation semantics while ignoring evidence metadata."""
    return _format_key(left) == _format_key(right)


def _known_output_bandwidth(media_format: Format) -> int | None:
    """Return a known bitrate or a raw/PCM rate, preserving unknown compressed rates."""
    component = media_format._sub()
    if component is None:
        return None
    bitrate = getattr(component, "bitrate_bps", None)
    if type(bitrate) is int and bitrate > 0:
        return bitrate
    codec = getattr(component, "codec", None)
    if media_format.media_type.value == "video" and codec == "raw":
        if component.width > 0 and component.height > 0 and component.framerate > 0:
            return component.bandwidth_bps
        return None
    if media_format.media_type.value == "audio" and codec == "pcm":
        if component.sample_rate > 0 and component.channels > 0 and component.bit_depth > 0:
            return component.bandwidth_bps
        return None
    return None


def plan_transforms(
    source: Format,
    target: Format,
    capabilities: tuple[TransformCapability, ...] | list[TransformCapability],
    *,
    max_quality_loss: float = 1.0,
    max_hops: int = 8,
    max_latency_ms: float | None = None,
    resource_budgets: Mapping[str, float] | None = None,
    instance_resource_budgets: Mapping[str, Mapping[str, float]] | None = None,
    require_resource_budgets: bool = False,
    max_output_bandwidth_bps: int | None = None,
    required_target_properties: Mapping[str, Any] | None = None,
    at: datetime | None = None,
) -> TransformPlan:
    """Choose the deterministic lowest-cost verified exact-format chain.

    Feasible plans rank by transform count, total declared quality loss,
    estimated latency, then stable transform IDs. Latency is a path sum;
    resource budgets bound the peak declared requirement of any one transform
    in the sequential chain. Unknown or merely declared capabilities are never
    treated as executable.
    """
    if not math.isfinite(max_quality_loss) or not 0 <= max_quality_loss <= 1 or max_hops < 0:
        raise ValueError("Quality-loss limit must be between 0 and 1 and hop limit cannot be negative.")
    if max_latency_ms is not None and (not math.isfinite(max_latency_ms) or max_latency_ms < 0):
        raise ValueError("Latency limit must be finite and non-negative.")
    budgets = dict(resource_budgets or {})
    instance_budgets = {
        instance_id: dict(values)
        for instance_id, values in (instance_resource_budgets or {}).items()
    }
    if any(not key or not math.isfinite(value) or value < 0 for key, value in budgets.items()):
        raise ValueError("Resource budgets must have names and finite non-negative values.")
    if any(
        not instance_id or any(not key or not math.isfinite(value) or value < 0
                                for key, value in values.items())
        for instance_id, values in instance_budgets.items()
    ):
        raise ValueError("Execution instance budgets must have names and finite non-negative values.")
    if max_output_bandwidth_bps is not None and max_output_bandwidth_bps < 0:
        raise ValueError("Output bandwidth limit cannot be negative.")
    output_bandwidth = _known_output_bandwidth(target) if max_output_bandwidth_bps is not None else None
    if max_output_bandwidth_bps is not None and output_bandwidth is None:
        raise TransformPlanningError("Target bandwidth is unknown; it cannot satisfy the output bandwidth limit.")
    if max_output_bandwidth_bps is not None and output_bandwidth > max_output_bandwidth_bps:
        raise TransformPlanningError("Target format exceeds the output bandwidth limit.")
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
        (
            cap for cap in capabilities
            if cap.evidence == TransformEvidence.verified
            and cap.execution_instance_id is not None
            and cap.execution_instance_id in instance_budgets
            and cap.resources.keys() <= instance_budgets[cap.execution_instance_id].keys()
            and (not require_resource_budgets or cap.resources.keys() <= budgets.keys())
        ),
        key=lambda cap: cap.id,
    ))
    queue: list[tuple[int, float, float, tuple[str, ...], int, Format,
                      tuple[TransformCapability, ...], tuple[Format, ...]]] = []
    sequence = 0
    heapq.heappush(queue, (0, 0.0, 0.0, (), sequence, source, (), (source,)))
    best: dict[str, list[tuple[int, float, float, tuple[str, ...], dict[str, float]]]] = {}

    while queue:
        hops, loss, latency, ids, _, current, steps, formats = heapq.heappop(queue)
        current_key = _format_key(current)
        consumed: dict[str, float] = {}
        for step in steps:
            for name, amount in step.resources.items():
                key = f"{step.execution_instance_id}\0{name}"
                consumed[key] = max(consumed.get(key, 0.0), amount)

        def dominates(
            left: tuple[int, float, float, tuple[str, ...], dict[str, float]],
            right: tuple[int, float, float, tuple[str, ...], dict[str, float]],
        ) -> bool:
            l_hops, l_loss, l_latency, l_ids, l_resources = left
            r_hops, r_loss, r_latency, r_ids, r_resources = right
            no_worse = (
                l_hops <= r_hops
                and l_loss <= r_loss
                and l_latency <= r_latency
                and all(l_resources.get(name, 0.0) <= r_resources.get(name, 0.0)
                        for name in set(l_resources) | set(r_resources))
            )
            if not no_worse:
                return False
            strictly_better = (
                l_hops < r_hops or l_loss < r_loss or l_latency < r_latency
                or any(l_resources.get(name, 0.0) < r_resources.get(name, 0.0)
                       for name in set(l_resources) | set(r_resources))
            )
            return strictly_better or l_ids <= r_ids

        state = (hops, loss, latency, ids, consumed)
        frontier = best.setdefault(current_key, [])
        if any(dominates(existing, state) for existing in frontier):
            continue
        frontier[:] = [existing for existing in frontier if not dominates(state, existing)]
        frontier.append(state)
        if current_key == _format_key(target):
            resources: dict[str, float] = {}
            for step in steps:
                for name, amount in step.resources.items():
                    resources[name] = max(resources.get(name, 0.0), amount)
            return TransformPlan(source, target, steps, formats, loss, latency, resources)
        if hops >= max_hops:
            continue

        for capability in eligible:
            if not any(_format_key(candidate) == current_key for candidate in capability.inputs):
                continue
            next_loss = loss + capability.quality_loss
            if next_loss > max_quality_loss:
                continue
            next_latency = latency + capability.latency_ms
            if max_latency_ms is not None and next_latency > max_latency_ms:
                continue
            next_resources = dict(consumed)
            for name, amount in capability.resources.items():
                key = f"{capability.execution_instance_id}\0{name}"
                next_resources[key] = max(next_resources.get(key, 0.0), amount)
            instance_capacity = instance_budgets[capability.execution_instance_id]
            if any(
                next_resources.get(f"{capability.execution_instance_id}\0{name}", 0.0) > limit
                for name, limit in instance_capacity.items()
            ):
                continue
            aggregate_resources: dict[str, float] = {}
            for key, amount in next_resources.items():
                name = key.split("\0", 1)[1]
                aggregate_resources[name] = max(aggregate_resources.get(name, 0.0), amount)
            if any(aggregate_resources.get(name, 0.0) > limit for name, limit in budgets.items()):
                continue
            for output in sorted(capability.outputs, key=_format_key):
                sequence += 1
                heapq.heappush(queue, (
                    hops + 1,
                    next_loss,
                    next_latency,
                    ids + (capability.id,),
                    sequence,
                    output,
                    steps + (capability,),
                    formats + (output,),
                ))

    raise TransformPlanningError("No verified transform chain satisfies the requested formats and quality budget.")
