# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""Unit tests for Ozma's workflow Host adapter (controller/workflow_host.py)."""

from __future__ import annotations

import ast
import importlib
from pathlib import Path
from typing import Any

import pytest

from controller.workflow_host import (
    CANONICAL_API_ROUTES,
    CAP_WORKFLOW,
    HostProtocol,
    NodeResult,
    OzmaWorkflowHost,
    get_workflow_backend,
    is_ozflow_available,
)


def test_host_identity_and_protocol_conformance() -> None:
    host = OzmaWorkflowHost()
    assert host.name == "ozma"
    assert isinstance(host, HostProtocol)


def test_node_types_registered_and_executable() -> None:
    calls: list[tuple[str, list[dict[str, Any]], dict[str, Any]]] = []

    def power_handler(items: list[dict[str, Any]], ctx: dict[str, Any]) -> NodeResult:
        calls.append(("ozma.power", items, ctx))
        return NodeResult(
            items=[{"powered": True, **items[0]}],
            outputs={"main": [{"powered": True, **items[0]}]},
        )

    host = OzmaWorkflowHost(node_handlers={"ozma.power": power_handler})
    nodes = host.node_types()

    assert set(nodes.keys()) == {
        "ozma.power",
        "ozma.hid",
        "ozma.capture",
        "ozma.ui_scene",
    }
    for name, node in nodes.items():
        assert node.name == name
        assert isinstance(node.params_schema, dict)
        assert "target" in node.params_schema

    res = nodes["ozma.power"].run([{"host": "kvm-1"}], {"params": {"action": "wake"}})
    assert res.items == [{"powered": True, "host": "kvm-1"}]
    assert res.outputs["main"] == [{"powered": True, "host": "kvm-1"}]
    assert len(calls) == 1

    # Default handler works without hardware wired.
    hid_res = nodes["ozma.hid"].run([{"text": "hi"}], {"params": {"action": "type"}})
    assert hid_res.items[0]["_ozma_node"] == "ozma.hid"
    assert hid_res.outputs["main"] == hid_res.items


def test_secret_lookup_keystore_explicit_and_env(monkeypatch: pytest.MonkeyPatch) -> None:
    class FakeKeyStore:
        def __init__(self, locked: bool = False) -> None:
            self.locked = locked

        def derive_subkey(self, purpose: str) -> bytes:
            if self.locked:
                raise RuntimeError("key store locked")
            return f"subkey:{purpose}".encode("utf-8")

    monkeypatch.setenv("OZMA_SECRET_WEBHOOK_TOKEN", "env-webhook-secret")
    monkeypatch.setenv("DIRECT_ENV_KEY", "direct-val")

    host = OzmaWorkflowHost(
        key_store=FakeKeyStore(locked=False),
        secrets={"explicit_key": "explicit-val"},
    )
    assert host.secret("explicit_key") == "explicit-val"
    assert host.secret("db_key") == b"subkey:workflow:db_key".hex()
    assert host.secret("") is None

    # When KeyStore is locked/fails, falls back cleanly to environment.
    locked_host = OzmaWorkflowHost(key_store=FakeKeyStore(locked=True))
    assert locked_host.secret("webhook-token") == "env-webhook-secret"
    assert locked_host.secret("DIRECT_ENV_KEY") == "direct-val"
    assert locked_host.secret("nonexistent_secret_xyz") is None


def test_event_emission_and_trigger_matching() -> None:
    sink_events: list[tuple[str, dict[str, Any]]] = []
    sub_events: list[tuple[str, dict[str, Any]]] = []

    host = OzmaWorkflowHost(event_sink=lambda et, p: sink_events.append((et, p)))
    bus = host.events()
    bus.subscribe(lambda et, p: sub_events.append((et, p)))

    bus.emit("workflow.started", {"workflow_id": "wf-1", "exec_id": "ex-1"})
    bus.emit("workflow.completed", {"workflow_id": "wf-1", "exec_id": "ex-1"})

    assert [e.event_type for e in bus.recorded] == [
        "workflow.started",
        "workflow.completed",
    ]
    assert sink_events == sub_events
    assert len(sink_events) == 2

    trig = host.event_trigger()
    trig.register_event("node.power.*")
    assert trig.match_event("node.power.changed", {"state": "on"}) == [
        {"event": "node.power.changed", "state": "on"}
    ]
    assert trig.match_event("unrelated.event", {}) is None


