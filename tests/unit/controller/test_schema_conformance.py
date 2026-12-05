# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""Schema conformance: SDK JSON Schemas vs examples and controller producers."""

from __future__ import annotations

import json
import sys
from pathlib import Path

import jsonschema
import pytest

_REPO_ROOT = Path(__file__).resolve().parents[3]
_CONTROLLER_DIR = str(_REPO_ROOT / "controller")
if _CONTROLLER_DIR not in sys.path:
    sys.path.insert(0, _CONTROLLER_DIR)

from mobile_enrollment import MobileEnrollmentManager
from ozma_apps import OzmaAppRegistry
from storage_index import StorageIndexManager

_SCHEMA_ROOT = _REPO_ROOT / "sdk" / "spec" / "schemas"
_DEVICE_SCHEMA = _SCHEMA_ROOT / "device" / "ir-v1.schema.json"
_PARTIAL_IMPORT_SCHEMA = _SCHEMA_ROOT / "device" / "partial-import-v1.schema.json"
_SCENE_SCHEMA = _SCHEMA_ROOT / "display" / "physical-scene-v1.schema.json"
_REMOTE_UI_SCHEMA = _SCHEMA_ROOT / "display" / "remote-ui-ir-v2.schema.json"
_REMOTE_UI_FIXTURE = _REPO_ROOT / "tests" / "fixtures" / "display_ir" / "remote_ui_ir_v2.json"


def _load(path: Path) -> dict:
    return json.loads(path.read_text(encoding="utf-8"))


def _validator(path: Path) -> jsonschema.Draft202012Validator:
    schema = _load(path)
    jsonschema.Draft202012Validator.check_schema(schema)
    return jsonschema.Draft202012Validator(schema)


def _assert_valid(validator: jsonschema.Draft202012Validator, document: object, label: str) -> None:
    errors = sorted(validator.iter_errors(document), key=lambda error: list(error.path))
    assert not errors, f"{label}: " + "; ".join(error.message for error in errors[:5])


@pytest.mark.parametrize(
    "example",
    sorted((_REPO_ROOT / "examples" / "device").glob("*.device.json")),
    ids=lambda path: path.name,
)
def test_device_examples_validate(example: Path) -> None:
    _assert_valid(_validator(_DEVICE_SCHEMA), _load(example), example.name)


def test_partial_import_source_formats_match_importers() -> None:
    schema = _load(_PARTIAL_IMPORT_SCHEMA)
    allowed = set(
        schema["properties"]["source"]["properties"]["format"]["enum"]
    )
    assert {
        "CMSIS-SVD", "DBC", "DTS", "ddsl", "ddsl-json", "osd",
        "ozma-behaviour-trace",
    } <= allowed


@pytest.mark.parametrize(
    "fixture",
    sorted((_REPO_ROOT / "tests" / "fixtures").rglob("*partial-import*.json")),
    ids=lambda path: path.name,
)
def test_partial_import_fixtures_validate(fixture: Path) -> None:
    _assert_valid(_validator(_PARTIAL_IMPORT_SCHEMA), _load(fixture), fixture.name)


def test_reference_app_scenes_validate(tmp_path: Path) -> None:
    registry = OzmaAppRegistry(state_path=tmp_path / "apps.json")
    validator = _validator(_SCENE_SCHEMA)
    for app_id in ("disk-analyzer", "audio-mixer", "system-dashboard", "video-doorbell", "mesh-sync"):
        scene = registry.get_app(app_id).widgets_ir
        assert scene["schema"] == "org.ozma.physical-scene/1"
        _assert_valid(validator, scene, f"ozma_apps:{app_id}")


def test_mobile_enrollment_scenes_validate() -> None:
    manager = MobileEnrollmentManager()
    validator = _validator(_SCENE_SCHEMA)
    _assert_valid(validator, manager.build_fleet_display_ir(), "mobile_enrollment:fleet")
    _assert_valid(
        validator,
        manager.build_node_display_ir("workstation-42"),
        "mobile_enrollment:node",
    )


def test_storage_index_scene_validates(tmp_path: Path) -> None:
    manager = StorageIndexManager(state_path=tmp_path / "index.json")
    scene = manager.build_storage_display_ir()
    assert scene["viewport"] == {"x": 0, "y": 0, "width": 1080, "height": 1920}
    _assert_valid(_validator(_SCENE_SCHEMA), scene, "storage_index")


def test_remote_ui_ir_fixture_and_primitives_validate() -> None:
    schema = _load(_REMOTE_UI_SCHEMA)
    validator = jsonschema.Draft202012Validator(schema)
    _assert_valid(validator, _load(_REMOTE_UI_FIXTURE), "remote-ui-ir:node")

    action = {
        "frame_seq": 42,
        "app_id": "org.ozma.telemetry",
        "node_id": "btn-mute",
        "action_id": "toggle_mute",
        "params": {"muted": True},
    }
    _assert_valid(validator, action, "remote-ui-ir:action")

    patch_schema = {"$ref": "#/$defs/IrPatchOp", "$defs": schema["$defs"]}
    patch = {
        "op": "replace",
        "id": "root",
        "node": {"id": "root", "kind": "container"},
    }
    _assert_valid(
        jsonschema.Draft202012Validator(patch_schema),
        patch,
        "remote-ui-ir:patch",
    )
