# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""Validate untrusted read proposals against exact host-owned capability bindings."""

import json
from collections.abc import Mapping
from dataclasses import dataclass

from .intent_queue import ApprovedRead, Binding


@dataclass(frozen=True)
class ReadContract:
    binding: Binding
    inputs: tuple[str, ...]
    output: str
    max_age_ms: int


@dataclass(frozen=True)
class ProposedStep:
    contract: ReadContract
    inputs: tuple[int, ...]
    max_age_ms: int


def _unique(pairs):
    result = dict(pairs)
    if len(result) != len(pairs):
        raise ValueError("Duplicate graph field")
    return result


def validate_graph(
    raw: bytes,
    contracts: Mapping[Binding, ReadContract],
    *,
    tenant: str,
    principal: str,
) -> tuple[ProposedStep, ...]:
    """Return immutable review data. This function has no queue or approval authority."""
    if not isinstance(raw, bytes) or len(raw) > 65536:
        raise ValueError("Invalid graph size")
    try:
        graph = json.loads(raw.decode("utf-8"), object_pairs_hook=_unique)
    except RecursionError as exc:
        raise ValueError("Excessive nesting") from exc
    if (
        not isinstance(graph, dict)
        or set(graph) != {"schema", "goal", "steps"}
        or graph["schema"] != "ozma.intent.read/1"
        or type(graph["goal"]) is not int
        or not isinstance(graph["steps"], list)
        or not 1 <= len(graph["steps"]) <= 64
        or graph["goal"] != len(graph["steps"]) - 1
    ):
        raise ValueError("Invalid read graph")
    steps: list[ProposedStep] = []
    referenced = set()
    fields = {
        "capability",
        "version",
        "resource",
        "output",
        "inputs",
        "effect",
        "maxAgeMs",
    }
    for index, item in enumerate(graph["steps"]):
        if (
            not isinstance(item, dict)
            or set(item) != fields
            or item["effect"] != "read"
            or not all(
                isinstance(item[k], str) and 0 < len(item[k]) <= 256
                for k in ("capability", "version", "resource", "output")
            )
        ):
            raise ValueError("Invalid operation")
        inputs = item["inputs"]
        if (
            not isinstance(inputs, list)
            or len(inputs) > index
            or any(type(i) is not int or not 0 <= i < index for i in inputs)
            or len(set(inputs)) != len(inputs)
        ):
            raise ValueError("Invalid dependencies")
        binding = Binding(
            tenant, principal, item["capability"], item["resource"], item["version"]
        )
        contract = contracts.get(binding)
        age = item["maxAgeMs"]
        if (
            contract is None
            or contract.binding != binding
            or contract.output != item["output"]
            or tuple(steps[i].contract.output for i in inputs) != contract.inputs
            or type(age) is not int
            or not 1 <= age <= min(contract.max_age_ms, 60000)
        ):
            raise ValueError("Unrecognised or incompatible read contract")
        steps.append(ProposedStep(contract, tuple(inputs), age))
        referenced.update(inputs)
    if len(referenced) != len(steps) - 1:
        raise ValueError("Unrelated operations")
    return tuple(steps)


def match_approval(
    proposal: tuple[ProposedStep, ...],
    reviewed: tuple[ProposedStep, ...],
    records: tuple[ApprovedRead, ...],
    *,
    approved_ns: int,
) -> tuple[ApprovedRead, ...]:
    """Match a resubmission to a trusted snapshot and separately issued IDs."""
    if (
        not reviewed
        or proposal != reviewed
        or len(records) != len(reviewed)
        or len({r.step for r in records}) != len(records)
    ):
        raise PermissionError("Graph differs from review")
    for node, record in zip(reviewed, records, strict=True):
        if (
            record.binding != node.contract.binding
            or record.prerequisites != tuple(records[i].step for i in node.inputs)
            or not approved_ns
            < record.expires_ns
            <= approved_ns + node.max_age_ms * 1_000_000
        ):
            raise PermissionError("Invalid approval binding or lifetime")
    return records