def test_store_in_memory_and_sqlite(tmp_path: Path) -> None:
    for db_path in (None, tmp_path / "workflows.db"):
        host = OzmaWorkflowHost(db_path=db_path)
        store = host.store()

        wf = {"id": "wf-1", "name": "Power On", "enabled": True, "nodes": [], "edges": []}
        store.save_workflow(wf)
        assert store.get_workflow("wf-1") == wf
        assert len(store.list_workflows()) == 1

        rec = {"id": "ex-1", "workflow": "wf-1", "status": "success"}
        store.save_execution(rec)
        assert store.get_execution("ex-1") == rec
        assert store.list_executions("wf-1") == [rec]

        assert store.delete_workflow("wf-1") is True
        assert store.delete_workflow("wf-1") is False
        assert store.get_workflow("wf-1") is None
        store.close()


def test_http_route_mounting() -> None:
    class FakeRouter:
        def __init__(self) -> None:
            self.routes: list[dict[str, Any]] = []

        def add_api_route(
            self,
            path: str,
            endpoint: Any,
            *,
            methods: list[str],
            name: str,
            tags: list[str],
        ) -> None:
            self.routes.append(
                {
                    "path": path,
                    "endpoint": endpoint,
                    "methods": methods,
                    "name": name,
                    "tags": tags,
                }
            )

    host = OzmaWorkflowHost()
    router = FakeRouter()
    mounted = host.http().mount(router)

    assert len(mounted) == len(CANONICAL_API_ROUTES)
    paths = {(r["method"], r["path"]) for r in mounted}
    assert ("GET", "/api/v1/workflows") in paths
    assert ("POST", "/api/v1/workflows") in paths
    assert ("POST", "/api/v1/workflows/{id}/run") in paths
    assert ("GET", "/api/v1/executions/{id}") in paths
    assert ("POST", "/api/v1/executions/{id}/cancel") in paths
    assert len(router.routes) == len(CANONICAL_API_ROUTES)


def test_capabilities_advertisement() -> None:
    host = OzmaWorkflowHost()
    assert host.capabilities() == [CAP_WORKFLOW]
    assert "automation.workflow" in host.capabilities()
    assert "automation.workflow.peer:ozagia" not in host.capabilities()

    host_with_peer = OzmaWorkflowHost(peer_ozagia_live=True)
    assert host_with_peer.capabilities() == [
        "automation.workflow",
        "automation.workflow.peer:ozagia",
    ]


def test_degrades_cleanly_without_ozflow(monkeypatch: pytest.MonkeyPatch) -> None:
    real_import = importlib.import_module

    def _no_ozflow(name: str, package: str | None = None) -> Any:
        if name in ("ozmalib.workflow", "ozmalib._ozflow"):
            raise ImportError(f"simulated missing {name}")
        return real_import(name, package)

    monkeypatch.setattr(importlib, "import_module", _no_ozflow)

    assert is_ozflow_available() is False
    assert get_workflow_backend() is None

    host = OzmaWorkflowHost()
    assert host.ozflow_available is False
    assert host.name == "ozma"
    assert len(host.http().route_templates()) == len(CANONICAL_API_ROUTES)
    assert "automation.workflow" in host.capabilities()


def test_independent_from_ozagia() -> None:
    src_path = Path(__file__).resolve().parents[3] / "controller" / "workflow_host.py"
    tree = ast.parse(src_path.read_text(encoding="utf-8"))
    for node in ast.walk(tree):
        if isinstance(node, ast.Import):
            for alias in node.names:
                assert not alias.name.startswith("ozagia"), f"Forbidden import: {alias.name}"
        elif isinstance(node, ast.ImportFrom):
            mod = node.module or ""
            assert not mod.startswith("ozagia"), f"Forbidden import-from: {mod}"
