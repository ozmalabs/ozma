# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""Contract vector parity and Python binding tests for ``ozmalib.workflow``."""

from __future__ import annotations

import json
from pathlib import Path
from typing import Any

import pytest

from ozmalib import _ozflow
from ozmalib.workflow import (
    API_ROUTES,
    API_ROUTE_DETAILS,
    CAP_WORKFLOW,
    Host,
    NodeResult,
    NodeType,
    Trigger,
    WorkflowEngine,
    cap_workflow_peer,
    execute_workflow,
    run_sandboxed_code,
    validate_workflow,
)

CONTRACT_DIR = Path(__file__).resolve().parents[2] / "contract"
CONTRACT_VECTORS = sorted(CONTRACT_DIR.glob("*.json"))
MAX_NODE_OUTPUT_BYTES = 64 * 1024


def _value_contains_subset(actual: Any, expected_subset: Any) -> bool:
    if isinstance(actual, dict) and isinstance(expected_subset, dict):
        return all(
            k in actual and _value_contains_subset(actual[k], v)
            for k, v in expected_subset.items()
        )
    return actual == expected_subset


def test_contract_vectors_present() -> None:
    assert len(CONTRACT_VECTORS) >= 9


@pytest.mark.parametrize("vector_path", CONTRACT_VECTORS, ids=lambda p: p.name)
def test_contract_vector_parity(vector_path: Path) -> None:
    vector = json.loads(vector_path.read_text(encoding="utf-8"))
    name = vector["name"]
    workflow = vector["workflow"]
    event = vector.get("event", {})
    initial_items = vector.get("initial_items", [])
    expect = vector["expect"]

    expected_val_code = expect.get("validation_error_code")
    if expected_val_code is not None:
        with pytest.raises(ValueError) as exc_info:
            validate_workflow(workflow)
        assert expected_val_code in str(exc_info.value), (
            f"[{name}] expected validation error '{expected_val_code}', got: {exc_info.value}"
        )
        return

    record = execute_workflow(
        workflow,
        trigger_type="manual",
        event=event,
        host=None,
        initial_items=initial_items,
    )

    if "status" in expect:
        assert record["status"] == expect["status"], (
            f"[{name}] status mismatch (error={record.get('error')})"
        )

    if "error_contains" in expect:
        err_str = record.get("error") or ""
        assert expect["error_contains"] in err_str, (
            f"[{name}] expected error containing '{expect['error_contains']}', got '{err_str}'"
        )

    nodes_by_id = {n["node_id"]: n for n in record["nodes"]}
    for node_exp in expect.get("nodes", []):
        nid = node_exp["node_id"]
        assert nid in nodes_by_id, f"[{name}] missing node record for '{nid}'"
        node_rec = nodes_by_id[nid]

        assert node_rec["status"] == node_exp["status"], (
            f"[{name}] node '{nid}' status mismatch"
        )

        if "truncated" in node_exp:
            assert node_rec["truncated"] is node_exp["truncated"], (
                f"[{name}] node '{nid}' truncated flag mismatch"
            )
            if node_exp["truncated"]:
                serialized_len = len(json.dumps(node_rec["output_items"]).encode("utf-8"))
                assert serialized_len <= MAX_NODE_OUTPUT_BYTES

        if "error_contains" in node_exp:
            err_str = node_rec.get("error") or ""
            assert node_exp["error_contains"] in err_str, (
                f"[{name}] node '{nid}' expected error containing '{node_exp['error_contains']}', got '{err_str}'"
            )

        for expected_item in node_exp.get("output_items_contains", []):
            assert any(
                _value_contains_subset(actual, expected_item)
                for actual in node_rec["output_items"]
            ), (
                f"[{name}] node '{nid}' output_items {node_rec['output_items']} "
                f"did not contain subset {expected_item}"
            )


def test_api_routes_and_capabilities() -> None:
    assert CAP_WORKFLOW == "automation.workflow"
    assert cap_workflow_peer("ozma") == "automation.workflow.peer:ozma"
    assert cap_workflow_peer("ozagia") == "automation.workflow.peer:ozagia"

    assert len(API_ROUTES) == 12
    assert ("GET", "/workflows") in API_ROUTES
    assert ("POST", "/workflows") in API_ROUTES
    assert ("POST", "/workflows/{id}/run") in API_ROUTES
    assert ("POST", "/executions/{id}/cancel") in API_ROUTES
    assert ("GET", "/workflows/{id}/webhook-path") in API_ROUTES

    assert len(API_ROUTE_DETAILS) == 12
    assert ("GET", "/workflows", "list_workflows", "workflows:read") in API_ROUTE_DETAILS


