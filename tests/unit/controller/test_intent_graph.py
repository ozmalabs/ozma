import json
import shutil
import subprocess
from dataclasses import replace
from pathlib import Path
from uuid import uuid4

import pytest

from controller.intent_graph import (
    ReadContract,
    StatusCatalogue,
    match_approval,
    validate_graph,
)
from controller.intent_queue import ApprovedRead, Binding, ReadPlan, ReadProvider


@pytest.fixture
def proposal():
    contracts = {}
    for resource in ["node:a", "node:b", "request"]:
        collect = resource == "request"
        binding = Binding(
            "tenant", "alice", "collect" if collect else "status", resource, "1"
        )
        contracts[binding] = ReadContract(
            binding,
            ("node.status", "node.status") if collect else (),
            "status.collection" if collect else "node.status",
            20000,
        )

    def parse(raw):
        return validate_graph(raw, contracts, tenant="tenant", principal="alice")

    graph = {
        "schema": "ozma.intent.read/1",
        "goal": 2,
        "steps": [
            {
                "capability": b.capability,
                "version": "1",
                "resource": b.resource,
                "output": c.output,
                "inputs": [0, 1] if c.inputs else [],
                "effect": "read",
                "maxAgeMs": 20000,
            }
            for b, c in contracts.items()
        ],
    }
    return graph, parse


@pytest.mark.parametrize(
    "change",
    [
        {"inputs": [0, 0]},
        {"inputs": [0, 2]},
        {"inputs": [True, 0]},
        {"inputs": [0]},
        {"effect": "write"},
        {"maxAgeMs": 20001},
        {"maxAgeMs": True},
        {"principal": "bob"},
        {"capability": "unknown"},
        {"version": "2"},
        {"output": "node.status"},
        {"resource": "other"},
    ],
)
def test_reject_unknown_or_incompatible_contract(proposal, change):
    graph, parse = proposal
    graph["steps"][-1].update(change)
    with pytest.raises(ValueError):
        parse(json.dumps(graph).encode())


def test_reject_duplicate_fields_and_unrelated_reads(proposal):
    graph, parse = proposal
    with pytest.raises(ValueError):
        parse(b'{"goal":2,' + json.dumps(graph).encode()[1:])
    graph["steps"].insert(2, graph["steps"][0])
    graph["goal"] = 3
    with pytest.raises(ValueError, match="Unrelated"):
        parse(json.dumps(graph).encode())


def test_changed_app_scope_requires_new_review(proposal):
    graph, _ = proposal
    contracts = {}
    for capability in ("status.apps:blender", "status.apps:blender,krita"):
        binding = Binding("tenant", "alice", capability, "node:a", "1")
        contracts[binding] = ReadContract(binding, (), "node.status", 20000)

    def parse(capability):
        step = dict(graph["steps"][0], capability=capability)
        raw = json.dumps(
            {"schema": graph["schema"], "goal": 0, "steps": [step]}
        ).encode()
        return validate_graph(raw, contracts, tenant="tenant", principal="alice")

    reviewed = parse("status.apps:blender")
    records = (ApprovedRead(uuid4(), reviewed[0].contract.binding, 1000),)
    with pytest.raises(PermissionError):
        match_approval(
            parse("status.apps:blender,krita"), reviewed, records, approved_ns=0
        )


def test_split_provider_binding():
    ui = Path(__file__).resolve().parents[3] / "controller/ui"
    if not shutil.which("node") or not (ui / "node_modules/typescript").exists():
        pytest.skip("Requires controller UI dependencies")
    raw = subprocess.check_output(
        ["node", "scripts/test-read-graph.mjs", "--split"], cwd=ui
    )
    catalogue = StatusCatalogue("alice", {"node:a", "node:b"}, frozenset({"blender"}))
    assert len(catalogue.validate(raw)) == 7
    for index, patch in [
        (1, {"resource": "node:b"}),
        (2, {"inputs": [1, 0]}),
        (0, {"capability": "status.apps:blender"}),
        (1, {"capability": "desktop.apps:unknown"}),
    ]:
        graph = json.loads(raw)
        graph["steps"][index].update(patch)
        with pytest.raises(ValueError):
            catalogue.validate(json.dumps(graph).encode())


def test_browser_graph_to_approved_queue_reads(proposal, tmp_path):
    sdk = pytest.importorskip("ozma_sdk.ozmaqueue")
    ui = Path(__file__).resolve().parents[3] / "controller/ui"
    if not shutil.which("node") or not (ui / "node_modules/typescript").exists():
        pytest.skip("Requires controller UI dependencies")
    raw = subprocess.check_output(
        ["node", "scripts/test-read-graph.mjs", "--emit"], cwd=ui
    )
    graph, parse = proposal
    reviewed = parse(json.dumps(graph).encode())
    ids = [uuid4() for _ in reviewed]
    records = tuple(
        ApprovedRead(
            step, node.contract.binding, 10_000_000, tuple(ids[i] for i in node.inputs)
        )
        for step, node in zip(ids, reviewed, strict=True)
    )
    approved = match_approval(parse(raw), reviewed, records, approved_ns=0)
    graph["steps"][-1]["inputs"] = [1, 0]
    with pytest.raises(PermissionError):
        match_approval(
            parse(json.dumps(graph).encode()), reviewed, records, approved_ns=0
        )
    with pytest.raises(PermissionError):
        match_approval(
            reviewed,
            reviewed,
            (*records[:-1], replace(records[-1], expires_ns=21_000_000_000)),
            approved_ns=0,
        )
    current = {r.step: r for r in approved}
    evidence = set()
    providers = {
        r.binding: ReadProvider(uuid4(), lambda r: evidence.add(r.step))
        for r in approved
    }
    plan = ReadPlan(
        sdk.OzmaQueue(str(tmp_path / "reads.sqlite"), clock=lambda: 1),
        ids[-1],
        approved,
        providers,
        lookup=current.get,
        authorized=lambda r: r.step in current,
        observed=evidence.__contains__,
    )
    assert plan.submit_ready() == tuple(ids[:2])
    for step in ids[:2]:
        route = plan.route(step)
        assert route.admit() == step.hex
        route.execute(step)
    assert plan.submit_ready() == (ids[-1],)
    route = plan.route(ids[-1])
    assert route.admit() == ids[-1].hex
    del current[ids[0]]
    assert route.execute(ids[-1]) is None
    assert evidence == set(ids[:2])
