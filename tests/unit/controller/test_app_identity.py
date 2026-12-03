# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""C3 identity through the controller's existing Remote Display IR routes."""

import json
from pathlib import Path

import pytest
from fastapi import FastAPI
from fastapi.testclient import TestClient

from controller.app_identity import AppInstanceRef
from controller.native_ui_sets import apply_ir_patch
from controller.ozma_apps import OzmaAppRegistry, build_ozma_apps_router


FRAME = "/api/v1/apps/reference-app/remote-display-ir"
PLACEMENT = f"{FRAME}/windows/placement"
BINDINGS = f"{FRAME}/bindings"
C1_FIXTURE = Path(__file__).resolve().parents[2] / "fixtures/core-plan/c1.json"


def _client(registry):
    app = FastAPI()
    app.include_router(build_ozma_apps_router(registry))
    return TestClient(app)


def _window(frame):
    return next(node for node in frame["graph"]["nodes"] if node["kind"] == "window")


def _selector(binding):
    instance = binding["window"]["instance"]
    return {
        "host_scope": instance["host"]["scope"],
        "host_resource_id": instance["host"]["resource_id"],
        "instance_id": instance["instance_id"],
        "binding_id": binding["binding_id"],
    }


def _publish(registry, binding, offset):
    instance = AppInstanceRef.model_validate(binding["window"]["instance"])
    registry.publish_runtime_snapshot(instance, [{"id": "scroll", "value": offset}])
    return instance


@pytest.fixture
def app_display(tmp_path):
    state_path = tmp_path / "apps.json"
    registry = OzmaAppRegistry(state_path=state_path)
    client = _client(registry)
    assert client.post("/api/v1/apps", json={
        "app_id": "reference-app",
        "widgets_ir": {"nodes": [{"id": "scroll", "value": 0}]},
    }).status_code == 201
    return registry, client, state_path


def test_runtime_host_and_binding_isolation(app_display):
    registry, client, state_path = app_display
    a, b, mirror = json.loads(C1_FIXTURE.read_text())["bindings"]
    other_host = json.loads(json.dumps(a))
    other_host["window"]["instance"]["host"]["resource_id"] = "other-host"
    for binding, offset in ((a, 20), (b, 90), (other_host, 120)):
        _publish(registry, binding, offset)
    for binding in (a, b, mirror, other_host):
        response = client.put(BINDINGS, json=binding)
        assert response.status_code == 200, response.text
        assert response.json() == binding

    saved = state_path.read_bytes()
    bounds = {"x": 60, "y": 5, "width": 40, "height": 40}
    placed = client.post(PLACEMENT, params=_selector(a), json=bounds).json()["frame"]
    assert _window(placed)["bounds"] == bounds
    assert _window(placed)["presentation_binding"] == a

    _publish(registry, a, 25)
    delta = client.get(FRAME, params={**_selector(a), "base_seq": placed["frame_seq"]}).json()
    assert delta["frame_type"] == "delta"
    assert apply_ir_patch(placed["nodes"], delta["patch"]) == [{"id": "scroll", "value": 25}]
    assert _window(delta)["bounds"] == bounds

    for binding, offset in ((b, 90), (other_host, 120), (mirror, 25)):
        frame = client.get(FRAME, params={**_selector(binding), "base_seq": delta["frame_seq"]}).json()
        assert frame["frame_type"] == "keyframe"
        assert frame["nodes"] == [{"id": "scroll", "value": offset}]
        window = _window(frame)
        assert "bounds" not in window
        assert window["presentation_binding"] == binding
        assert (window["id"] == _window(placed)["id"]) == (binding == mirror)
    assert state_path.read_bytes() == saved


