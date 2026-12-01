# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""
Ozma host adapter for the shared ``ozmalib.workflow`` (``ozflow``) engine.

Implements the ``Host`` interface defined in ``shared.workflow-core`` (R2, R4, R7):
- Product node library (``ozma.power``, ``ozma.hid``, ``ozma.capture``, ``ozma.ui_scene``)
- Host event bus -> trigger bridge (``OzmaEventTrigger``)
- In-memory or SQLite-backed workflow/execution persistence (``OzmaWorkflowStore``)
- Workflow lifecycle event emission (``OzmaEventBus``)
- FastAPI-compatible REST route mounter under ``/api/v1`` (``OzmaHttpMounter``)
- KeyStore / environment credential lookup (``OzmaWorkflowHost.secret``)
- Capability advertisement (``automation.workflow``)

Degrades cleanly when ``ozmalib.workflow`` or the compiled ``_ozflow`` extension
is absent, and maintains strict independence from ``ozagia``.
"""

from __future__ import annotations

import asyncio
import importlib
import json
import logging
import os
import re
import sqlite3
import time
import uuid
from collections.abc import Callable, Mapping
from dataclasses import dataclass, field
from pathlib import Path
from typing import Any, Protocol, runtime_checkable

try:
    from fastapi import HTTPException, Request
    from fastapi.responses import JSONResponse
except ImportError:  # pragma: no cover
    HTTPException = None  # type: ignore[assignment,misc]
    Request = Any  # type: ignore[assignment,misc]
    JSONResponse = None  # type: ignore[assignment,misc]

logger = logging.getLogger(__name__)

CAP_WORKFLOW = "automation.workflow"
CAP_WORKFLOW_PEER_PREFIX = "automation.workflow.peer:"
DEFAULT_API_PREFIX = "/api/v1"


@dataclass(frozen=True, slots=True)
class RouteTemplate:
    """Canonical REST route template matching ``ozflow::routes::RouteTemplate``."""

    method: str
    path: str
    name: str
    scope: str


CANONICAL_API_ROUTES: tuple[RouteTemplate, ...] = (
    RouteTemplate("GET", "/workflows", "list_workflows", "workflows:read"),
    RouteTemplate("POST", "/workflows", "create_workflow", "workflows:write"),
    RouteTemplate("GET", "/workflows/{id}", "get_workflow", "workflows:read"),
    RouteTemplate("PUT", "/workflows/{id}", "update_workflow", "workflows:write"),
    RouteTemplate("DELETE", "/workflows/{id}", "delete_workflow", "workflows:write"),
    RouteTemplate("POST", "/workflows/{id}/enable", "enable_workflow", "workflows:write"),
    RouteTemplate("POST", "/workflows/{id}/disable", "disable_workflow", "workflows:write"),
    RouteTemplate("POST", "/workflows/{id}/run", "run_workflow", "workflows:execute"),
    RouteTemplate("GET", "/workflows/{id}/executions", "list_workflow_executions", "workflows:read"),
    RouteTemplate("GET", "/executions/{id}", "get_execution", "workflows:read"),
    RouteTemplate("POST", "/executions/{id}/cancel", "cancel_execution", "workflows:execute"),
    RouteTemplate("GET", "/workflows/{id}/webhook-path", "get_webhook_path", "workflows:read"),
)


@dataclass(slots=True)
class NodeResult:
    """Multi-branch output produced by a workflow node execution."""

    items: list[dict[str, Any]]
    outputs: dict[str, list[dict[str, Any]]] = field(default_factory=dict)

    def __post_init__(self) -> None:
        if not self.outputs:
            self.outputs = {"main": list(self.items)}


@dataclass(frozen=True, slots=True)
class RecordedEvent:
    """Lifecycle event emitted by the workflow engine onto the host bus."""

    event_type: str
    payload: dict[str, Any]
    timestamp: float = field(default_factory=time.time)


@runtime_checkable
class NodeTypeProtocol(Protocol):
    """Protocol for workflow node implementations."""

    name: str
    params_schema: dict[str, Any]

    def run(self, items: list[dict[str, Any]], ctx: dict[str, Any]) -> NodeResult: ...


@runtime_checkable
class StoreProtocol(Protocol):
    """Protocol for workflow and execution record persistence."""

    def save_workflow(self, workflow: dict[str, Any]) -> None: ...
    def get_workflow(self, workflow_id: str) -> dict[str, Any] | None: ...
    def list_workflows(self) -> list[dict[str, Any]]: ...
    def delete_workflow(self, workflow_id: str) -> bool: ...
    def save_execution(self, record: dict[str, Any]) -> None: ...
    def get_execution(self, execution_id: str) -> dict[str, Any] | None: ...
    def list_executions(self, workflow_id: str) -> list[dict[str, Any]]: ...


@runtime_checkable
class EventBusProtocol(Protocol):
    """Protocol for workflow lifecycle event emission."""

    def emit(self, event_type: str, payload: dict[str, Any]) -> None: ...


@runtime_checkable
class EventTriggerProtocol(Protocol):
    """Protocol for host event bus -> workflow trigger matching."""

    def match_event(
        self, event_type: str, payload: dict[str, Any]
    ) -> list[dict[str, Any]] | None: ...


@runtime_checkable
class HttpMounterProtocol(Protocol):
    """Protocol for mounting shared workflow REST routes into a host API."""

    mount_prefix: str

    def route_templates(self) -> tuple[RouteTemplate, ...]: ...
    def full_paths(self) -> list[tuple[str, str, str, str]]: ...


@runtime_checkable
class HostProtocol(Protocol):
    """Protocol matching ``shared.workflow-core`` R2 ``Host`` interface."""

    name: str

    def node_types(self) -> dict[str, NodeTypeProtocol]: ...
    def event_trigger(self) -> EventTriggerProtocol: ...
    def store(self) -> StoreProtocol: ...
    def events(self) -> EventBusProtocol: ...
    def http(self) -> HttpMounterProtocol: ...
    def secret(self, name: str) -> str | None: ...


def get_workflow_backend() -> Any | None:
    """Return the compiled ``ozmalib.workflow`` backend if available, else ``None``."""
    try:
        mod = importlib.import_module("ozmalib.workflow")
    except ImportError:
        return None
    # Verify compiled extension or usable module surface if _ozflow is expected.
    if getattr(mod, "_ozflow", None) is None:
        try:
            importlib.import_module("ozmalib._ozflow")
        except ImportError:
            # Pure-Python or partial workflow module without _ozflow still degrades cleanly.
            return mod
    return mod


def is_ozflow_available() -> bool:
    """Return ``True`` when ``ozmalib._ozflow`` (or ``ozmalib.workflow``) is importable."""
    try:
        importlib.import_module("ozmalib._ozflow")
        return True
    except ImportError:
        return False


class OzmaNodeType:
    """Product-specific workflow node backed by an Ozma controller action handler."""

    def __init__(
        self,
        name: str,
        params_schema: dict[str, Any],
        handler: Callable[[list[dict[str, Any]], dict[str, Any]], NodeResult | list[dict[str, Any]]],
    ) -> None:
        self.name = name
        self.params_schema = params_schema
        self._handler = handler

    def run(self, items: list[dict[str, Any]], ctx: dict[str, Any] | None = None) -> NodeResult:
        context = dict(ctx or {})
        result = self._handler(items, context)
        if isinstance(result, NodeResult):
            return result
        return NodeResult(items=list(result))


class OzmaWorkflowStore:
    """
    Workflow and execution persistence backend.

    Operates purely in memory when ``db_path`` is ``None`` and uses SQLite
    (with WAL mode) when ``db_path`` is provided.
    """

    def __init__(self, db_path: str | Path | None = None) -> None:
        self._db_path = Path(db_path) if db_path is not None else None
        self._workflows: dict[str, dict[str, Any]] = {}
        self._executions: dict[str, dict[str, Any]] = {}
        self._conn: sqlite3.Connection | None = None
        if self._db_path is not None:
            self._init_sqlite(self._db_path)

    def _init_sqlite(self, path: Path) -> None:
        path.parent.mkdir(parents=True, exist_ok=True)
        self._conn = sqlite3.connect(str(path), check_same_thread=False)
        self._conn.execute("PRAGMA journal_mode=WAL")
        self._conn.execute(
            """
            CREATE TABLE IF NOT EXISTS workflows (
                id TEXT PRIMARY KEY,
                payload TEXT NOT NULL,
                updated_at REAL NOT NULL
            )
            """
        )
        self._conn.execute(
            """
            CREATE TABLE IF NOT EXISTS executions (
                id TEXT PRIMARY KEY,
                workflow_id TEXT NOT NULL,
                payload TEXT NOT NULL,
                created_at REAL NOT NULL
            )
            """
        )
        self._conn.execute(
            "CREATE INDEX IF NOT EXISTS idx_executions_workflow_id ON executions (workflow_id)"
        )
        self._conn.commit()

    def close(self) -> None:
        if self._conn is not None:
            self._conn.close()
            self._conn = None

    def save_workflow(self, workflow: dict[str, Any]) -> None:
        wf_id = str(workflow["id"])
        copy = dict(workflow)
        if self._conn is not None:
            self._conn.execute(
                """
                INSERT INTO workflows (id, payload, updated_at)
                VALUES (?, ?, ?)
                ON CONFLICT(id) DO UPDATE SET
                    payload = excluded.payload,
                    updated_at = excluded.updated_at
                """,
                (wf_id, json.dumps(copy), time.time()),
            )
            self._conn.commit()
        else:
            self._workflows[wf_id] = copy

    def get_workflow(self, workflow_id: str) -> dict[str, Any] | None:
        if self._conn is not None:
            row = self._conn.execute(
                "SELECT payload FROM workflows WHERE id = ?", (workflow_id,)
            ).fetchone()
            return json.loads(row[0]) if row else None
        wf = self._workflows.get(workflow_id)
        return dict(wf) if wf is not None else None

    def list_workflows(self) -> list[dict[str, Any]]:
        if self._conn is not None:
            rows = self._conn.execute(
                "SELECT payload FROM workflows ORDER BY updated_at ASC"
            ).fetchall()
            return [json.loads(r[0]) for r in rows]
        return [dict(wf) for wf in self._workflows.values()]

    def delete_workflow(self, workflow_id: str) -> bool:
        if self._conn is not None:
            cur = self._conn.execute("DELETE FROM workflows WHERE id = ?", (workflow_id,))
            self._conn.commit()
            return cur.rowcount > 0
        return self._workflows.pop(workflow_id, None) is not None

    def save_execution(self, record: dict[str, Any]) -> None:
        exec_id = str(record["id"])
        wf_id = str(record.get("workflow") or record.get("workflow_id") or "")
        copy = dict(record)
        if self._conn is not None:
            self._conn.execute(
                """
                INSERT INTO executions (id, workflow_id, payload, created_at)
                VALUES (?, ?, ?, ?)
                ON CONFLICT(id) DO UPDATE SET
                    workflow_id = excluded.workflow_id,
                    payload = excluded.payload
                """,
                (exec_id, wf_id, json.dumps(copy), time.time()),
            )
            self._conn.commit()
        else:
            self._executions[exec_id] = copy

    def get_execution(self, execution_id: str) -> dict[str, Any] | None:
        if self._conn is not None:
            row = self._conn.execute(
                "SELECT payload FROM executions WHERE id = ?", (execution_id,)
            ).fetchone()
            return json.loads(row[0]) if row else None
        rec = self._executions.get(execution_id)
        return dict(rec) if rec is not None else None

    def list_executions(self, workflow_id: str) -> list[dict[str, Any]]:
        if self._conn is not None:
            rows = self._conn.execute(
                "SELECT payload FROM executions WHERE workflow_id = ? ORDER BY created_at ASC",
                (workflow_id,),
            ).fetchall()
            return [json.loads(r[0]) for r in rows]
        return [
            dict(rec)
            for rec in self._executions.values()
            if (rec.get("workflow") or rec.get("workflow_id")) == workflow_id
        ]


class OzmaEventBus:
    """Host event bus receiving ``workflow.*`` lifecycle events."""

    def __init__(
        self,
        sink: Callable[[str, dict[str, Any]], Any] | None = None,
    ) -> None:
        self._sink = sink
        self.recorded: list[RecordedEvent] = []
        self._subscribers: list[Callable[[str, dict[str, Any]], Any]] = []

    def subscribe(self, callback: Callable[[str, dict[str, Any]], Any]) -> None:
        self._subscribers.append(callback)

    def emit(self, event_type: str, payload: dict[str, Any] | None = None) -> None:
        data = dict(payload or {})
        self.recorded.append(RecordedEvent(event_type=event_type, payload=data))
        for listener in ([self._sink] if self._sink is not None else []) + self._subscribers:
            try:
                res = listener(event_type, data)
                if asyncio.iscoroutine(res):
                    try:
                        loop = asyncio.get_running_loop()
                        loop.create_task(res)
                    except RuntimeError:
                        res.close()
            except Exception:
                logger.exception("Workflow event listener failed for %s", event_type)


class OzmaEventTrigger:
    """Bridges Ozma controller events to workflow triggers."""

    def __init__(self, patterns: list[str] | None = None) -> None:
        self._patterns: list[str] = list(patterns or [])

    def register_event(self, event_pattern: str) -> None:
        if event_pattern not in self._patterns:
            self._patterns.append(event_pattern)

    def match_event(
        self, event_type: str, payload: dict[str, Any] | None = None
    ) -> list[dict[str, Any]] | None:
        if self._patterns and not any(
            event_type == pat or (pat.endswith("*") and event_type.startswith(pat[:-1]))
            for pat in self._patterns
        ):
            return None
        return [{"event": event_type, **dict(payload or {})}]


class OzmaHttpMounter:
    """Mounts shared ``ozflow`` REST routes under Ozma's ``/api/v1`` prefix."""

    def __init__(
        self,
        mount_prefix: str = DEFAULT_API_PREFIX,
        backend: Any | None = None,
        default_handlers: Mapping[str, Callable[..., Any]] | None = None,
    ) -> None:
        self.mount_prefix = mount_prefix.rstrip("/") or DEFAULT_API_PREFIX
        self._backend = backend
        self._default_handlers = dict(default_handlers or {})
        self.mounted_routes: list[dict[str, str]] = []

    def route_templates(self) -> tuple[RouteTemplate, ...]:
        backend_routes = getattr(self._backend, "API_ROUTE_DETAILS", None) or getattr(
            self._backend, "API_ROUTES", None
        )
        if backend_routes:
            canonical_by_key = {(c.method, c.path): c for c in CANONICAL_API_ROUTES}
            resolved: list[RouteTemplate] = []
            for r in backend_routes:
                if isinstance(r, tuple) and len(r) >= 2:
                    method, path = str(r[0]), str(r[1])
                    fallback = canonical_by_key.get((method, path))
                    resolved.append(
                        RouteTemplate(
                            method=method,
                            path=path,
                            name=fallback.name if fallback else f"{method.lower()}_{path}",
                            scope=fallback.scope if fallback else "workflows:write",
                        )
                    )
                elif isinstance(r, dict):
                    resolved.append(
                        RouteTemplate(
                            method=str(r["method"]),
                            path=str(r["path"]),
                            name=str(r["name"]),
                            scope=str(r["scope"]),
                        )
                    )
                else:
                    resolved.append(
                        RouteTemplate(
                            method=str(getattr(r, "method")),
                            path=str(getattr(r, "path")),
                            name=str(getattr(r, "name")),
                            scope=str(getattr(r, "scope")),
                        )
                    )
            return tuple(resolved)
        return CANONICAL_API_ROUTES

    def full_paths(self) -> list[tuple[str, str, str, str]]:
        return [
            (r.method, f"{self.mount_prefix}{r.path}", r.name, r.scope)
            for r in self.route_templates()
        ]

    def mount(
        self,
        app_or_router: Any,
        handlers: Mapping[str, Callable[..., Any]] | None = None,
    ) -> list[dict[str, str]]:
        """
        Register workflow routes onto a FastAPI ``FastAPI`` / ``APIRouter`` or
        compatible router object exposing ``add_api_route``.
        """
        handler_map = dict(self._default_handlers)
        if handlers:
            handler_map.update(handlers)
        registered: list[dict[str, str]] = []
        for method, full_path, name, scope in self.full_paths():
            endpoint = handler_map.get(name) or _default_unwired_handler(name)
            if hasattr(app_or_router, "add_api_route"):
                app_or_router.add_api_route(
                    full_path,
                    endpoint,
                    methods=[method],
                    name=f"workflow:{name}",
                    tags=["workflows"],
                )
            elif hasattr(app_or_router, "add_route"):
                app_or_router.add_route(full_path, endpoint, methods=[method], name=name)
            entry = {
                "method": method,
                "path": full_path,
                "name": name,
                "scope": scope,
            }
            registered.append(entry)
        self.mounted_routes = registered
        return registered


