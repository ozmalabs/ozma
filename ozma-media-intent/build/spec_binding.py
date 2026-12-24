#!/usr/bin/env python3
# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""Compile Application IR + InterfaceIntent transport tasks into Rust bindings.

Uses only the Python standard library. Missing, ambiguous, malformed or
mismatched declarations fail closed and stop the Cargo build.
"""
from __future__ import annotations

import argparse
import json
import sys
from pathlib import Path

APPLICATION_SCHEMA = "org.ozma.application/1"
INTERFACE_SCHEMA = "org.ozma.interface-intent/1"
PROFILE_REVISION = "draft-1"
CONTRACT, CONTRACT_REVISION = "media", "1"
PERMISSION = "media.playback.write"
UPDATES_SLOT, INTENT_PHASE, INTENT_MODE = "playback", "playback", "normal"
FEEDBACK = {
    "source": "media-playback-owner",
    "kind": "confirmed",
    "deadline_ms": 5000,
    "clock": "monotonic",
}

# operation, request op, stable task id, confirmation, activation, role, arguments
EXPECTED = [
    ("play", 3, "media.play", True, "discrete", "primary", {"offer_id": "string", "position_ms": "integer"}),
    ("pause", 4, "media.pause", False, "discrete", "primary", {}),
    ("seek", 5, "media.seek", False, "absolute", "supporting", {"position_ms": "integer"}),
    ("stop", 6, "media.stop", False, "discrete", "primary", {}),
]
CADENCE = "one-shot"


class BindingError(ValueError):
    pass


def _j(value) -> str:
    return json.dumps(value, sort_keys=True)


def _object_no_duplicates(pairs):
    result = {}
    for key, value in pairs:
        if key in result:
            raise ValueError(f"duplicate JSON key: {key!r}")
        result[key] = value
    return result


def _load_json(text: str, label: str):
    try:
        return json.loads(text, object_pairs_hook=_object_no_duplicates)
    except (json.JSONDecodeError, ValueError) as exc:
        raise BindingError(f"invalid {label} JSON: {exc}") from exc


def _check(errors: list[str], actual, expected, label: str) -> None:
    if actual != expected:
        errors.append(f"{label} mismatch: expected {_j(expected)}, found {_j(actual)}")


def _required_string(obj: dict, field: str, context: str, errors: list[str]) -> str:
    value = obj.get(field)
    if isinstance(value, str) and value:
        return value
    errors.append(f"{context}: {field} must be a nonempty string")
    return ""


def _unique_ids(records: list, collection: str, errors: list[str]) -> None:
    seen = set()
    for index, record in enumerate(records):
        record_id = record.get("id") if isinstance(record, dict) else None
        if not isinstance(record_id, str) or not record_id:
            errors.append(f"interface intent {collection}: record {index} needs a nonempty string id")
        elif record_id in seen:
            errors.append(f"interface intent {collection}: duplicate id {_j(record_id)}")
        else:
            seen.add(record_id)


def _matches(records: list, key: str, value: str) -> list[dict]:
    return [r for r in records if isinstance(r, dict) and r.get(key) == value]


def compile_spec(application_text: str, intent_text: str) -> dict:
    app = _load_json(application_text, "application")
    intent = _load_json(intent_text, "interface intent")
    if not isinstance(app, dict) or not isinstance(intent, dict):
        raise BindingError("application and interface intent roots must be JSON objects")
    errors: list[str] = []

    _check(errors, app.get("schema"), APPLICATION_SCHEMA, "application schema")
    app_id = _required_string(app, "app_id", "application", errors)
    app_revision = _required_string(app, "revision", "application", errors)
    state = app.get("state") if isinstance(app.get("state"), dict) else {}
    playback = state.get("playback") if isinstance(state.get("playback"), dict) else {}
    _check(errors, playback.get("owner"), "service", f"application state.{UPDATES_SLOT} owner")
    tasks = app.get("tasks") if isinstance(app.get("tasks"), dict) else {}
    if not isinstance(app.get("tasks"), dict):
        errors.append("application must declare a tasks object")

    _check(errors, intent.get("schema"), INTERFACE_SCHEMA, "interface intent schema")
    _check(errors, intent.get("profile_revision"), PROFILE_REVISION, "interface intent profile_revision")
    document_id = _required_string(intent, "document_id", "interface intent", errors)
    intent_revision = _required_string(intent, "revision", "interface intent", errors)
    vocabulary = _required_string(intent, "predicate_vocabulary", "interface intent", errors)
    intent_app = intent.get("application") if isinstance(intent.get("application"), dict) else {}
    _check(errors, intent_app.get("id"), app_id, "interface intent application id")
    _check(errors, intent_app.get("revision"), app_revision, "interface intent application revision")
    intent_tasks = intent.get("tasks") if isinstance(intent.get("tasks"), list) else []
    intent_controls = intent.get("controls") if isinstance(intent.get("controls"), list) else []
    if not isinstance(intent.get("tasks"), list):
        errors.append("interface intent must declare a tasks array")
    if not isinstance(intent.get("controls"), list):
        errors.append("interface intent must declare a controls array")
    _unique_ids(intent_tasks, "tasks", errors)
    _unique_ids(intent_controls, "controls", errors)

    bindings = []
    for operation, request_op, stable_id, confirmation, activation, role, arguments in EXPECTED:
        matches = [
            (task_id, task)
            for task_id, task in tasks.items()
            if isinstance(task, dict)
            and (task.get("contract"), task.get("revision"), task.get("operation"))
            == (CONTRACT, CONTRACT_REVISION, operation)
        ]
        if not matches:
            errors.append(
                f"application task missing for contract {_j(CONTRACT)} revision {_j(CONTRACT_REVISION)} "
                f"operation {_j(operation)} (expected stable task {_j(stable_id)})"
            )
            continue
        if len(matches) > 1:
            errors.append(
                f"ambiguous application tasks for operation {_j(operation)}: {_j([task_id for task_id, _ in matches])}"
            )
            continue
        task_id, task = matches[0]
        if task_id != stable_id:
            errors.append(
                f"application operation {_j(operation)} must use stable task id {_j(stable_id)}, found {_j(task_id)}"
            )
        _check(errors, task.get("permissions"), [PERMISSION], f"task {_j(task_id)} permissions")
        actual_confirmation = task.get("confirmation")
        if type(actual_confirmation) is not bool or actual_confirmation != confirmation:
            errors.append(
                f"task {_j(task_id)} confirmation mismatch: expected {_j(confirmation)}, found {_j(actual_confirmation)}"
            )
        _check(errors, task.get("updates"), UPDATES_SLOT, f"task {_j(task_id)} updates")

        intent_matches = _matches(intent_tasks, "application_task", task_id)
        control_matches = _matches(intent_controls, "target", task_id)
        intent_task = control = None
        if not intent_matches:
            errors.append(f"interface intent task missing for application task {_j(task_id)}")
        elif len(intent_matches) > 1:
            errors.append(f"ambiguous interface intent tasks for application task {_j(task_id)}")
        else:
            intent_task = intent_matches[0]
            for field, expected in (("phase", INTENT_PHASE), ("mode", INTENT_MODE), ("role", role)):
                _check(errors, intent_task.get(field), expected, f"interface task {_j(intent_task.get('id'))} {field}")

        if not control_matches:
            errors.append(f"interface control missing for application task {_j(task_id)}")
        elif len(control_matches) > 1:
            ids = [control.get("id") for control in control_matches]
            errors.append(f"ambiguous interface controls for application task {_j(task_id)}: {_j(ids)}")
        else:
            control = control_matches[0]
            control_id = control.get("id")
            for field, expected in (("activation", activation), ("cadence", CADENCE)):
                _check(errors, control.get(field), expected, f"control {_j(control_id)} {field}")

            raw_arguments = control.get("arguments")
            args = {}
            if raw_arguments is None:
                if arguments:
                    errors.append(f"control {_j(control_id)} missing arguments array")
            elif not isinstance(raw_arguments, list):
                errors.append(f"control {_j(control_id)} arguments must be an array")
                args = None
            else:
                for item in raw_arguments:
                    name = item.get("name") if isinstance(item, dict) else None
                    kind = item.get("type") if isinstance(item, dict) else None
                    if not isinstance(name, str) or not isinstance(kind, str):
                        errors.append(f"control {_j(control_id)} argument needs string name and type")
                    elif name in args:
                        errors.append(f"control {_j(control_id)} has duplicate argument {_j(name)}")
                    else:
                        args[name] = kind
            _check(errors, args, arguments, f"control {_j(control_id)} arguments")

            feedback = control.get("feedback")
            if not isinstance(feedback, dict):
                errors.append(f"control {_j(control_id)} missing feedback object")
                feedback = {}
            for field, expected in FEEDBACK.items():
                actual = feedback.get(field)
                valid = type(actual) is int if field == "deadline_ms" else type(actual) is type(expected)
                if not valid or actual != expected:
                    errors.append(
                        f"control {_j(control_id)} feedback {field} mismatch: "
                        f"expected {_j(expected)}, found {_j(actual)}"
                    )

            if intent_task is not None:
                bindings.append(
                    {
                        "task_id": task_id, "contract": CONTRACT, "revision": CONTRACT_REVISION,
                        "operation": operation, "request_op": request_op, "permissions": [PERMISSION],
                        "confirmation": confirmation, "updates": UPDATES_SLOT,
                        "intent_task_id": intent_task.get("id"), "phase": intent_task.get("phase"),
                        "mode": intent_task.get("mode"), "role": intent_task.get("role"),
                        "control_id": control_id, "activation": control.get("activation"),
                        "cadence": control.get("cadence"), "feedback_source": feedback.get("source"),
                        "feedback_kind": feedback.get("kind"), "feedback_deadline_ms": feedback.get("deadline_ms"),
                        "feedback_clock": feedback.get("clock"),
                    }
                )

    if errors:
        raise BindingError("media-intent declaration binding failed:\n - " + "\n - ".join(errors))
    if len(bindings) != len(EXPECTED) or len({b["request_op"] for b in bindings}) != len(bindings):
        raise BindingError("media-intent declaration binding incomplete or duplicated")
    return {
        "application_id": app_id, "application_revision": app_revision,
        "interface_document_id": document_id, "interface_revision": intent_revision,
        "predicate_vocabulary": vocabulary, "bindings": bindings,
    }


def _rust_string(value: str) -> str:
    escaped = value.replace("\\", "\\\\").replace('"', '\\"').replace("\n", "\\n").replace("\r", "\\r").replace("\t", "\\t")
    return f'"{escaped}"'


def generate_rust(spec: dict) -> str:
    lines = [
        "// @generated by build.rs from spec/media-application-ir.json and spec/media-interface-intent.json.",
        "// Do not edit; mutate the declarations and rebuild with validation.",
        f"pub const APPLICATION_ID: &str = {_rust_string(spec['application_id'])};",
        f"pub const APPLICATION_REVISION: &str = {_rust_string(spec['application_revision'])};",
        f"pub const INTERFACE_DOCUMENT_ID: &str = {_rust_string(spec['interface_document_id'])};",
        f"pub const INTERFACE_REVISION: &str = {_rust_string(spec['interface_revision'])};",
        f"pub const PREDICATE_VOCABULARY: &str = {_rust_string(spec['predicate_vocabulary'])};",
        "",
    ]
    for b in spec["bindings"]:
        op = b["operation"].upper()
        lines.append(f"pub const TASK_{op}: &str = {_rust_string(b['task_id'])};")
        lines.append(f"pub const REQUEST_OP_{op}: u32 = {b['request_op']};")
    lines += ["", "pub const TASK_BINDINGS: &[TaskBinding] = &["]
    for b in spec["bindings"]:
        lines.append("    TaskBinding {")
        for field in ("task_id", "contract", "revision", "operation"):
            lines.append(f"        {field}: {_rust_string(b[field])},")
        lines.append(f"        request_op: {b['request_op']},")
        lines.append("        permissions: &[" + ", ".join(_rust_string(v) for v in b["permissions"]) + "],")
        lines.append(f"        confirmation: {str(b['confirmation']).lower()},")
        for field in ("updates", "intent_task_id", "phase", "mode", "role", "control_id", "activation", "cadence",
                      "feedback_source", "feedback_kind"):
            lines.append(f"        {field}: {_rust_string(b[field])},")
        lines.append(f"        feedback_deadline_ms: {b['feedback_deadline_ms']},")
        lines.append(f"        feedback_clock: {_rust_string(b['feedback_clock'])},")
        lines.append("    },")
    lines += ["];", "", "pub const DECLARED_REQUEST_OPS: &[u32] = &[" + ", ".join(str(b["request_op"]) for b in spec["bindings"]) + "];"]
    return "\n".join(lines) + "\n"


def main(argv=None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("application", type=Path)
    parser.add_argument("intent", type=Path)
    parser.add_argument("output", type=Path)
    args = parser.parse_args(argv)
    try:
        spec = compile_spec(args.application.read_text(encoding="utf-8"), args.intent.read_text(encoding="utf-8"))
        args.output.write_text(generate_rust(spec), encoding="utf-8")
    except BindingError as exc:
        print(str(exc), file=sys.stderr)
        return 1
    except OSError as exc:
        print(f"media-intent declaration binding: {exc}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