def test_rebind_and_reconnect_keep_window_identity(app_display):
    registry, client, _ = app_display
    a, _, rebound = json.loads(C1_FIXTURE.read_text())["bindings"]
    assert client.put(BINDINGS, json=a).status_code == 404
    assert client.get(FRAME, params={"instance_id": "instance:1"}).status_code == 400
    instance = _publish(registry, a, 20)
    assert client.put(BINDINGS, json=a).status_code == 200
    first = client.get(FRAME, params=_selector(a)).json()
    assert _window(first)["window"] == a["window"]
    assert _window(first)["display_id"] == a["display_id"]
    assert client.put(BINDINGS, json={**rebound, "binding_id": a["binding_id"]}).status_code == 409
    assert client.post(PLACEMENT, params=_selector(a), json={"display_id": rebound["display_id"]}).status_code == 409

    assert client.put(BINDINGS, json=rebound).status_code == 200
    assert client.delete(BINDINGS, params=_selector(a)).status_code == 204
    assert client.put(BINDINGS, json=a).status_code == 409
    assert client.get(FRAME, params=_selector(a)).status_code == 404
    bounds = {"x": 2, "y": 3, "width": 20, "height": 10}
    assert client.post(PLACEMENT, params=_selector(rebound), json=bounds).status_code == 200
    _publish(registry, a, 30)
    with _client(registry) as reconnected:
        assert reconnected.put(BINDINGS, json=rebound).status_code == 200
        frame = reconnected.get(FRAME, params={**_selector(rebound), "base_seq": first["frame_seq"]}).json()
        assert frame["frame_type"] == "keyframe"
        assert frame["nodes"] == [{"id": "scroll", "value": 30}]
        assert _window(frame)["window"] == _window(first)["window"]
        assert _window(frame)["id"] == _window(first)["id"]
        assert _window(frame)["display_id"] == rebound["display_id"]
        assert _window(frame)["bounds"] == bounds
        assert reconnected.post(f"{FRAME}/action", params=_selector(rebound), json={
            "node_id": "scroll", "action_id": "click",
        }).status_code == 501
    registry.retire_runtime(instance)
    assert client.get(FRAME, params=_selector(rebound)).status_code == 404


def test_legacy_saved_default_placement_remains_separate(app_display):
    _, _, state_path = app_display
    saved = json.loads(state_path.read_text())
    # Pre-C3 format, including saved desktop-global geometry, has no runtime IDs.
    bounds = {"x": -10, "y": 2, "width": 20, "height": 10}
    saved["window_targets"] = {"reference-app": {"main": "legacy:left"}}
    saved["window_placements"] = {"reference-app": {"main": {"bounds": bounds}}}
    state_path.write_text(json.dumps(saved))
    registry = OzmaAppRegistry(state_path=state_path)
    client = _client(registry)
    frame = client.get(FRAME).json()
    legacy_window = _window(frame)
    assert legacy_window["id"] == "window:reference-app:main"
    assert legacy_window["parent_id"] == "app:reference-app"
    assert legacy_window["display_id"] == "legacy:left"
    assert legacy_window["bounds"] == bounds
    assert "window" not in legacy_window
    assert "presentation_binding" not in legacy_window

    a, _, _ = json.loads(C1_FIXTURE.read_text())["bindings"]
    _publish(registry, a, 20)
    assert client.put(BINDINGS, json=a).status_code == 200
    runtime_window = _window(client.get(FRAME, params=_selector(a)).json())
    assert runtime_window["display_id"] == a["display_id"]
    assert "bounds" not in runtime_window

    moved = client.post(PLACEMENT, json={"display_id": "legacy:right"}).json()["frame"]
    assert _window(moved)["display_id"] == "legacy:right"
    after_restart = _client(OzmaAppRegistry(state_path=state_path))
    assert _window(after_restart.get(FRAME).json()) == _window(moved)
    assert after_restart.get(FRAME, params=_selector(a)).status_code == 404


def test_explicit_definition_windows_and_removed_bindings(app_display):
    registry, client, state_path = app_display
    binding, _, _ = json.loads(C1_FIXTURE.read_text())["bindings"]
    binding["window"]["window_id"] = "details"
    _publish(registry, binding, 10)
    assert client.put(BINDINGS, json=binding).status_code == 404
    definition = {"nodes": [], "windows": [{"id": "details", "title": "Details"}]}
    app_path = "/api/v1/apps/reference-app"
    assert client.put(app_path, json={"widgets_ir": definition}).status_code == 200
    assert client.post(PLACEMENT, json={"window_id": "details", "display_id": "saved"}).status_code == 200
    legacy = _window(_client(OzmaAppRegistry(state_path=state_path)).get(FRAME).json())
    assert (legacy["id"], legacy["title"], legacy["display_id"]) == (
        "window:reference-app:details", "Details", "saved",
    )

    assert client.put(BINDINGS, json=binding).status_code == 200
    assert _window(client.get(FRAME, params=_selector(binding)).json())["window"] == binding["window"]
    assert client.put(app_path, json={"widgets_ir": {"nodes": []}}).status_code == 200
    assert client.get(FRAME, params=_selector(binding)).status_code == 404
    assert client.put(app_path, json={"widgets_ir": definition}).status_code == 200
    assert client.put(BINDINGS, json=binding).status_code == 409
