# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""Python bindings and host protocol for the Rust ``ozflow`` workflow engine."""

from __future__ import annotations

import json
import math
import subprocess
import sys
from dataclasses import dataclass, field
from typing import Any

from ozmalib import _ozflow

API_ROUTES: list[tuple[str, str]] = _ozflow.api_routes()
API_ROUTE_DETAILS: list[tuple[str, str, str, str]] = _ozflow.api_route_details()
CAP_WORKFLOW: str = _ozflow.cap_workflow()

MAX_CODE_BUDGET_MS = 5000

_SANDBOX_HARNESS = r"""
import json, math, resource, sys

payload = json.loads(sys.stdin.read())
code = payload["code"]
items = payload["items"]
budget_s = float(payload.get("budget_s", 5.0))

cpu_secs = max(1, int(math.ceil(budget_s)))
try:
    resource.setrlimit(resource.RLIMIT_CPU, (cpu_secs, cpu_secs))
except Exception:
    pass

SAFE_BUILTINS = {
    "abs": abs,
    "all": all,
    "any": any,
    "bool": bool,
    "dict": dict,
    "enumerate": enumerate,
    "filter": filter,
    "float": float,
    "int": int,
    "isinstance": isinstance,
    "len": len,
    "list": list,
    "map": map,
    "max": max,
    "min": min,
    "range": range,
    "round": round,
    "set": set,
    "sorted": sorted,
    "str": str,
    "sum": sum,
    "tuple": tuple,
    "zip": zip,
    "True": True,
    "False": False,
    "None": None,
    "Exception": Exception,
    "ValueError": ValueError,
    "TypeError": TypeError,
    "KeyError": KeyError,
    "IndexError": IndexError,
}

ns = {"__builtins__": SAFE_BUILTINS, "items": items}
exec(compile(code, "<workflow_code>", "exec"), ns, ns)
if callable(ns.get("run")):
    out = ns["run"](items)
elif "result" in ns:
    out = ns["result"]
else:
    out = ns.get("items", items)

if not isinstance(out, list):
    raise TypeError("code node must return a list of item dicts")
sys.stdout.write(json.dumps(out))
"""


def cap_workflow_peer(peer_name: str) -> str:
    """Return the capability identifier for a live peer integration node."""
    return _ozflow.cap_workflow_peer(peer_name)


def _run_sandboxed_code(
    code: str,
    items: list[dict[str, Any]],
    timeout_ms: int = MAX_CODE_BUDGET_MS,
) -> list[dict[str, Any]]:
    """Execute user Python code in a restricted-builtins subprocess with CPU/wall budget."""
    budget_ms = min(max(1, int(timeout_ms)), MAX_CODE_BUDGET_MS)
    budget_s = budget_ms / 1000.0
    stdin_data = json.dumps({"code": code, "items": items, "budget_s": budget_s})
    try:
        proc = subprocess.run(
            [sys.executable, "-I", "-c", _SANDBOX_HARNESS],
            input=stdin_data,
            text=True,
            capture_output=True,
            timeout=budget_s,
            check=False,
        )
    except subprocess.TimeoutExpired as exc:
        raise TimeoutError(f"code execution exceeded {budget_ms}ms budget") from exc

    if proc.returncode != 0:
        err_msg = proc.stderr.strip() or f"sandboxed code exited with status {proc.returncode}"
        raise RuntimeError(err_msg)

    parsed = json.loads(proc.stdout)
    if not isinstance(parsed, list):
        raise TypeError("sandboxed code must return a list of items")
    return parsed


run_sandboxed_code = _run_sandboxed_code


class SandboxedCodeRunner:
    """Default ``CodeRunner`` using the restricted Python sandbox."""

    def run_code(
        self,
        code: str,
        items: list[dict[str, Any]],
        timeout_ms: int = MAX_CODE_BUDGET_MS,
    ) -> list[dict[str, Any]]:
        return _run_sandboxed_code(code, items, timeout_ms)


@dataclass
class NodeResult:
    """Output produced by executing a single workflow node."""

    items: list[dict[str, Any]] = field(default_factory=list)
    outputs: dict[str, list[dict[str, Any]]] = field(default_factory=dict)


class NodeType:
    """Base protocol for host-supplied Python workflow node types."""

    name: str = ""
    is_trigger: bool = False
    params_schema: dict[str, Any] | list[dict[str, Any]] = {}

    def run(
        self,
        items: list[dict[str, Any]],
        ctx: dict[str, Any],
    ) -> NodeResult | list[dict[str, Any]] | dict[str, Any]:
        raise NotImplementedError


