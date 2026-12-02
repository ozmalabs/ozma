# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""Unified Automation & Trigger Fabric (Pillar 1).

Replaces Touch Portal, Stream Deck, n8n, AutoHotkey, and ESPHome automation
by intent: one Trigger -> Condition -> Action Graph engine with bidirectional
control-surface feedback and pluggable Ozma action executors.
"""

from __future__ import annotations

import re
import time
from typing import Any, Callable, Mapping

from fastapi import APIRouter, Body, HTTPException
from pydantic import BaseModel, Field

TRIGGER_KINDS = frozenset(
    {
        "hotkey",
        "hotstring",
        "surface_button",
        "surface_fader",
        "sensor_threshold",
        "webhook",
        "schedule",
        "window_focus",
    }
)

ACTION_KINDS = frozenset(
    {
        "hid.macro",
        "hid.type",
        "scenario.activate",
        "display.zone_snap",
        "display.ddc_brightness",
        "audio.route",
        "audio.volume",
        "lighting.ambilight",
        "cooling.curve",
        "device.gpio",
        "http.webhook",
        "agent.prompt",
    }
)


class TriggerFabricError(ValueError):
    """Raised when a trigger flow, condition, or action is invalid."""


def _interpolate(value: Any, ctx: Mapping[str, Any]) -> Any:
    if isinstance(value, str):
        def _repl(match: re.Match[str]) -> str:
            path = match.group(1).strip().split(".")
            cur: Any = ctx
            for part in path:
                if isinstance(cur, Mapping) and part in cur:
                    cur = cur[part]
                else:
                    return match.group(0)
            return str(cur)

        return re.sub(r"\{\{\s*([a-zA-Z0-9_.]+)\s*\}\}", _repl, value)
    if isinstance(value, list):
        return [_interpolate(v, ctx) for v in value]
    if isinstance(value, dict):
        return {k: _interpolate(v, ctx) for k, v in value.items()}
    return value


def evaluate_condition(cond: Mapping[str, Any], event: Mapping[str, Any]) -> bool:
    """Evaluate a condition spec against an incoming trigger event."""
    if not cond:
        return True
    if "all" in cond:
        return all(evaluate_condition(c, event) for c in cond["all"])
    if "any" in cond:
        return any(evaluate_condition(c, event) for c in cond["any"])

    app_id = cond.get("app_id")
    if app_id is not None and str(event.get("app_id") or "").lower() != str(app_id).lower():
        return False

    title_contains = cond.get("title_contains")
    if title_contains is not None and str(title_contains).lower() not in str(event.get("title") or "").lower():
        return False

    scenario_id = cond.get("scenario_id")
    if scenario_id is not None and str(event.get("scenario_id") or "") != str(scenario_id):
        return False

    metric = cond.get("metric")
    if metric is not None:
        metrics = event.get("metrics") or {}
        if metric not in metrics:
            return False
        actual = float(metrics[metric])
        op = str(cond.get("op") or "gt").lower()
        target = float(cond.get("value", 0.0))
        ops = {
            "gt": actual > target,
            "gte": actual >= target,
            "lt": actual < target,
            "lte": actual <= target,
            "eq": actual == target,
            "ne": actual != target,
        }
        if op not in ops or not ops[op]:
            return False

    return True


def trigger_matches(trigger: Mapping[str, Any], event: Mapping[str, Any]) -> bool:
    """Return True if ``trigger`` matches ``event``."""
    kind = str(trigger.get("kind") or "")
    if kind not in TRIGGER_KINDS:
        raise TriggerFabricError(f"unknown trigger kind `{kind}`")
    if str(event.get("kind") or "") != kind:
        return False

    for key in ("key", "hotkey", "surface_id", "control_id", "topic", "sensor_id"):
        if key in trigger and trigger[key] is not None:
            if str(event.get(key) or "").lower() != str(trigger[key]).lower():
                return False

    if kind == "sensor_threshold" and "threshold" in trigger:
        val = float(event.get("value", 0.0))
        thresh = float(trigger["threshold"])
        op = str(trigger.get("op") or "gt").lower()
        if op == "gt" and not (val > thresh):
            return False
        if op == "lt" and not (val < thresh):
            return False
        if op == "eq" and not (val == thresh):
            return False

    return True


class TriggerFabric:
    """In-memory Trigger -> Condition -> Action Graph registry & executor."""

    def __init__(self) -> None:
        self._flows: dict[str, dict[str, Any]] = {}
        self._handlers: dict[str, Callable[[dict[str, Any]], Any]] = {}

    def register_handler(self, action_kind: str, fn: Callable[[dict[str, Any]], Any]) -> None:
        if action_kind not in ACTION_KINDS:
            raise TriggerFabricError(f"unknown action kind `{action_kind}`")
        self._handlers[action_kind] = fn

    def upsert_flow(self, flow: Mapping[str, Any]) -> dict[str, Any]:
        flow_id = str(flow.get("id") or "").strip()
        if not flow_id:
            raise TriggerFabricError("flow `id` is required")
        trigger = flow.get("trigger") or {}
        if str(trigger.get("kind") or "") not in TRIGGER_KINDS:
            raise TriggerFabricError(f"unknown trigger kind `{trigger.get('kind')}`")
        actions = flow.get("actions") or []
        for act in actions:
            ak = str(act.get("kind") or "")
            if ak not in ACTION_KINDS:
                raise TriggerFabricError(f"unknown action kind `{ak}`")
        stored = dict(flow)
        stored.setdefault("enabled", True)
        self._flows[flow_id] = stored
        return stored

    def list_flows(self) -> list[dict[str, Any]]:
        return list(self._flows.values())

    def dispatch_event(self, event: Mapping[str, Any]) -> dict[str, Any]:
        """Match flows, run action pipelines with interpolation, and emit surface feedback."""
        traces: list[dict[str, Any]] = []
        surface_feedback: list[dict[str, Any]] = []

        for flow in self._flows.values():
            if not flow.get("enabled", True):
                continue
            if not trigger_matches(flow["trigger"], event):
                continue
            if not evaluate_condition(flow.get("condition") or {}, event):
                continue

            ctx = {"event": dict(event), "trigger": flow["trigger"], "flow_id": flow["id"]}
            steps_out: list[dict[str, Any]] = []
            failed = False

            for idx, raw_action in enumerate(flow.get("actions") or []):
                kind = str(raw_action["kind"])
                params = _interpolate(raw_action.get("params") or {}, ctx)
                t0 = time.monotonic()
                try:
                    handler = self._handlers.get(kind)
                    result = handler(params) if handler else {"dispatched": True, "params": params}
                    steps_out.append(
                        {
                            "step": idx,
                            "kind": kind,
                            "status": "ok",
                            "duration_ms": round((time.monotonic() - t0) * 1000.0, 3),
                            "result": result,
                        }
                    )
                except Exception as exc:
                    failed = True
                    steps_out.append(
                        {
                            "step": idx,
                            "kind": kind,
                            "status": "error",
                            "error": str(exc),
                        }
                    )
                    if not raw_action.get("continue_on_error"):
                        break

            traces.append(
                {
                    "flow_id": flow["id"],
                    "status": "error" if failed else "ok",
                    "steps": steps_out,
                }
            )
            if isinstance(flow.get("surface_feedback"), Mapping):
                fb = _interpolate(dict(flow["surface_feedback"]), ctx)
                fb["flow_id"] = flow["id"]
                fb["active"] = not failed
                surface_feedback.append(fb)

        return {"matched_flows": len(traces), "traces": traces, "surface_feedback": surface_feedback}


class _FlowPayload(BaseModel):
    id: str
    trigger: dict[str, Any]
    condition: dict[str, Any] = Field(default_factory=dict)
    actions: list[dict[str, Any]] = Field(default_factory=list)
    surface_feedback: dict[str, Any] | None = None
    enabled: bool = True


class _EventPayload(BaseModel):
    kind: str
    app_id: str | None = None
    title: str | None = None
    scenario_id: str | None = None
    hotkey: str | None = None
    surface_id: str | None = None
    control_id: str | None = None
    topic: str | None = None
    sensor_id: str | None = None
    value: Any = None
    metrics: dict[str, float] = Field(default_factory=dict)


def build_trigger_fabric_router(fabric: TriggerFabric | None = None) -> APIRouter:
    """Build `/api/v1/trigger-fabric/*` FastAPI router."""
    engine = fabric or TriggerFabric()
    router = APIRouter(prefix="/api/v1/trigger-fabric", tags=["trigger-fabric"])

    @router.get("/capabilities")
    def get_capabilities() -> dict[str, Any]:
        return {
            "trigger_kinds": sorted(TRIGGER_KINDS),
            "action_kinds": sorted(ACTION_KINDS),
        }

    @router.get("/flows")
    def list_flows() -> dict[str, Any]:
        return {"flows": engine.list_flows()}

    @router.post("/flows")
    def upsert_flow(payload: _FlowPayload = Body(...)) -> dict[str, Any]:
        try:
            stored = engine.upsert_flow(payload.model_dump())
        except TriggerFabricError as err:
            raise HTTPException(status_code=422, detail=str(err)) from err
        return {"flow": stored}

    @router.post("/events/dispatch")
    def dispatch_event(payload: _EventPayload = Body(...)) -> dict[str, Any]:
        try:
            return engine.dispatch_event(payload.model_dump(exclude_none=True))
        except TriggerFabricError as err:
            raise HTTPException(status_code=422, detail=str(err)) from err

    return router
