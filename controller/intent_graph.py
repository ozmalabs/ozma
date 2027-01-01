# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""Validate untrusted read proposals against exact host-owned capability bindings."""

import json
from collections.abc import Callable, Mapping
from dataclasses import dataclass

if __package__:
    from .intent_queue import ApprovedRead, Binding
else:
    from intent_queue import ApprovedRead, Binding


@dataclass(frozen=True)
class ReadContract:
    binding: Binding
    inputs: tuple[str, ...]
    output: str
    max_age_ms: int
    repeat_input_limit: int = 0

    def accepts(self, outputs: tuple[str, ...]) -> bool:
        if self.repeat_input_limit:
            return (
                len(self.inputs) == 1
                and 1 <= len(outputs) <= self.repeat_input_limit
                and outputs == self.inputs * len(outputs)
            )
        return outputs == self.inputs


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
    contracts: Mapping[Binding, ReadContract]
    | Callable[[Binding], ReadContract | None],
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
        contract = contracts(binding) if callable(contracts) else contracts.get(binding)
        age = item["maxAgeMs"]
        if (
            contract is None
            or contract.binding != binding
            or contract.output != item["output"]
            or not contract.accepts(tuple(steps[i].contract.output for i in inputs))
            or type(age) is not int
            or not 1 <= age <= min(contract.max_age_ms, 60000)
        ):
            raise ValueError("Unrecognised or incompatible read contract")
        steps.append(ProposedStep(contract, tuple(inputs), age))
        referenced.update(inputs)
    if len(referenced) != len(steps) - 1:
        raise ValueError("Unrelated operations")
    return tuple(steps)


def status_facts():
    """Units refer to the observation wire format, before local integer scaling."""

    def fact(key, unit, source, uses, age=20000, consent="comparison"):
        return {
            "key": key,
            "unit": unit,
            "source": source,
            "uses": uses,
            "maxAgeMs": age,
            "consent": consent,
        }

    return [
        fact("contact", "seconds", "controller.contact", ["Lt"], 60000),
        *(
            fact(key, "percent", "node.poll.median", ["Lt", "Gte", "min"])
            for key in ("cpu", "gpu", "ram")
        ),
        fact("bytes", "bytes", "node.poll.median", ["Gte", "max"]),
        fact("latency", "milliseconds", "controller.tcp.median", ["Lt", "Gte", "min"]),
        fact(
            "app",
            "boolean",
            "desktop.system_executable",
            ["Eq"],
            consent="explicit-apps",
        ),
    ]


class StatusCatalogue:
    """Request-local status read contracts. No inventory, telemetry or grants cached."""

    def __init__(self, principal: str, resources: set[str], apps: frozenset[str]):
        self.principal = principal
        self.resources = resources
        self.apps = apps
        self.collection = ReadContract(
            Binding("controller", principal, "collect", "request", "1"),
            ("node.status",),
            "status.collection",
            20000,
            8,
        )

    def describe(self):
        return {
            "schema": "ozma.intent.read/1",
            "effect": "read",
            "version": "1",
            "maxAgeMs": self.collection.max_age_ms,
            "operations": [
                {
                    "capability": "status",
                    "adapter": "status.v1",
                    "entity": "node",
                    "requires": ["read", "node.use"],
                    "completion": "observation",
                    "facts": status_facts(),
                    "output": "node.status",
                    "resources": sorted(self.resources),
                    "optionalApps": sorted(self.apps) if self.resources else [],
                },
                {
                    "capability": "desktop",
                    "adapter": "desktop.v1",
                    "entity": "node",
                    "requires": ["read", "node.use"],
                    "completion": "observation",
                    "facts": [f for f in status_facts() if f["key"] == "app"],
                    "output": "node.status",
                    "resources": sorted(self.resources),
                    "optionalApps": sorted(self.apps) if self.resources else [],
                },
                {
                    "capability": "merge",
                    "input": "node.status",
                    "minInputs": 2,
                    "maxInputs": 2,
                    "output": "node.status",
                },
                {
                    "capability": "collect",
                    "resource": "request",
                    "input": "node.status",
                    "minInputs": 1,
                    "maxInputs": self.collection.repeat_input_limit,
                    "output": self.collection.output,
                },
            ],
        }

    def validate(self, raw: bytes):
        # Construct exact bindings only for names in this bounded request, avoiding
        # an inventory × application-subsets expansion.
        def resolve(binding):
            if binding == self.collection.binding:
                return self.collection
            if binding.resource not in self.resources or binding.version != "1":
                return None
            if binding.capability == "merge":
                return ReadContract(
                    binding,
                    ("node.status", "node.status"),
                    "node.status",
                    self.collection.max_age_ms,
                )
            if binding.capability != "status":
                prefix, sep, names = binding.capability.partition(":")
                requested = set(names.split(","))
                if (
                    prefix not in {"status.apps", "desktop.apps"}
                    or not sep
                    or not requested <= self.apps
                    or names != ",".join(sorted(requested))
                ):
                    return None
            return ReadContract(binding, (), "node.status", self.collection.max_age_ms)

        steps = validate_graph(
            raw, resolve, tenant="controller", principal=self.principal
        )
        if steps[-1].contract != self.collection:
            raise ValueError("Expected a collection of distinct node reads")
        resources = set()
        for index in steps[-1].inputs:
            step = steps[index]
            binding = step.contract.binding
            if binding.resource in resources or binding.capability.startswith(
                "desktop.apps:"
            ):
                raise ValueError("Duplicate or incomplete observation")
            resources.add(binding.resource)
            if binding.capability == "merge":
                left, right = (steps[i].contract.binding for i in step.inputs)
                if (
                    left.resource != binding.resource
                    or right.resource != binding.resource
                    or left.capability != "status"
                    or not right.capability.startswith("desktop.apps:")
                ):
                    raise ValueError("Invalid evidence merge")
        return steps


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