def test_raw_ozflow_module_exports() -> None:
    assert _ozflow.cap_workflow() == "automation.workflow"
    assert _ozflow.api_routes() == API_ROUTES


def test_validate_workflow_rejects_invalid_json() -> None:
    with pytest.raises(ValueError):
        validate_workflow("{not valid json")


def test_validate_workflow_rejects_zero_triggers() -> None:
    wf = {
        "id": "wf-no-trig",
        "name": "No Trigger",
        "nodes": [{"id": "n1", "type": "set_variable", "params": {"name": "a", "value": "1"}}],
        "edges": [],
    }
    with pytest.raises(ValueError, match="validation.trigger_count"):
        validate_workflow(wf)


def test_validate_workflow_rejects_unknown_node_type() -> None:
    wf = {
        "id": "wf-unk",
        "name": "Unknown Node",
        "nodes": [
            {"id": "t", "type": "manual", "params": {}},
            {"id": "n1", "type": "does.not.exist", "params": {}},
        ],
        "edges": [{"from": "t", "to": "n1"}],
    }
    with pytest.raises(ValueError, match="validation.unknown_node_type"):
        validate_workflow(wf)


def test_validate_workflow_rejects_schema_mismatch() -> None:
    wf = {
        "id": "wf-bad-schema",
        "name": "Bad Schema",
        "nodes": [
            {"id": "t", "type": "manual", "params": {}},
            {"id": "n1", "type": "set_variable", "params": {"name": "only_name"}},
        ],
        "edges": [{"from": "t", "to": "n1"}],
    }
    with pytest.raises(ValueError, match="validation.schema"):
        validate_workflow(wf)


def test_host_custom_node_type_and_events_and_secret() -> None:
    class RecordingEvents:
        def __init__(self) -> None:
            self.emitted: list[tuple[str, dict[str, Any]]] = []

        def emit(self, event_type: str, payload: dict[str, Any]) -> None:
            self.emitted.append((event_type, payload))

    class MultiplyNode(NodeType):
        name = "custom.multiply"
        params_schema = {"factor": {"type": "integer", "required": True}}

        def run(self, items: list[dict[str, Any]], ctx: dict[str, Any]) -> list[dict[str, Any]]:
            factor = ctx["params"]["factor"]
            return [{**item, "scaled": item["val"] * factor} for item in items]

    class FakeHost(Host):
        name = "fake-ozma"

        def __init__(self) -> None:
            self._events = RecordingEvents()
            self._nodes = {"custom.multiply": MultiplyNode()}

        def node_types(self) -> dict[str, NodeType]:
            return self._nodes

        def events(self) -> RecordingEvents:
            return self._events

        def secret(self, name: str) -> str | None:
            return {"API_TOKEN": "s3cr3t"}.get(name)

    host = FakeHost()
    assert host.secret("API_TOKEN") == "s3cr3t"
    assert host.secret("MISSING") is None

    wf = {
        "id": "wf-custom",
        "name": "Custom Node",
        "nodes": [
            {"id": "t", "type": "manual", "params": {}},
            {"id": "mul", "type": "custom.multiply", "params": {"factor": 3}},
        ],
        "edges": [{"from": "t", "to": "mul"}],
    }
    record = execute_workflow(
        wf,
        trigger_type="manual",
        event={"source": "test"},
        host=host,
        initial_items=[{"val": 7}],
    )
    assert record["status"] == "success"
    mul_rec = next(n for n in record["nodes"] if n["node_id"] == "mul")
    assert mul_rec["output_items"] == [{"val": 7, "scaled": 21}]

    event_names = [e[0] for e in host.events().emitted]
    assert "workflow.started" in event_names
    assert "workflow.completed" in event_names


