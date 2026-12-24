# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""Load and validate the real media Application IR + InterfaceIntent specs.

Nothing in this module invents playback declarations. Every control's stable
task id, contract, permissions, confirmation flag, activation, arguments and
feedback expectation comes from ``spec/media-application-ir.json`` and
``spec/media-interface-intent.json``. Missing, ambiguous, duplicate or
mismatched declarations fail closed with :class:`DeclarationError`.
"""
from __future__ import annotations

from dataclasses import dataclass, field
import hashlib
import json
from pathlib import Path
from typing import Any

APPLICATION_SCHEMA = "org.ozma.application/1"
INTERFACE_SCHEMA = "org.ozma.interface-intent/1"
PROFILE_REVISION = "draft-1"
CONTRACT = "media"
CONTRACT_REVISION = "1"
PLAYBACK_PERMISSION = "media.playback.write"
CATALOG_PERMISSION = "media.catalog.read"
PLAYBACK_SLOT = "playback"
PLAYBACK_OWNER_SOURCE = "media-playback-owner"
CATALOG_OWNER_SOURCE = "media-catalog-owner"
CADENCE = "one-shot"

# The five transport tasks presented by this desktop surface. Values are the
# contract pinned by spec_binding.py (play/pause/seek/stop) plus the declared
# host-owned resume task that the shared reducer intentionally does not bind.
TRANSPORT_EXPECTATIONS: dict[str, dict[str, Any]] = {
    "media.resume": {
        "operation": "resume",
        "confirmation": True,
        "activation": "discrete",
        "role": "primary",
        "arguments": {"offer_id": "string", "position_ms": "integer"},
        "reducer_bound": False,
    },
    "media.play": {
        "operation": "play",
        "confirmation": True,
        "activation": "discrete",
        "role": "primary",
        "arguments": {"offer_id": "string", "position_ms": "integer"},
        "reducer_bound": True,
    },
    "media.pause": {
        "operation": "pause",
        "confirmation": False,
        "activation": "discrete",
        "role": "primary",
        "arguments": {},
        "reducer_bound": True,
    },
    "media.seek": {
        "operation": "seek",
        "confirmation": False,
        "activation": "absolute",
        "role": "supporting",
        "arguments": {"position_ms": "integer"},
        "reducer_bound": True,
    },
    "media.stop": {
        "operation": "stop",
        "confirmation": False,
        "activation": "discrete",
        "role": "primary",
        "arguments": {},
        "reducer_bound": True,
    },
}

# Host/catalog tasks that are declared but not operating-system transport.
CATALOG_EXPECTATIONS: dict[str, dict[str, Any]] = {
    "media.library": {"operation": "library", "updates": "library"},
    "media.browse": {"operation": "browse", "updates": "browse"},
    "media.search": {"operation": "search", "updates": "searchResults"},
    "media.details": {"operation": "details", "updates": "details"},
    "media.track.select": {"operation": "track.select", "updates": None},
}

# Presentation metadata only (labels, accessible descriptions, keyboard
# shortcuts). Bindings and task ids always come from the loaded declarations.
PRESENTATION: dict[str, dict[str, str]] = {
    "media.play": {
        "label": "Play",
        "description": "Start playback of the selected work and exact edition.",
        "shortcut": "Alt+1",
        "tk_binding": "<Alt-Key-1>",
    },
    "media.pause": {
        "label": "Pause",
        "description": "Pause the current playback session.",
        "shortcut": "Alt+2",
        "tk_binding": "<Alt-Key-2>",
    },
    "media.resume": {
        "label": "Resume",
        "description": "Resume paused playback of the current session.",
        "shortcut": "Alt+3",
        "tk_binding": "<Alt-Key-3>",
    },
    "media.seek": {
        "label": "Seek",
        "description": "Focus the seek position field; enter seconds or mm:ss and press Enter.",
        "shortcut": "Alt+4",
        "tk_binding": "<Alt-Key-4>",
    },
    "media.stop": {
        "label": "Stop",
        "description": "Stop playback, release the playback lease, and persist progress.",
        "shortcut": "Alt+5",
        "tk_binding": "<Alt-Key-5>",
    },
    "media.library": {
        "label": "Library",
        "description": "Load the media library (host task, represented by Browse here).",
        "shortcut": "",
        "tk_binding": "",
    },
    "media.browse": {
        "label": "Browse library",
        "description": "Browse the media catalog.",
        "shortcut": "Alt+B",
        "tk_binding": "<Alt-Key-b>",
    },
    "media.search": {
        "label": "Search",
        "description": "Search the media catalog.",
        "shortcut": "Ctrl+F",
        "tk_binding": "<Control-Key-f>",
    },
    "media.details": {
        "label": "Select exact edition",
        "description": "Select an offer for the exact work id and edition id.",
        "shortcut": "Alt+E",
        "tk_binding": "<Alt-Key-e>",
    },
    "media.track.select": {
        "label": "Select track",
        "description": "Select an audio or subtitle track (host task, not presented here).",
        "shortcut": "",
        "tk_binding": "",
    },
}

# Order of transport controls on the desktop surface. Keys are stable task ids
# resolved against the declarations; unknown tasks are rejected.
TRANSPORT_DISPLAY_ORDER = (
    "media.play",
    "media.pause",
    "media.resume",
    "media.seek",
    "media.stop",
)

# Observed playback states that allow a control to be offered. These gate the
# UI only; the playback owner remains authoritative and re-validates commands.
ALLOWED_OBSERVED_STATES: dict[str, tuple[str, ...]] = {
    "media.play": ("idle", "closed", "ended", "failed", "lost", "paused", "playing"),
    "media.pause": ("playing",),
    "media.resume": ("paused",),
    "media.seek": ("playing", "paused"),
    "media.stop": ("playing", "paused", "ended", "failed"),
}

# Observation that settles a request for UI pending-state display.
EXPECTED_OBSERVATION: dict[str, str | None] = {
    "media.play": "playing",
    "media.resume": "playing",
    "media.pause": "paused",
    "media.seek": "seeked",
    "media.stop": "stopped",
}


class DeclarationError(ValueError):
    """The shared declarations are missing, malformed or inconsistent."""


@dataclass(frozen=True)
class ArgumentDecl:
    name: str
    type: str
    unit: str | None = None
    minimum: int | float | None = None
    precision: int | float | None = None

    def to_dict(self) -> dict[str, Any]:
        result: dict[str, Any] = {"name": self.name, "type": self.type}
        if self.unit is not None:
            result["unit"] = self.unit
        if self.minimum is not None:
            result["minimum"] = self.minimum
        if self.precision is not None:
            result["precision"] = self.precision
        return result


@dataclass(frozen=True)
class FeedbackDecl:
    source: str
    kind: str
    deadline_ms: int
    clock: str

    def to_dict(self) -> dict[str, Any]:
        return {
            "source": self.source,
            "kind": self.kind,
            "deadline_ms": self.deadline_ms,
            "clock": self.clock,
        }


@dataclass(frozen=True)
class ControlDecl:
    """One control bound to one stable application task id."""

    task_id: str
    operation: str
    interface_task_id: str
    control_id: str
    contract: str
    contract_revision: str
    permissions: tuple[str, ...]
    confirmation: bool
    updates: str | None
    phase: str
    mode: str
    role: str
    activation: str
    cadence: str
    arguments: tuple[ArgumentDecl, ...]
    feedback: FeedbackDecl
    is_transport: bool
    reducer_bound: bool
    label: str
    description: str
    shortcut: str
    tk_binding: str

    def argument(self, name: str) -> ArgumentDecl | None:
        for item in self.arguments:
            if item.name == name:
                return item
        return None

    def to_binding_dict(self) -> dict[str, Any]:
        return {
            "task_id": self.task_id,
            "operation": self.operation,
            "contract": self.contract,
            "revision": self.contract_revision,
            "permissions": list(self.permissions),
            "confirmation": self.confirmation,
            "updates": self.updates,
            "interface_task_id": self.interface_task_id,
            "control_id": self.control_id,
            "phase": self.phase,
            "mode": self.mode,
            "role": self.role,
            "activation": self.activation,
            "cadence": self.cadence,
            "arguments": [a.to_dict() for a in self.arguments],
            "feedback": self.feedback.to_dict(),
            "is_transport": self.is_transport,
            "reducer_bound": self.reducer_bound,
        }


@dataclass(frozen=True)
class ContentDecl:
    """Declared content entity (e.g. content.playback-status)."""

    id: str
    entity_type: str
    entity_scope: str
    entity_id: str
    role: str
    value_knowledge: str
    visibility: tuple[str, ...]
    urgency: str | None


@dataclass(frozen=True)
class Declarations:
    application_id: str
    application_revision: str
    interface_document_id: str
    interface_revision: str
    predicate_vocabulary: str
    profile_revision: str
    source_hash: str
    source_paths: tuple[str, str]
    controls: tuple[ControlDecl, ...]
    content: dict[str, ContentDecl] = field(default_factory=dict)

    def by_task(self) -> dict[str, ControlDecl]:
        return {control.task_id: control for control in self.controls}

    def control(self, task_id: str) -> ControlDecl:
        try:
            return self.by_task()[task_id]
        except KeyError as exc:
            raise KeyError(f"no declared control for task {task_id!r}") from exc

    def transport_controls(self) -> tuple[ControlDecl, ...]:
        by_task = self.by_task()
        ordered: list[ControlDecl] = []
        for task_id in TRANSPORT_DISPLAY_ORDER:
            control = by_task.get(task_id)
            if control is None or not control.is_transport:
                raise DeclarationError(
                    f"declared transport control missing for stable task id {task_id!r}"
                )
            ordered.append(control)
        return tuple(ordered)

    def declared_catalog_sources(self) -> dict[str, str]:
        """Feedback sources for the declared catalog/detail tasks."""
        result: dict[str, str] = {}
        for task_id in CATALOG_EXPECTATIONS:
            result[task_id] = self.control(task_id).feedback.source
        return result


def default_spec_dir() -> Path:
    """Repository-relative default: ../ozma-media-intent/spec from this package."""
    return Path(__file__).resolve().parents[2] / "ozma-media-intent" / "spec"


def _no_duplicate_keys(pairs: list[tuple[str, Any]]) -> dict[str, Any]:
    result: dict[str, Any] = {}
    for key, value in pairs:
        if key in result:
            raise ValueError(f"duplicate JSON key: {key!r}")
        result[key] = value
    return result


def _load_json(path: Path, label: str) -> tuple[str, Any]:
    try:
        text = path.read_text(encoding="utf-8")
    except OSError as exc:
        raise DeclarationError(f"cannot read {label} at {path}: {exc}") from exc
    try:
        parsed = json.loads(text, object_pairs_hook=_no_duplicate_keys)
    except (json.JSONDecodeError, ValueError) as exc:
        raise DeclarationError(f"invalid {label} JSON at {path}: {exc}") from exc
    if not isinstance(parsed, dict):
        raise DeclarationError(f"{label} root must be a JSON object ({path})")
    return text, parsed


def _nonempty_string(value: Any) -> bool:
    return isinstance(value, str) and value.strip() != ""


def _unique_ids(records: list[Any], collection: str, errors: list[str]) -> None:
    seen: set[str] = set()
    for index, record in enumerate(records):
        if not isinstance(record, dict):
            errors.append(f"interface intent {collection}[{index}] must be an object")
            continue
        record_id = record.get("id")
        if not _nonempty_string(record_id):
            errors.append(f"interface intent {collection}[{index}] needs a nonempty string id")
        elif record_id in seen:
            errors.append(f"interface intent {collection} has duplicate id {record_id!r}")
        else:
            seen.add(record_id)


def _parse_arguments(raw: Any, context: str, errors: list[str]) -> tuple[ArgumentDecl, ...]:
    if raw is None:
        return ()
    if not isinstance(raw, list):
        errors.append(f"{context}: arguments must be an array")
        return ()
    parsed: list[ArgumentDecl] = []
    seen: set[str] = set()
    for index, item in enumerate(raw):
        if not isinstance(item, dict):
            errors.append(f"{context}: argument {index} must be an object")
            continue
        name = item.get("name")
        kind = item.get("type")
        if not _nonempty_string(name) or not _nonempty_string(kind):
            errors.append(f"{context}: argument {index} needs string name and type")
            continue
        if name in seen:
            errors.append(f"{context}: duplicate argument {name!r}")
            continue
        seen.add(name)
        unit = item.get("unit")
        minimum = item.get("minimum")
        precision = item.get("precision")
        if unit is not None and not isinstance(unit, str):
            errors.append(f"{context}: argument {name!r} unit must be a string")
        if minimum is not None and (isinstance(minimum, bool) or not isinstance(minimum, (int, float))):
            errors.append(f"{context}: argument {name!r} minimum must be a number")
        if precision is not None and (isinstance(precision, bool) or not isinstance(precision, (int, float))):
            errors.append(f"{context}: argument {name!r} precision must be a number")
        parsed.append(
            ArgumentDecl(
                name=name,
                type=kind,
                unit=unit if isinstance(unit, str) else None,
                minimum=minimum if isinstance(minimum, (int, float)) and not isinstance(minimum, bool) else None,
                precision=precision if isinstance(precision, (int, float)) and not isinstance(precision, bool) else None,
            )
        )
    return tuple(parsed)


def _parse_feedback(raw: Any, context: str, errors: list[str]) -> FeedbackDecl:
    if not isinstance(raw, dict):
        errors.append(f"{context}: feedback must be an object")
        return FeedbackDecl("", "", 0, "")
    source = raw.get("source")
    kind = raw.get("kind")
    deadline = raw.get("deadline_ms")
    clock = raw.get("clock")
    if not _nonempty_string(source):
        errors.append(f"{context}: feedback.source must be a nonempty string")
    if not _nonempty_string(kind):
        errors.append(f"{context}: feedback.kind must be a nonempty string")
    if isinstance(deadline, bool) or not isinstance(deadline, int) or deadline <= 0:
        errors.append(f"{context}: feedback.deadline_ms must be a positive integer")
        deadline = 0
    if not _nonempty_string(clock):
        errors.append(f"{context}: feedback.clock must be a nonempty string")
    return FeedbackDecl(
        source=source if isinstance(source, str) else "",
        kind=kind if isinstance(kind, str) else "",
        deadline_ms=int(deadline),
        clock=clock if isinstance(clock, str) else "",
    )


def compile_declarations(application_text: str, intent_text: str, source_paths: tuple[str, str] = ("", "")) -> Declarations:
    """Validate and compile the two declaration documents into bindings."""
    try:
        app = json.loads(application_text, object_pairs_hook=_no_duplicate_keys)
        intent = json.loads(intent_text, object_pairs_hook=_no_duplicate_keys)
    except (json.JSONDecodeError, ValueError) as exc:
        raise DeclarationError(f"invalid declaration JSON: {exc}") from exc
    if not isinstance(app, dict) or not isinstance(intent, dict):
        raise DeclarationError("application and interface declarations must be JSON objects")

    errors: list[str] = []
    if app.get("schema") != APPLICATION_SCHEMA:
        errors.append(
            f"application schema mismatch: expected {APPLICATION_SCHEMA!r}, found {app.get('schema')!r}"
        )
    app_id = app.get("app_id")
    app_revision = app.get("revision")
    if not _nonempty_string(app_id):
        errors.append("application app_id must be a nonempty string")
    if not _nonempty_string(app_revision):
        errors.append("application revision must be a nonempty string")
    if not isinstance(app.get("tasks"), dict) or not app.get("tasks"):
        errors.append("application must declare a non-empty tasks object")
    if not isinstance(app.get("state"), dict):
        errors.append("application must declare a state object")
    else:
        playback_state = app["state"].get(PLAYBACK_SLOT)
        if not isinstance(playback_state, dict) or playback_state.get("owner") != "service":
            errors.append(f"application state.{PLAYBACK_SLOT} must be service-owned")

    if intent.get("schema") != INTERFACE_SCHEMA:
        errors.append(
            f"interface intent schema mismatch: expected {INTERFACE_SCHEMA!r}, found {intent.get('schema')!r}"
        )
    if intent.get("profile_revision") != PROFILE_REVISION:
        errors.append(
            f"interface intent profile_revision mismatch: expected {PROFILE_REVISION!r}, "
            f"found {intent.get('profile_revision')!r}"
        )
    document_id = intent.get("document_id")
    intent_revision = intent.get("revision")
    vocabulary = intent.get("predicate_vocabulary")
    for label, value in (
        ("document_id", document_id),
        ("revision", intent_revision),
        ("predicate_vocabulary", vocabulary),
    ):
        if not _nonempty_string(value):
            errors.append(f"interface intent {label} must be a nonempty string")
    intent_app = intent.get("application") if isinstance(intent.get("application"), dict) else {}
    if intent_app.get("id") != app_id:
        errors.append(
            f"interface intent application.id mismatch: expected {app_id!r}, found {intent_app.get('id')!r}"
        )
    if intent_app.get("revision") != app_revision:
        errors.append(
            "interface intent application.revision mismatch: "
            f"expected {app_revision!r}, found {intent_app.get('revision')!r}"
        )
    for key in ("tasks", "controls", "content"):
        if not isinstance(intent.get(key), list):
            errors.append(f"interface intent must declare a {key} array")
    raw_tasks = intent.get("tasks") if isinstance(intent.get("tasks"), list) else []
    raw_controls = intent.get("controls") if isinstance(intent.get("controls"), list) else []
    raw_content = intent.get("content") if isinstance(intent.get("content"), list) else []
    _unique_ids(raw_tasks, "tasks", errors)
    _unique_ids(raw_controls, "controls", errors)
    _unique_ids(raw_content, "content", errors)

    app_tasks = app.get("tasks") if isinstance(app.get("tasks"), dict) else {}
    required_task_ids = list(TRANSPORT_EXPECTATIONS) + list(CATALOG_EXPECTATIONS)
    for task_id in required_task_ids:
        if task_id not in app_tasks:
            errors.append(f"application task missing for required stable task id {task_id!r}")

    # Reject application tasks that claim a transport/catalog operation under
    # a different stable task id (same rule as spec_binding.py).
    operation_owner: dict[str, str] = {}
    for expected_id, expectation in {**TRANSPORT_EXPECTATIONS, **CATALOG_EXPECTATIONS}.items():
        operation_owner[expectation["operation"]] = expected_id
    for task_id, task in app_tasks.items():
        if not isinstance(task, dict):
            errors.append(f"application task {task_id!r} must be an object")
            continue
        if task.get("contract") == CONTRACT and task.get("revision") == CONTRACT_REVISION:
            operation = task.get("operation")
            owner = operation_owner.get(operation)
            if owner is not None and task_id != owner:
                errors.append(
                    f"application operation {operation!r} must use stable task id {owner!r}, found {task_id!r}"
                )

    controls: list[ControlDecl] = []
    interface_task_by_app: dict[str, dict[str, Any]] = {}
    for record in raw_tasks:
        if not isinstance(record, dict):
            continue
        app_task_id = record.get("application_task")
        if not _nonempty_string(app_task_id):
            errors.append(f"interface task {record.get('id')!r} needs application_task")
            continue
        if app_task_id in interface_task_by_app:
            errors.append(f"ambiguous interface intent tasks for application task {app_task_id!r}")
            continue
        interface_task_by_app[app_task_id] = record
    controls_by_target: dict[str, list[dict[str, Any]]] = {}
    for record in raw_controls:
        if not isinstance(record, dict):
            continue
        target = record.get("target")
        if isinstance(target, str):
            controls_by_target.setdefault(target, []).append(record)

    for task_id in required_task_ids:
        task = app_tasks.get(task_id)
        if not isinstance(task, dict):
            continue
        is_transport = task_id in TRANSPORT_EXPECTATIONS
        expectation: dict[str, Any] = (
            TRANSPORT_EXPECTATIONS[task_id] if is_transport else CATALOG_EXPECTATIONS[task_id]
        )
        if task.get("contract") != CONTRACT:
            errors.append(f"task {task_id!r} contract mismatch: expected {CONTRACT!r}, found {task.get('contract')!r}")
        if task.get("revision") != CONTRACT_REVISION:
            errors.append(
                f"task {task_id!r} revision mismatch: expected {CONTRACT_REVISION!r}, found {task.get('revision')!r}"
            )
        if task.get("operation") != expectation["operation"]:
            errors.append(
                f"task {task_id!r} operation mismatch: expected {expectation['operation']!r}, "
                f"found {task.get('operation')!r}"
            )
        permissions = task.get("permissions")
        expected_permission = PLAYBACK_PERMISSION if is_transport else CATALOG_PERMISSION
        if not isinstance(permissions, list) or not permissions or not all(_nonempty_string(p) for p in permissions):
            errors.append(f"task {task_id!r} permissions must be a non-empty array of strings")
            permissions = []
        if is_transport and permissions != [expected_permission]:
            errors.append(
                f"task {task_id!r} permissions mismatch: expected {[expected_permission]!r}, found {permissions!r}"
            )
        confirmation = task.get("confirmation")
        if type(confirmation) is not bool:
            errors.append(f"task {task_id!r} confirmation must be a boolean")
            confirmation = False
        if is_transport and confirmation != expectation["confirmation"]:
            errors.append(
                f"task {task_id!r} confirmation mismatch: expected {expectation['confirmation']!r}, "
                f"found {confirmation!r}"
            )
        updates = task.get("updates")
        if is_transport:
            if updates != PLAYBACK_SLOT:
                errors.append(f"task {task_id!r} updates mismatch: expected {PLAYBACK_SLOT!r}, found {updates!r}")
        else:
            expected_updates = expectation["updates"]
            if updates != expected_updates:
                errors.append(
                    f"task {task_id!r} updates mismatch: expected {expected_updates!r}, found {updates!r}"
                )

        intent_task = interface_task_by_app.get(task_id)
        if intent_task is None:
            errors.append(f"interface intent task missing for application task {task_id!r}")
        else:
            phase_value = intent_task.get("phase")
            if is_transport:
                if phase_value != "playback":
                    errors.append(
                        f"interface task {intent_task.get('id')!r} phase mismatch: expected 'playback', "
                        f"found {phase_value!r}"
                    )
            elif not _nonempty_string(phase_value):
                errors.append(f"interface task {intent_task.get('id')!r} phase must be a nonempty string")
            if intent_task.get("mode") != "normal":
                errors.append(f"interface task {intent_task.get('id')!r} mode mismatch: expected 'normal'")
            if is_transport and intent_task.get("role") != expectation["role"]:
                errors.append(
                    f"interface task {intent_task.get('id')!r} role mismatch: expected {expectation['role']!r}, "
                    f"found {intent_task.get('role')!r}"
                )
            if not is_transport and not _nonempty_string(intent_task.get("role")):
                errors.append(f"interface task {intent_task.get('id')!r} role must be a nonempty string")

        matches = controls_by_target.get(task_id, [])
        if not matches:
            errors.append(f"interface control missing for application task {task_id!r}")
            continue
        if len(matches) > 1:
            errors.append(
                f"ambiguous interface controls for application task {task_id!r}: "
                f"{[m.get('id') for m in matches]!r}"
            )
            continue
        control = matches[0]
        control_id = control.get("id")
        activation = control.get("activation")
        cadence = control.get("cadence")
        if is_transport:
            if activation != expectation["activation"]:
                errors.append(
                    f"control {control_id!r} activation mismatch: expected {expectation['activation']!r}, "
                    f"found {activation!r}"
                )
        elif not _nonempty_string(activation):
            errors.append(f"control {control_id!r} activation must be a nonempty string")
        if cadence != CADENCE:
            errors.append(f"control {control_id!r} cadence mismatch: expected {CADENCE!r}, found {cadence!r}")
        arguments = _parse_arguments(control.get("arguments"), f"control {control_id!r}", errors)
        if is_transport:
            actual_args = {a.name: a.type for a in arguments}
            if actual_args != expectation["arguments"]:
                errors.append(
                    f"control {control_id!r} arguments mismatch: expected {expectation['arguments']!r}, "
                    f"found {actual_args!r}"
                )
            for argument in arguments:
                if argument.name == "position_ms":
                    if argument.unit != "ms" or argument.minimum != 0 or argument.precision != 1:
                        errors.append(
                            f"control {control_id!r} position_ms must declare unit 'ms', minimum 0, precision 1"
                        )
        feedback = _parse_feedback(control.get("feedback"), f"control {control_id!r}", errors)
        if is_transport:
            expected_feedback = {
                "source": PLAYBACK_OWNER_SOURCE,
                "kind": "confirmed",
                "deadline_ms": 5000,
                "clock": "monotonic",
            }
            actual_feedback = feedback.to_dict()
            if actual_feedback != expected_feedback:
                errors.append(
                    f"control {control_id!r} feedback mismatch: expected {expected_feedback!r}, "
                    f"found {actual_feedback!r}"
                )
        if intent_task is None:
            continue
        presentation = PRESENTATION[task_id]
        controls.append(
            ControlDecl(
                task_id=task_id,
                operation=str(task.get("operation", "")),
                interface_task_id=str(intent_task.get("id", "")),
                control_id=str(control_id or ""),
                contract=str(task.get("contract", "")),
                contract_revision=str(task.get("revision", "")),
                permissions=tuple(permissions),
                confirmation=bool(confirmation),
                updates=updates if isinstance(updates, str) else None,
                phase=str(intent_task.get("phase", "")),
                mode=str(intent_task.get("mode", "")),
                role=str(intent_task.get("role", "")),
                activation=str(activation or ""),
                cadence=str(cadence or ""),
                arguments=arguments,
                feedback=feedback,
                is_transport=is_transport,
                reducer_bound=bool(expectation.get("reducer_bound", False)),
                label=presentation["label"],
                description=presentation["description"],
                shortcut=presentation["shortcut"],
                tk_binding=presentation["tk_binding"],
            )
        )

    if errors:
        raise DeclarationError(
            "media desktop declaration validation failed:\n - " + "\n - ".join(errors)
        )

    content: dict[str, ContentDecl] = {}
    for record in raw_content:
        if not isinstance(record, dict):
            continue
        entity = record.get("entity") if isinstance(record.get("entity"), dict) else {}
        attention = record.get("attention") if isinstance(record.get("attention"), dict) else {}
        visibility = record.get("visibility") if isinstance(record.get("visibility"), list) else []
        content[str(record.get("id"))] = ContentDecl(
            id=str(record.get("id", "")),
            entity_type=str(entity.get("type", "")),
            entity_scope=str(entity.get("scope", "")),
            entity_id=str(entity.get("id", "")),
            role=str(record.get("role", "")),
            value_knowledge=str(record.get("value_knowledge", "")),
            visibility=tuple(str(v) for v in visibility),
            urgency=attention.get("urgency") if isinstance(attention.get("urgency"), str) else None,
        )
    if "content.playback-status" not in content:
        raise DeclarationError("interface intent is missing declared content.playback-status")

    source_hash = hashlib.sha256(
        (application_text + "\n" + intent_text).encode("utf-8")
    ).hexdigest()
    ordered_controls = tuple(controls)
    return Declarations(
        application_id=str(app_id),
        application_revision=str(app_revision),
        interface_document_id=str(document_id),
        interface_revision=str(intent_revision),
        predicate_vocabulary=str(vocabulary),
        profile_revision=str(intent.get("profile_revision", "")),
        source_hash=source_hash,
        source_paths=source_paths,
        controls=ordered_controls,
        content=content,
    )


def load_declarations(spec_dir: str | Path | None = None) -> Declarations:
    """Read and validate declarations from ``spec_dir``."""
    directory = Path(spec_dir) if spec_dir is not None else default_spec_dir()
    application_path = directory / "media-application-ir.json"
    interface_path = directory / "media-interface-intent.json"
    application_text, _ = _load_json(application_path, "application IR")
    interface_text, _ = _load_json(interface_path, "interface intent")
    return compile_declarations(
        application_text,
        interface_text,
        source_paths=(str(application_path), str(interface_path)),
    )
