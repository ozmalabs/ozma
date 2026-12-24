#!/usr/bin/env python3
# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""Validate the shared media Application IR and InterfaceIntent fixtures.

The local schema copies are byte-for-byte snapshots from SDK main
(ozma-sdk). When an SDK checkout is reachable, its digests and revision are
checked against the pinned snapshot; otherwise validation still runs offline
against the checked-in copies.
"""
from __future__ import annotations

import hashlib
import json
import os
import subprocess
import sys
from pathlib import Path

from jsonschema import Draft202012Validator, ValidationError
from referencing import Registry, Resource

ROOT = Path(__file__).resolve().parents[1]
SPEC = ROOT / "spec"
SCHEMAS = SPEC / "schemas"

APP_FIXTURE = SPEC / "media-application-ir.json"
INTENT_FIXTURE = SPEC / "media-interface-intent.json"
VOCAB_FIXTURE = SPEC / "media-predicate-vocabulary.json"

APP_SCHEMA = "application-draft-1.schema.json"
INTENT_SCHEMA = "interface-intent-draft-1.schema.json"
PREDICATE_SCHEMA = "interface-predicate-v1.schema.json"

# Pinned SDK main snapshot (ozma-sdk ac4f7cd).
PINNED_SDK_SCHEMAS = {
    APP_SCHEMA: "9ba9863732e9dbac3eb610251425da44763473249d80417992fae6a47cda33a4",
    INTENT_SCHEMA: "fe002dbf9c4422eed9541f9123bcf3738dca47e2364264107853f1e40b78342f",
    PREDICATE_SCHEMA: "c9f7ae931c40d8f8cb412bc6715c21028239e3ab3e53701ecc7ef3ee829060d4",
}

REQUIRED_APP_TASKS = {
    "media.library",
    "media.browse",
    "media.search",
    "media.details",
    "media.track.select",
    "media.resume",
    "media.play",
    "media.seek",
    "media.pause",
    "media.stop",
}

# Pinned SDK I2 candidate group checker implements only these relations.
SDK_IMPLEMENTED_GROUP_RELATIONS = {"same-surface", "writer-exclusivity"}

REQUIRED_RULE_STRENGTHS = {
    "rule.catalog-owner-feedback": "must",
    "rule.playback-single-writer": "must",
    "rule.stop-reachable-with-status": "must",
    "rule.track-selection-feedback": "must",
    "rule.transport-single-surface-preference": "should",
}


def vocabulary_value_matches(kind: str, value) -> bool:
    if kind in {"string", "stable identifier", "ordered event identifiers"}:
        return isinstance(value, str)
    if kind == "string[]":
        return isinstance(value, list) and all(isinstance(item, str) for item in value)
    if kind == "nonnegative integer":
        return isinstance(value, int) and not isinstance(value, bool) and value >= 0
    if kind == "positive integer":
        return isinstance(value, int) and not isinstance(value, bool) and value > 0
    raise ValueError(f"unsupported vocabulary argument kind: {kind}")


def strict_object(pairs):
    result = {}
    for key, value in pairs:
        if key in result:
            raise ValueError(f"duplicate JSON key: {key}")
        result[key] = value
    return result


def strict_load(path: Path):
    return json.loads(path.read_text(encoding="utf-8"), object_pairs_hook=strict_object)


def sha256(path: Path) -> str:
    return hashlib.sha256(path.read_bytes()).hexdigest()


def build_validators():
    registry = Registry()
    documents = {}
    for name in (APP_SCHEMA, INTENT_SCHEMA, PREDICATE_SCHEMA):
        document = strict_load(SCHEMAS / name)
        Draft202012Validator.check_schema(document)
        documents[name] = document
        registry = registry.with_resource(document["$id"], Resource.from_contents(document))
    validators = {
        name: Draft202012Validator(document, registry=registry)
        for name, document in documents.items()
    }
    return validators


def check_intent_semantics(application, intent, vocabulary):
    if application["app_id"] != intent["application"]["id"]:
        raise ValueError("application id mismatch")
    if application["revision"] != intent["application"]["revision"]:
        raise ValueError("application revision mismatch (stale intent)")

    vocabulary_ids = {item["id"]: item for item in vocabulary["predicates"]}
    if intent["predicate_vocabulary"] != vocabulary["schema"]:
        raise ValueError("predicate vocabulary identifier mismatch")

    collections = {
        name: [record["id"] for record in intent[name]]
        for name in ("content", "controls", "tasks", "groups", "rules")
    }
    for name, ids in collections.items():
        if len(ids) != len(set(ids)):
            raise ValueError(f"duplicate record id in {name}")
    known = {value for ids in collections.values() for value in ids}
    sdk_rule_subjects = {
        record["id"]
        for collection in ("content", "controls", "tasks")
        for record in intent[collection]
    }
    app_tasks = set(application["tasks"])

    def check_expression(expression):
        if "name" in expression:
            name = expression["name"]
            if name not in vocabulary_ids:
                raise ValueError(f"unknown predicate: {name}")
            subject = expression["subject"]
            if subject not in known:
                raise ValueError(f"dangling predicate subject: {subject}")
            expected_arguments = vocabulary_ids[name]["arguments"]
            actual = expression["arguments"]
            if set(actual) != set(expected_arguments):
                raise ValueError(
                    f"predicate {name} arguments {sorted(actual)} != {sorted(expected_arguments)}"
                )
            for arg_name, arg_kind in expected_arguments.items():
                if not vocabulary_value_matches(arg_kind, actual[arg_name]):
                    raise ValueError(
                        f"predicate {name} argument {arg_name!r} must match vocabulary type {arg_kind!r}"
                    )
            return
        keys = [key for key in ("all", "any") if key in expression]
        if len(keys) != 1:
            raise ValueError("expression must be exactly one of all/any")
        children = expression[keys[0]]
        if not children:
            raise ValueError("expression all/any must be nonempty")
        for child in children:
            check_expression(child)

    for group in intent["groups"]:
        members = group["members"]
        if len(members) != len(set(members)):
            raise ValueError(f"duplicate group member in {group['id']}")
        for member in members:
            if member not in known:
                raise ValueError(f"dangling group member: {member}")
        relations = group.get("relations", [])
        for relation in relations:
            if relation not in SDK_IMPLEMENTED_GROUP_RELATIONS:
                raise ValueError(
                    f"unsupported group relation {relation!r} in {group['id']} for SDK I2"
                )

    required_groups = {
        "group.catalog-navigation": {"same-surface"},
        "group.track-selection": {"same-surface"},
        "group.transport": {"same-surface", "writer-exclusivity"},
    }
    groups_by_id = {group["id"]: group for group in intent["groups"]}
    for group_id, required_relations in required_groups.items():
        group = groups_by_id.get(group_id)
        if group is None:
            raise ValueError(f"required group missing: {group_id}")
        missing = required_relations - set(group.get("relations", []))
        if missing:
            raise ValueError(f"group {group_id} missing mandatory relations: {sorted(missing)}")
    if "content.playback-status" not in groups_by_id["group.transport"]["members"]:
        raise ValueError("group.transport must include content.playback-status")
    expected_transport_controls = {
        "control.resume", "control.play", "control.seek", "control.pause", "control.stop",
    }
    if not expected_transport_controls <= set(groups_by_id["group.transport"]["members"]):
        raise ValueError("group.transport must include all transport controls")

    compatibility = intent.get("extensions", {}).get("org.ozma.media/i2-compatibility", {})
    retained = compatibility.get("retained-unsupported-relations", {}).get("group.catalog-navigation", {})
    if retained.get("relation") != "affinity" or retained.get("replacement_expression") != "same-surface":
        raise ValueError(
            "extensions must document retained affinity relation and same-surface alternative expression"
        )

    for control in intent["controls"]:
        target = control["target"]
        if isinstance(target, str) and target not in known and target not in app_tasks:
            raise ValueError(f"dangling control target: {target}")

    for task in intent["tasks"]:
        if task["application_task"] not in app_tasks:
            raise ValueError(f"unknown application task: {task['application_task']}")
    intent_app_tasks = {task["application_task"] for task in intent["tasks"]}
    if intent_app_tasks != app_tasks:
        raise ValueError(
            f"intent tasks {sorted(intent_app_tasks)} do not match application {sorted(app_tasks)}"
        )

    rule_ids = set()
    for rule in intent["rules"]:
        if rule["strength"] not in ("must", "should", "may"):
            raise ValueError(f"unknown rule strength: {rule['strength']}")
        condition = rule.get("condition")
        if condition is not None and condition.get("operator") not in ("equals", "not-equals"):
            raise ValueError(f"unknown condition operator: {condition.get('operator')}")
        for subject in rule["subjects"]:
            if subject not in known:
                raise ValueError(f"dangling rule subject: {subject}")
            if subject not in sdk_rule_subjects:
                raise ValueError(
                    f"rule subject {subject!r} must be content, control or task for SDK I2"
                )
        check_expression(rule["expression"])
        rule_ids.add(rule["id"])
    for rule_id, strength in REQUIRED_RULE_STRENGTHS.items():
        if rule_id not in rule_ids:
            raise ValueError(f"required rule missing: {rule_id}")
        stored = next(rule for rule in intent["rules"] if rule["id"] == rule_id)
        if stored["strength"] != strength:
            raise ValueError(f"rule {rule_id} strength must remain {strength!r}")

    stop_rule = next(rule for rule in intent["rules"] if rule["id"] == "rule.stop-reachable-with-status")
    stop_terms = {item["name"]: item for item in stop_rule["expression"].get("all", [])}
    if stop_terms.get("reachable", {}).get("arguments", {}).get("actions") != 0:
        raise ValueError("stop rule must require zero-step reachability")
    modalities = stop_terms.get("perceptible-together", {}).get("arguments", {}).get("modalities")
    if set(modalities or []) != {"visual", "audible"}:
        raise ValueError("stop rule must preserve visual and audible perceptibility semantics")

    controls_by_target = {control["target"] for control in intent["controls"]}
    if not app_tasks <= controls_by_target:
        raise ValueError(f"tasks without controls: {sorted(app_tasks - controls_by_target)}")

    # Guard against the playback confirmation shortcut: media state must only
    # be claimed by observations, and the ordered reducer is the shared core.
    playback_slot = application["state"]["playback"]
    if playback_slot["owner"] != "service":
        raise ValueError("playback state must be service-owned")
    for task_id in ("media.resume", "media.play", "media.seek", "media.pause", "media.stop"):
        if application["tasks"][task_id]["contract"] != "media":
            raise ValueError(f"{task_id} must call the media contract")


def expect_failure(label, callback, error_types):
    try:
        callback()
    except error_types as error:
        message = getattr(error, "message", str(error)).splitlines()[0]
        print(f"negative ok: {label}: {type(error).__name__}: {message}")
        return
    raise AssertionError(f"negative case unexpectedly passed: {label}")


def check_sdk_main_snapshot():
    candidates = []
    if os.environ.get("OZMA_SDK_ROOT"):
        candidates.append(Path(os.environ["OZMA_SDK_ROOT"]))
    candidates += [
        Path("/applications/data/projects/ozma-sdk"),
        ROOT.parents[2] / "ozma-sdk" if len(ROOT.parents) > 2 else ROOT,
    ]
    for sdk in candidates:
        schema_dir = sdk / "spec/schemas/display"
        if not (schema_dir / APP_SCHEMA).is_file():
            continue
        for name in (APP_SCHEMA, INTENT_SCHEMA, PREDICATE_SCHEMA):
            sdk_path = schema_dir / name
            local_path = SCHEMAS / name
            if sdk_path.read_bytes() != local_path.read_bytes():
                raise AssertionError(
                    f"local schema {name} differs from SDK main at {sdk_path}"
                )
            if sha256(local_path) != PINNED_SDK_SCHEMAS[name]:
                raise AssertionError(f"local schema {name} digest changed unexpectedly")
        revision = "unknown"
        try:
            revision = subprocess.run(
                ["git", "-C", str(sdk), "rev-parse", "--short", "HEAD"],
                check=True,
                capture_output=True,
                text=True,
            ).stdout.strip()
        except (OSError, subprocess.CalledProcessError):
            pass
        print(f"sdk main schema snapshot matched: {sdk} (revision {revision})")
        return
    print("sdk main checkout not reachable; validated against pinned local schema snapshots")


def main():
    validators = build_validators()
    application = strict_load(APP_FIXTURE)
    intent = strict_load(INTENT_FIXTURE)
    vocabulary = strict_load(VOCAB_FIXTURE)

    validators[APP_SCHEMA].validate(application)
    validators[PREDICATE_SCHEMA].validate(vocabulary)
    validators[INTENT_SCHEMA].validate(intent)
    print("schema ok: application-draft-1, interface-intent-draft-1, interface-predicate-v1")

    check_intent_semantics(application, intent, vocabulary)
    assert set(application["tasks"]) == REQUIRED_APP_TASKS
    print(
        "semantics ok: "
        f"{len(application['tasks'])} tasks, "
        f"{len(intent['content'])} content, "
        f"{len(intent['controls'])} controls, "
        f"{len(intent['tasks'])} intent tasks, "
        f"{len(intent['groups'])} groups, "
        f"{len(intent['rules'])} rules"
    )

    # Schema negatives.
    bad_app = json.loads(json.dumps(application))
    bad_app["tasks"]["media.play"]["confirmation"] = "false"
    expect_failure(
        "non-boolean confirmation",
        lambda: validators[APP_SCHEMA].validate(bad_app),
        ValidationError,
    )
    bad_app = json.loads(json.dumps(application))
    bad_app["state"]["playback"]["owner"] = "remote"
    expect_failure(
        "unknown state owner",
        lambda: validators[APP_SCHEMA].validate(bad_app),
        ValidationError,
    )
    bad_intent = json.loads(json.dumps(intent))
    del bad_intent["profile_revision"]
    expect_failure(
        "missing profile revision",
        lambda: validators[INTENT_SCHEMA].validate(bad_intent),
        ValidationError,
    )
    bad_intent = json.loads(json.dumps(intent))
    bad_intent["application"]["revision"] = "stale-r0"
    validators[INTENT_SCHEMA].validate(bad_intent)  # schema alone cannot see stale revision
    expect_failure(
        "stale application revision",
        lambda: check_intent_semantics(application, bad_intent, vocabulary),
        ValueError,
    )

    # Reference and vocabulary negatives.
    duplicate = json.loads(json.dumps(intent))
    duplicate["controls"].append(dict(duplicate["controls"][0]))
    expect_failure(
        "duplicate control id",
        lambda: check_intent_semantics(application, duplicate, vocabulary),
        ValueError,
    )
    dangling = json.loads(json.dumps(intent))
    dangling["groups"][0]["members"].append("content.missing")
    expect_failure(
        "dangling group member",
        lambda: check_intent_semantics(application, dangling, vocabulary),
        ValueError,
    )
    dangling = json.loads(json.dumps(intent))
    dangling["rules"][0]["subjects"] = ["control.missing"]
    expect_failure(
        "dangling rule subject",
        lambda: check_intent_semantics(application, dangling, vocabulary),
        ValueError,
    )
    unknown = json.loads(json.dumps(intent))
    unknown["rules"][0]["expression"]["all"][0]["name"] = "not-registered"
    expect_failure(
        "unknown predicate",
        lambda: check_intent_semantics(application, unknown, vocabulary),
        ValueError,
    )
    wrong_args = json.loads(json.dumps(intent))
    wrong_args["rules"][2]["expression"]["all"][0]["arguments"] = {"steps": 0}
    expect_failure(
        "predicate argument mismatch",
        lambda: check_intent_semantics(application, wrong_args, vocabulary),
        ValueError,
    )
    wrong_type = json.loads(json.dumps(intent))
    wrong_type["rules"][2]["expression"]["all"][1]["arguments"]["modalities"] = "visual,audible"
    expect_failure(
        "predicate argument type mismatch",
        lambda: check_intent_semantics(application, wrong_type, vocabulary),
        ValueError,
    )
    unsupported_relation = json.loads(json.dumps(intent))
    unsupported_relation["groups"][0]["relations"].append("affinity")
    expect_failure(
        "unsupported group relation",
        lambda: check_intent_semantics(application, unsupported_relation, vocabulary),
        ValueError,
    )
    group_subject = json.loads(json.dumps(intent))
    group_subject["rules"][4]["subjects"] = ["group.transport"]
    expect_failure(
        "non-content/control/task rule subject",
        lambda: check_intent_semantics(application, group_subject, vocabulary),
        ValueError,
    )
    stripped_rule = json.loads(json.dumps(intent))
    stripped_rule["rules"] = [
        rule for rule in stripped_rule["rules"] if rule["id"] != "rule.stop-reachable-with-status"
    ]
    expect_failure(
        "mandatory rule stripping",
        lambda: check_intent_semantics(application, stripped_rule, vocabulary),
        ValueError,
    )
    missing_task = json.loads(json.dumps(intent))
    missing_task["tasks"] = missing_task["tasks"][:-1]
    expect_failure(
        "intent task set differs from application",
        lambda: check_intent_semantics(application, missing_task, vocabulary),
        ValueError,
    )
    bad_task = json.loads(json.dumps(intent))
    bad_task["tasks"][0]["application_task"] = "media.unknown"
    expect_failure(
        "unknown application task reference",
        lambda: check_intent_semantics(application, bad_task, vocabulary),
        ValueError,
    )
    try:
        json.loads(
            '{"schema": "org.ozma.application/1", "schema": "dup"}',
            object_pairs_hook=strict_object,
        )
        raise AssertionError("duplicate JSON key accepted")
    except ValueError as error:
        print(f"negative ok: duplicate JSON key: {error}")

    check_sdk_main_snapshot()
    print("media intent fixtures: ok")
    return 0


if __name__ == "__main__":
    sys.exit(main())
