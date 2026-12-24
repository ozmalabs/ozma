# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""Project declared media controls into validated Ozma Widget IR v1 documents.

Each projected widget is validated against the repository's pinned
``sdk/spec/schemas/display/ir-v1.schema.json``. Widget IR is a semantic
widget projection, not an executable UI language; the limits of this
projection are recorded in :data:`PROJECTION_LIMITS` and exported alongside
the widgets.
"""
from __future__ import annotations

import json
from pathlib import Path
from typing import Any

from .declarations import ControlDecl, Declarations

WIDGET_IR_SCHEMA_ID = "org.ozma.widget-ir/1"
EXTENSION_NS = "org.ozma.media.desktop/1"
EXPORT_FORMAT = "org.ozma.media.desktop.widget-ir-export/1"

PROJECTION_LIMITS: tuple[str, ...] = (
    "Widget IR v1 has no interactive button, text input, list or slider kind; declared controls are projected as kind 'custom' with actions[].key carrying the stable task id, not as rendered native widgets.",
    "Widget IR DataBinding requires a metric and describes observed data dependencies; controls have no telemetry metric, so binding.metric is a synthetic command-intent metric (org.ozma.media.command.*) and action params carry declared argument metadata rather than executable bindings.",
    "Widget IR does not define command dispatch, confirmation/deadline enforcement, pending versus observed state, focus order or keyboard activation; the desktop host and the Rust playback owner enforce those contracts.",
    "Argument schema is projected from the declarations; the desktop validates and converts user input (for example position in seconds to milliseconds) before sending REPL commands to ozma-media-native.",
    "SourceDocument is synthesized from the loaded declarations (format, version, source_hash, parsed) because controls have no native widget source document.",
    "The declared media.resume task is host-owned and not bound by the shared Rust reducer (reducer_bound=false); the desktop dispatches it to the native player's resume command.",
    "playback-status is declared with value_knowledge 'unknown'; the desktop only displays observed owner status and never treats a pending request as confirmation.",
    "HLS/audio/subtitle playback options (Use HLS, audio/subtitle pickers populated asynchronously from native tracks <offer_id> --json) are host presentation inputs forwarded to the native play command as --hls/--audio N/--subtitle N with burn-in support validated per selected track; they are not declared arguments in the shared media interface spec and are not part of the projected action argument schema.",
    "Schema validation proves structural conformance of each projection document only; it does not certify the Tk renderer, accessible semantics, or physical audio/video output.",
)

# Catalog/detail tasks that the desktop actually presents as host interactions.
PRESENTED_CATALOG_TASKS = frozenset({"media.browse", "media.search", "media.details"})


class WidgetIrError(ValueError):
    """Widget IR projection or schema validation failed."""


def default_schema_path() -> Path:
    return (
        Path(__file__).resolve().parents[2]
        / "sdk"
        / "spec"
        / "schemas"
        / "display"
        / "ir-v1.schema.json"
    )


def _source(declarations: Declarations, task_id: str | None, control_id: str | None) -> dict[str, Any]:
    parsed: dict[str, Any] = {
        "application_id": declarations.application_id,
        "application_revision": declarations.application_revision,
        "interface_document_id": declarations.interface_document_id,
        "interface_revision": declarations.interface_revision,
    }
    if task_id is not None:
        parsed["task_id"] = task_id
    if control_id is not None:
        parsed["control_id"] = control_id
    return {
        "format": "org.ozma.media/declarations",
        "version": "1",
        "source_hash": declarations.source_hash,
        "parsed": parsed,
    }


def project_control(control: ControlDecl, declarations: Declarations, action_index: int = 0) -> dict[str, Any]:
    """Project one declared control to a Widget IR v1 document."""
    if not control.arguments and control.activation != "discrete" and control.is_transport:
        # Non-discrete controls must declare their absolute argument.
        raise WidgetIrError(f"control {control.control_id!r} is {control.activation} without arguments")
    presented = control.is_transport or control.task_id in PRESENTED_CATALOG_TASKS
    action_params: dict[str, Any] = {
        "task_id": control.task_id,
        "activation": control.activation,
        "cadence": control.cadence,
        "confirmation": control.confirmation,
        "arguments": [argument.to_dict() for argument in control.arguments],
    }
    if control.updates is not None:
        action_params["updates"] = control.updates
    widget: dict[str, Any] = {
        "id": f"org.ozma.media.desktop.{control.control_id}",
        "kind": "custom",
        "role": "transport-control" if control.is_transport else "catalog-control",
        "binding": {
            "metric": f"org.ozma.media.command.{control.operation}",
            "source": control.feedback.source,
            "format": "stable-task-id",
            "value_type": "string",
            "property": "request",
        },
        "label": control.label,
        "actions": [
            {
                "key": control.task_id,
                "action_id": action_index,
                "label": control.label,
                "permissions": list(control.permissions),
                "params": action_params,
            }
        ],
        "accessibility": {
            "label": control.label,
            "description": control.description,
            "role": "button",
            "reduced_motion": True,
        },
        "layout": {
            "zone": "transport" if control.is_transport else "catalog",
            "responsive_priority": 10 if control.is_transport else 5,
        },
        "style": {
            "classes": [
                "ozma-media",
                "transport-control" if control.is_transport else "catalog-control",
            ]
        },
        "extensions": {
            EXTENSION_NS: {
                "projection": "desktop-control",
                "task_id": control.task_id,
                "operation": control.operation,
                "contract": control.contract,
                "revision": control.contract_revision,
                "permissions": list(control.permissions),
                "confirmation": control.confirmation,
                "updates": control.updates,
                "interface_task_id": control.interface_task_id,
                "control_id": control.control_id,
                "phase": control.phase,
                "mode": control.mode,
                "role": control.role,
                "activation": control.activation,
                "cadence": control.cadence,
                "arguments": [argument.to_dict() for argument in control.arguments],
                "feedback": control.feedback.to_dict(),
                "is_transport": control.is_transport,
                "reducer_bound": control.reducer_bound,
                "presented": presented,
                "shortcut": control.shortcut,
                "tk_binding": control.tk_binding,
            }
        },
        "source": _source(declarations, control.task_id, control.control_id),
    }
    if control.shortcut:
        widget["accessibility"]["keyboard_shortcut"] = control.shortcut
    return widget


def project_status(declarations: Declarations) -> dict[str, Any]:
    """Project the declared playback-status content entity to Widget IR."""
    content = declarations.content.get("content.playback-status")
    if content is None:
        raise WidgetIrError("declared content.playback-status is missing")
    widget: dict[str, Any] = {
        "id": "org.ozma.media.desktop.content.playback-status",
        "kind": "status",
        "role": "transport-status",
        "binding": {
            "metric": "org.ozma.media.playback.state",
            "source": "media-playback-owner",
            "format": "observed-playback-status",
            "value_type": "enum",
            "property": "state",
        },
        "label": "Playback status",
        "accessibility": {
            "label": "Playback status",
            "description": (
                "Observed playback state, position, duration, lease state and intent "
                "state reported by the native playback owner."
            ),
            "role": "status",
            "reduced_motion": True,
        },
        "layout": {"zone": "transport", "responsive_priority": 20},
        "style": {"classes": ["ozma-media", "transport-status"]},
        "extensions": {
            EXTENSION_NS: {
                "projection": "desktop-status",
                "content_id": content.id,
                "entity": {
                    "type": content.entity_type,
                    "scope": content.entity_scope,
                    "id": content.entity_id,
                },
                "declared_role": content.role,
                "value_knowledge": content.value_knowledge,
                "visibility": list(content.visibility),
                "urgency": content.urgency,
                "initial_observed_state": "unknown",
            }
        },
        "source": _source(declarations, None, None),
    }
    return widget


def project_all(declarations: Declarations) -> list[dict[str, Any]]:
    """Project every declared control plus the playback-status widget."""
    widgets: list[dict[str, Any]] = []
    seen_ids: set[str] = set()
    order = {task_id: index for index, task_id in enumerate(
        [c.task_id for c in declarations.transport_controls()]
    )}
    # Transport controls first in desktop order, then remaining declared controls.
    ordered = sorted(
        enumerate(declarations.controls),
        key=lambda item: (0, order[item[1].task_id])
        if item[1].task_id in order
        else (1, item[0]),
    )
    for index, (_, control) in enumerate(ordered):
        widget = project_control(control, declarations, action_index=index)
        if widget["id"] in seen_ids:
            raise WidgetIrError(f"duplicate projected widget id {widget['id']!r}")
        seen_ids.add(widget["id"])
        widgets.append(widget)
    status = project_status(declarations)
    if status["id"] in seen_ids:
        raise WidgetIrError(f"duplicate projected widget id {status['id']!r}")
    widgets.append(status)
    return widgets


def load_schema(schema_path: str | Path | None = None) -> tuple[dict[str, Any], Path]:
    path = Path(schema_path) if schema_path is not None else default_schema_path()
    try:
        schema = json.loads(path.read_text(encoding="utf-8"))
    except (OSError, json.JSONDecodeError) as exc:
        raise WidgetIrError(f"cannot load Widget IR schema at {path}: {exc}") from exc
    if not isinstance(schema, dict):
        raise WidgetIrError(f"Widget IR schema at {path} is not a JSON object")
    return schema, path


def validate_widgets(widgets: list[dict[str, Any]], schema_path: str | Path | None = None) -> None:
    """Validate projected widgets against the pinned Ozma Widget IR schema.

    Also enforces semantic invariants of the desktop projection (unique ids,
    stable action keys). Raises :class:`WidgetIrError` on any failure.
    """
    schema, path = load_schema(schema_path)
    try:
        from jsonschema import Draft202012Validator  # type: ignore
    except ImportError as exc:  # pragma: no cover - exercised only without dependency
        raise WidgetIrError(
            "jsonschema is required to validate Widget IR projections against "
            f"{path}; install the 'jsonschema' Python package"
        ) from exc
    validator = Draft202012Validator(schema)
    errors: list[str] = []
    seen_ids: set[str] = set()
    for index, widget in enumerate(widgets):
        if not isinstance(widget, dict):
            errors.append(f"widget {index} is not an object")
            continue
        for error in sorted(validator.iter_errors(widget), key=lambda e: list(e.absolute_path)):
            location = "/".join(str(part) for part in error.absolute_path) or "<root>"
            errors.append(f"widget {widget.get('id', index)!r} at {location}: {error.message}")
        widget_id = widget.get("id")
        if isinstance(widget_id, str):
            if widget_id in seen_ids:
                errors.append(f"duplicate widget id {widget_id!r}")
            seen_ids.add(widget_id)
        actions = widget.get("actions")
        if isinstance(actions, list):
            keys: set[str] = set()
            for action in actions:
                key = action.get("key") if isinstance(action, dict) else None
                if isinstance(key, str):
                    if key in keys:
                        errors.append(f"widget {widget_id!r} has duplicate action key {key!r}")
                    keys.add(key)
    if errors:
        raise WidgetIrError(
            "Widget IR validation failed:\n - " + "\n - ".join(errors)
        )


def export_document(
    declarations: Declarations,
    schema_path: str | Path | None = None,
    validate: bool = True,
) -> dict[str, Any]:
    """Build the validated export document for all projected widgets."""
    widgets = project_all(declarations)
    if validate:
        validate_widgets(widgets, schema_path)
    schema, _ = load_schema(schema_path)
    return {
        "format": EXPORT_FORMAT,
        "application": {
            "id": declarations.application_id,
            "revision": declarations.application_revision,
        },
        "interface": {
            "document_id": declarations.interface_document_id,
            "revision": declarations.interface_revision,
            "predicate_vocabulary": declarations.predicate_vocabulary,
            "profile_revision": declarations.profile_revision,
        },
        "source_hash": declarations.source_hash,
        "widget_schema": {
            "id": WIDGET_IR_SCHEMA_ID,
            "$id": schema.get("$id"),
            "title": schema.get("title"),
        },
        "projection_limits": list(PROJECTION_LIMITS),
        "widgets": widgets,
    }