class Trigger:
    """Base protocol for host-supplied workflow triggers."""

    trigger_type: str = "manual"

    def arm(self, params: dict[str, Any]) -> None:
        return None

    def match(
        self,
        params: dict[str, Any],
        payload: dict[str, Any],
    ) -> list[dict[str, Any]] | None:
        return [payload]


class Host:
    """Host adapter interface implemented by products embedding ``ozflow``."""

    name: str = "python-host"
    allow_all_ssrf: bool = False

    def node_types(self) -> dict[str, NodeType]:
        return {}

    def event_trigger(self) -> Any:
        return None

    def store(self) -> Any:
        return None

    def events(self) -> Any:
        return None

    def http(self) -> Any:
        return None

    def secret(self, name: str) -> str | None:
        return None

    def code_runner(self) -> Any:
        return SandboxedCodeRunner()


def _to_json_str(val: dict[str, Any] | list[Any] | str) -> str:
    return val if isinstance(val, str) else json.dumps(val)


def validate_workflow(
    workflow: dict[str, Any] | str,
    host: Host | None = None,
) -> dict[str, Any]:
    """Validate workflow structure, trigger count, node schemas, and DAG acyclicity."""
    raw = _ozflow.validate_workflow(_to_json_str(workflow), host)
    return json.loads(raw)


def execute_workflow(
    workflow: dict[str, Any] | str,
    trigger_type: str = "manual",
    event: dict[str, Any] | str | None = None,
    host: Host | None = None,
    initial_items: list[dict[str, Any]] | str | None = None,
) -> dict[str, Any]:
    """Validate and execute a workflow, returning the ``ExecutionRecord`` dict."""
    wf_json = _to_json_str(workflow)
    ev_json = "{}" if event is None else _to_json_str(event)
    items_json = None if initial_items is None else _to_json_str(initial_items)
    raw = _ozflow.execute_workflow(wf_json, trigger_type, ev_json, host, items_json)
    return json.loads(raw)


class WorkflowEngine:
    """Stateful Python facade over ``ozflow`` with workflow & execution tracking."""

    def __init__(self, host: Host | None = None) -> None:
        self.host = host or Host()
        self._workflows: dict[str, dict[str, Any]] = {}
        self._executions: dict[str, dict[str, Any]] = {}

    def validate(self, workflow: dict[str, Any] | str) -> dict[str, Any]:
        return validate_workflow(workflow, host=self.host)

    def register(self, workflow: dict[str, Any]) -> dict[str, Any]:
        validated = self.validate(workflow)
        self._workflows[workflow["id"]] = workflow
        return validated

    def get_workflow(self, workflow_id: str) -> dict[str, Any] | None:
        return self._workflows.get(workflow_id)

    def list_workflows(self) -> list[dict[str, Any]]:
        return [self._workflows[k] for k in sorted(self._workflows)]

    def run(
        self,
        workflow_or_id: dict[str, Any] | str,
        trigger_type: str = "manual",
        event: dict[str, Any] | None = None,
        initial_items: list[dict[str, Any]] | None = None,
    ) -> dict[str, Any]:
        if isinstance(workflow_or_id, str):
            wf = self._workflows.get(workflow_or_id)
            if wf is None:
                raise KeyError(f"unknown workflow '{workflow_or_id}'")
        else:
            wf = workflow_or_id

        record = execute_workflow(
            wf,
            trigger_type=trigger_type,
            event=event,
            host=self.host,
            initial_items=initial_items,
        )
        self._executions[record["id"]] = record
        return record

    def get_execution(self, execution_id: str) -> dict[str, Any] | None:
        return self._executions.get(execution_id)

    def list_executions(self, workflow_id: str) -> list[dict[str, Any]]:
        return [
            r for r in self._executions.values() if r.get("workflow_id") == workflow_id
        ]


__all__ = [
    "API_ROUTES",
    "API_ROUTE_DETAILS",
    "CAP_WORKFLOW",
    "Host",
    "MAX_CODE_BUDGET_MS",
    "NodeResult",
    "NodeType",
    "SandboxedCodeRunner",
    "Trigger",
    "WorkflowEngine",
    "cap_workflow_peer",
    "execute_workflow",
    "run_sandboxed_code",
    "validate_workflow",
]