def test_host_custom_node_multi_branch_outputs() -> None:
    class SplitNode(NodeType):
        name = "custom.split"

        def run(self, items: list[dict[str, Any]], ctx: dict[str, Any]) -> NodeResult:
            evens = [i for i in items if i["n"] % 2 == 0]
            odds = [i for i in items if i["n"] % 2 != 0]
            return NodeResult(outputs={"even": evens, "odd": odds})

    class SplitHost(Host):
        def node_types(self) -> dict[str, NodeType]:
            return {"custom.split": SplitNode()}

    wf = {
        "id": "wf-split",
        "name": "Split",
        "nodes": [
            {"id": "t", "type": "manual", "params": {}},
            {"id": "s", "type": "custom.split", "params": {}},
            {"id": "even_set", "type": "set_variable", "params": {"name": "kind", "value": "even"}},
            {"id": "odd_set", "type": "set_variable", "params": {"name": "kind", "value": "odd"}},
        ],
        "edges": [
            {"from": "t", "to": "s"},
            {"from": "s", "to": "even_set", "branch": "even"},
            {"from": "s", "to": "odd_set", "branch": "odd"},
        ],
    }
    record = execute_workflow(wf, host=SplitHost(), initial_items=[{"n": 2}])
    assert record["status"] == "success"
    by_id = {n["node_id"]: n for n in record["nodes"]}
    assert by_id["even_set"]["status"] == "success"
    assert by_id["odd_set"]["status"] == "skipped"


def test_sandboxed_code_runner_transforms_items() -> None:
    out = run_sandboxed_code(
        "def run(items):\n    return [{'x': i['x'] + 10} for i in items]\n",
        [{"x": 1}, {"x": 2}],
    )
    assert out == [{"x": 11}, {"x": 12}]


def test_sandboxed_code_runner_blocks_file_and_import() -> None:
    with pytest.raises(RuntimeError):
        run_sandboxed_code("open('/etc/passwd')", [{}])

    with pytest.raises(RuntimeError):
        run_sandboxed_code("import os\nresult = [{'ok': True}]", [{}])


def test_sandboxed_code_runner_enforces_timeout() -> None:
    with pytest.raises(TimeoutError):
        run_sandboxed_code("while True:\n    pass\n", [{}], timeout_ms=200)


def test_execute_workflow_with_code_node() -> None:
    wf = {
        "id": "wf-code",
        "name": "Code Node",
        "nodes": [
            {"id": "t", "type": "manual", "params": {}},
            {
                "id": "c",
                "type": "code",
                "params": {
                    "code": "result = [{'doubled': i['v'] * 2} for i in items]",
                    "timeout_ms": 2000,
                },
            },
        ],
        "edges": [{"from": "t", "to": "c"}],
    }
    record = execute_workflow(wf, host=Host(), initial_items=[{"v": 5}])
    assert record["status"] == "success"
    c_rec = next(n for n in record["nodes"] if n["node_id"] == "c")
    assert c_rec["output_items"] == [{"doubled": 10}]


def test_execute_workflow_code_node_timeout_fails_cleanly() -> None:
    wf = {
        "id": "wf-code-timeout",
        "name": "Code Timeout",
        "nodes": [
            {"id": "t", "type": "manual", "params": {}},
            {
                "id": "c",
                "type": "code",
                "params": {
                    "code": "while True:\n    pass\n",
                    "timeout_ms": 150,
                },
            },
        ],
        "edges": [{"from": "t", "to": "c"}],
    }
    record = execute_workflow(wf, host=None, initial_items=[{}])
    assert record["status"] == "error"
    c_rec = next(n for n in record["nodes"] if n["node_id"] == "c")
    assert c_rec["status"] == "error"


def test_workflow_engine_facade() -> None:
    engine = WorkflowEngine()
    wf = {
        "id": "wf-eng-1",
        "name": "Engine Test",
        "nodes": [
            {"id": "t", "type": "manual", "params": {}},
            {"id": "s", "type": "set_variable", "params": {"name": "ok", "value": "yes"}},
        ],
        "edges": [{"from": "t", "to": "s"}],
    }
    validated = engine.register(wf)
    assert validated["trigger_node_id"] == "t"
    assert engine.get_workflow("wf-eng-1") == wf
    assert len(engine.list_workflows()) == 1

    rec = engine.run("wf-eng-1", initial_items=[{"k": "v"}])
    assert rec["status"] == "success"
    assert engine.get_execution(rec["id"]) == rec
    assert len(engine.list_executions("wf-eng-1")) == 1

    with pytest.raises(KeyError):
        engine.run("nonexistent-wf")


def test_trigger_base_protocol() -> None:
    trig = Trigger()
    trig.arm({})
    assert trig.match({}, {"hello": "world"}) == [{"hello": "world"}]