def _default_unwired_handler(route_name: str) -> Callable[..., dict[str, Any]]:
    async def _handler() -> dict[str, Any]:
        return {"status": "not_implemented", "route": route_name}

    _handler.__name__ = f"workflow_{route_name}"
    return _handler


class OzmaWorkflowHost:
    """
    Ozma controller ``Host`` adapter for ``ozmalib.workflow``.

    Provides Ozma-specific node types, persistence, event bus/triggers,
    HTTP route mounting, KeyStore/env secret lookup, and capability advertisement.
    """

    name: str = "ozma"

    def __init__(
        self,
        *,
        db_path: str | Path | None = None,
        key_store: Any | None = None,
        secrets: Mapping[str, str] | None = None,
        event_sink: Callable[[str, dict[str, Any]], Any] | None = None,
        mount_prefix: str = DEFAULT_API_PREFIX,
        node_handlers: Mapping[str, Callable[[list[dict[str, Any]], dict[str, Any]], Any]]
        | None = None,
        peer_ozagia_live: bool = False,
    ) -> None:
        self._backend = get_workflow_backend()
        self._key_store = key_store
        self._secrets = dict(secrets or {})
        self._store = OzmaWorkflowStore(db_path=db_path)
        self._events = OzmaEventBus(sink=event_sink)
        self._event_trigger = OzmaEventTrigger()
        self._node_handlers = dict(node_handlers or {})
        self._peer_ozagia_live = peer_ozagia_live
        self._node_types = self._build_node_types()
        self._http = OzmaHttpMounter(
            mount_prefix=mount_prefix,
            backend=self._backend,
            default_handlers=self.http_handlers(),
        )

    @property
    def ozflow_available(self) -> bool:
        """Whether the compiled ``ozmalib._ozflow`` Rust extension is available."""
        return is_ozflow_available()

    def _build_node_types(self) -> dict[str, OzmaNodeType]:
        specs: list[tuple[str, dict[str, Any]]] = [
            (
                "ozma.power",
                {
                    "target": {"type": "string", "required": True},
                    "action": {
                        "type": "string",
                        "enum": ["wake", "shutdown", "reboot", "power_cycle", "status"],
                        "required": True,
                    },
                },
            ),
            (
                "ozma.hid",
                {
                    "target": {"type": "string", "required": True},
                    "action": {
                        "type": "string",
                        "enum": ["type", "key", "click", "move", "combo"],
                        "required": True,
                    },
                    "payload": {"type": "object", "required": False},
                },
            ),
            (
                "ozma.capture",
                {
                    "target": {"type": "string", "required": True},
                    "action": {
                        "type": "string",
                        "enum": ["snapshot", "ocr", "pixel"],
                        "required": True,
                    },
                    "region": {"type": "object", "required": False},
                },
            ),
            (
                "ozma.ui_scene",
                {
                    "target": {"type": "string", "required": True},
                    "action": {
                        "type": "string",
                        "enum": ["inspect", "click_element", "wait_element", "list_elements"],
                        "required": True,
                    },
                    "selector": {"type": "string", "required": False},
                },
            ),
        ]

        registry: dict[str, OzmaNodeType] = {}
        for node_name, schema in specs:
            handler = self._node_handlers.get(node_name) or self._default_node_handler(node_name)
            registry[node_name] = OzmaNodeType(
                name=node_name,
                params_schema=schema,
                handler=handler,
            )
        return registry

    @staticmethod
    def _default_node_handler(
        node_name: str,
    ) -> Callable[[list[dict[str, Any]], dict[str, Any]], NodeResult]:
        def _run(items: list[dict[str, Any]], ctx: dict[str, Any]) -> NodeResult:
            params = dict(ctx.get("params") or {})
            out_items = [
                {
                    **item,
                    "_ozma_node": node_name,
                    "_ozma_params": params,
                }
                for item in (items or [{}])
            ]
            return NodeResult(items=out_items)

        return _run

    def node_types(self) -> dict[str, OzmaNodeType]:
        return dict(self._node_types)

    def event_trigger(self) -> OzmaEventTrigger:
        return self._event_trigger

    def store(self) -> OzmaWorkflowStore:
        return self._store

    def events(self) -> OzmaEventBus:
        return self._events

    def http(self) -> OzmaHttpMounter:
        return self._http

    def http_handlers(self) -> dict[str, Callable[..., Any]]:
        """Build FastAPI-compatible route handlers for all canonical workflow routes."""
        host = self

        async def _read_json_body(request: Request, *, required: bool = True) -> dict[str, Any]:
            raw = await request.body()
            if not raw:
                if required:
                    raise HTTPException(
                        status_code=400,
                        detail={"code": "invalid_payload", "message": "JSON body is required"},
                    )
                return {}
            try:
                parsed = json.loads(raw)
            except ValueError as exc:
                raise HTTPException(
                    status_code=400,
                    detail={"code": "invalid_json", "message": f"Invalid JSON body: {exc}"},
                ) from exc
            if not isinstance(parsed, dict):
                raise HTTPException(
                    status_code=400,
                    detail={"code": "invalid_payload", "message": "JSON object body is required"},
                )
            return parsed

        def _require_workflow(workflow_id: str) -> dict[str, Any]:
            wf = host._store.get_workflow(workflow_id)
            if wf is None:
                raise HTTPException(
                    status_code=404,
                    detail={
                        "code": "workflow_not_found",
                        "message": f"Workflow {workflow_id!r} not found",
                    },
                )
            return wf

        def _require_ozflow() -> Any:
            if not host.ozflow_available or host._backend is None or not hasattr(
                host._backend, "execute_workflow"
            ):
                raise HTTPException(
                    status_code=503,
                    detail={
                        "code": "ozflow_unavailable",
                        "message": "ozmalib._ozflow workflow execution engine is not available",
                    },
                )
            return host._backend

        async def list_workflows() -> dict[str, Any]:
            return {
                "workflows": host._store.list_workflows(),
                "ozflow_available": host.ozflow_available,
            }

        async def create_workflow(request: Request) -> JSONResponse:
            body = await _read_json_body(request, required=True)
            wf = dict(body)
            wf_id = str(wf.get("id") or "").strip() or str(uuid.uuid4())
            wf["id"] = wf_id
            wf.setdefault("enabled", True)
            wf.setdefault("nodes", [])
            wf.setdefault("edges", [])
            if host.ozflow_available and host._backend is not None and hasattr(
                host._backend, "validate_workflow"
            ):
                try:
                    host._backend.validate_workflow(wf, host=host)
                except Exception as exc:
                    raise HTTPException(
                        status_code=400,
                        detail={"code": "invalid_workflow", "message": str(exc)},
                    ) from exc
            host._store.save_workflow(wf)
            host._events.emit("workflow.created", {"workflow_id": wf_id})
            return JSONResponse(status_code=201, content=wf)

        async def get_workflow(id: str) -> dict[str, Any]:
            return _require_workflow(id)

        async def update_workflow(id: str, request: Request) -> dict[str, Any]:
            existing = _require_workflow(id)
            body = await _read_json_body(request, required=True)
            updated = {**existing, **body, "id": id}
            if host.ozflow_available and host._backend is not None and hasattr(
                host._backend, "validate_workflow"
            ):
                try:
                    host._backend.validate_workflow(updated, host=host)
                except Exception as exc:
                    raise HTTPException(
                        status_code=400,
                        detail={"code": "invalid_workflow", "message": str(exc)},
                    ) from exc
            host._store.save_workflow(updated)
            host._events.emit("workflow.updated", {"workflow_id": id})
            return updated

        async def delete_workflow(id: str) -> dict[str, Any]:
            if not host._store.delete_workflow(id):
                raise HTTPException(
                    status_code=404,
                    detail={"code": "workflow_not_found", "message": f"Workflow {id!r} not found"},
                )
            host._events.emit("workflow.deleted", {"workflow_id": id})
            return {"deleted": True, "id": id}

        async def enable_workflow(id: str) -> dict[str, Any]:
            wf = _require_workflow(id)
            wf["enabled"] = True
            host._store.save_workflow(wf)
            host._events.emit("workflow.enabled", {"workflow_id": id})
            return wf

        async def disable_workflow(id: str) -> dict[str, Any]:
            wf = _require_workflow(id)
            wf["enabled"] = False
            host._store.save_workflow(wf)
            host._events.emit("workflow.disabled", {"workflow_id": id})
            return wf

        async def run_workflow(id: str, request: Request) -> dict[str, Any]:
            wf = _require_workflow(id)
            backend = _require_ozflow()
            body = await _read_json_body(request, required=False)
            trigger_type = str(body.get("trigger_type") or "manual")
            event = body.get("event")
            initial_items = body.get("initial_items")
            try:
                record = backend.execute_workflow(
                    wf,
                    trigger_type=trigger_type,
                    event=event,
                    host=host,
                    initial_items=initial_items,
                )
            except Exception as exc:
                raise HTTPException(
                    status_code=500,
                    detail={"code": "workflow_execution_failed", "message": str(exc)},
                ) from exc
            if isinstance(record, dict):
                record.setdefault("id", str(uuid.uuid4()))
                record.setdefault("workflow_id", id)
                host._store.save_execution(record)
                host._events.emit(
                    "workflow.executed",
                    {"workflow_id": id, "execution_id": record["id"]},
                )
            return record

        async def list_workflow_executions(id: str) -> dict[str, Any]:
            _require_workflow(id)
            return {"workflow_id": id, "executions": host._store.list_executions(id)}

        async def get_execution(id: str) -> dict[str, Any]:
            rec = host._store.get_execution(id)
            if rec is None:
                raise HTTPException(
                    status_code=404,
                    detail={"code": "execution_not_found", "message": f"Execution {id!r} not found"},
                )
            return rec

        async def cancel_execution(id: str) -> dict[str, Any]:
            rec = host._store.get_execution(id)
            if rec is None:
                raise HTTPException(
                    status_code=404,
                    detail={"code": "execution_not_found", "message": f"Execution {id!r} not found"},
                )
            _require_ozflow()
            rec["status"] = "cancelled"
            host._store.save_execution(rec)
            host._events.emit("workflow.execution_cancelled", {"execution_id": id})
            return rec

        async def get_webhook_path(id: str) -> dict[str, Any]:
            _require_workflow(id)
            return {
                "workflow_id": id,
                "webhook_path": f"{host._http.mount_prefix}/workflows/{id}/webhook",
            }

        return {
            "list_workflows": list_workflows,
            "create_workflow": create_workflow,
            "get_workflow": get_workflow,
            "update_workflow": update_workflow,
            "delete_workflow": delete_workflow,
            "enable_workflow": enable_workflow,
            "disable_workflow": disable_workflow,
            "run_workflow": run_workflow,
            "list_workflow_executions": list_workflow_executions,
            "get_execution": get_execution,
            "cancel_execution": cancel_execution,
            "get_webhook_path": get_webhook_path,
        }

    def secret(self, name: str) -> str | None:
        """
        Resolve a credential by name from explicit secrets, ``KeyStore``, or env.

        Checks in order:
        1. Explicit ``secrets`` mapping passed to the host
        2. ``key_store`` (supports ``get_secret(name)``, ``get(name)``, mapping access,
           or ``derive_subkey(f"workflow:{name}")``)
        3. Environment variables ``OZMA_SECRET_<SANITIZED_NAME>`` then ``<NAME>``
        """
        if not name:
            return None
        if name in self._secrets:
            return self._secrets[name]

        ks = self._key_store
        if ks is not None:
            for attr in ("get_secret", "get"):
                fn = getattr(ks, attr, None)
                if callable(fn):
                    try:
                        val = fn(name)
                        if val is not None:
                            return str(val)
                    except Exception:
                        logger.debug("KeyStore.%s(%r) failed", attr, name, exc_info=True)
            if isinstance(ks, Mapping) and name in ks:
                return str(ks[name])
            derive = getattr(ks, "derive_subkey", None)
            if callable(derive):
                try:
                    raw = derive(f"workflow:{name}")
                    if isinstance(raw, (bytes, bytearray)):
                        return raw.hex()
                    if raw is not None:
                        return str(raw)
                except Exception:
                    logger.debug("KeyStore locked or unavailable for secret %r", name)

        env_key = f"OZMA_SECRET_{re.sub(r'[^A-Za-z0-9]+', '_', name).upper()}"
        return os.environ.get(env_key) or os.environ.get(name)

    def capabilities(self) -> list[str]:
        """Return mesh capability strings advertised by this workflow host."""
        caps = [CAP_WORKFLOW]
        if self._peer_ozagia_live:
            caps.append(f"{CAP_WORKFLOW_PEER_PREFIX}ozagia")
        return caps
