# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""Unit and integration tests for Ozma Apps (composable widget + fabric interfaces)."""

from __future__ import annotations

import sys
from pathlib import Path
from typing import Any

from fastapi import FastAPI
from fastapi.testclient import TestClient
from pydantic import ValidationError
import pytest

_CONTROLLER_DIR = str(Path(__file__).resolve().parents[3] / "controller")
if _CONTROLLER_DIR not in sys.path:
    sys.path.insert(0, _CONTROLLER_DIR)

from community_widget_runtime import SUPPORTED_SEMANTIC_KINDS  # noqa: E402
from connect import OzmaConnect  # noqa: E402
from display_ir import WIDGET_KINDS  # noqa: E402
from native_ui_sets import (  # noqa: E402
    apply_ir_patch,
    bind_ir_nodes,
    compile_app_for_native_set,
    diff_ir_nodes,
    eval_binding_template,
)
from ozma_apps import (  # noqa: E402
    OzmaAppRegistry,
    WidgetControlAction,
    build_ozma_apps_router,
)


class _FakeConnectAppCatalog:
    def __init__(self) -> None:
        self.published: dict[str, dict[str, Any]] = {}

    async def handle_request(
        self,
        method: str,
        path: str,
        body: dict | None = None,
        token: str | None = None,
        retry_401: bool = True,
    ) -> dict | None:
        del token, retry_401
        if method == "POST" and path == "/apps/publish":
            assert body is not None
            app_data = body["app"]
            cid = f"connect-{app_data['app_id']}"
            self.published[cid] = dict(app_data)
            return {"ok": True, "connect_app_id": cid}
        if method == "GET" and path.startswith("/apps/catalog?"):
            return {
                "ok": True,
                "apps": [
                    {"connect_app_id": cid, **manifest}
                    for cid, manifest in self.published.items()
                ],
            }
        if method == "GET" and path.startswith("/apps/catalog/"):
            cid = path[len("/apps/catalog/") :]
            manifest = self.published.get(cid)
            return {"ok": True, "app": manifest} if manifest else None
        return None


def test_reference_apps_categories_and_delivery_agnostic_render(tmp_path: Path) -> None:
    registry = OzmaAppRegistry(state_path=tmp_path / "apps.json")
    app = FastAPI()
    app.include_router(build_ozma_apps_router(registry))
    client = TestClient(app)

    apps = client.get("/api/v1/apps").json()["apps"]
    ids = {a["app_id"] for a in apps}
    assert {"disk-analyzer", "audio-mixer", "system-dashboard", "video-doorbell", "mesh-sync"} <= ids

    # Non-interactive dashboard is a first-class app in category="dashboard"
    dashboards = client.get("/api/v1/apps", params={"category": "dashboard"}).json()["apps"]
    assert len(dashboards) == 1
    assert dashboards[0]["app_id"] == "system-dashboard"
    assert dashboards[0]["interactive"] is False

    # Same Disk Analyzer app delivers cleanly across web, android, desktop, display-stick
    for delivery in ("web", "android", "desktop", "display-stick"):
        rendered = client.get("/api/v1/apps/disk-analyzer/render", params={"delivery": delivery})
        assert rendered.status_code == 200
        body = rendered.json()
        assert body["delivery"] == delivery
        assert body["display_ir"]["schema"] == "org.ozma.physical-scene/1"
        assert any(
            b["capability"] == "storage.index.treemap" for b in body["fabric_bindings"]
        )

    # Reference apps cannot be deleted
    assert client.delete("/api/v1/apps/disk-analyzer").status_code == 403


def test_user_app_creation_dashboard_validation_and_connect_publish_install(tmp_path: Path) -> None:
    catalog = _FakeConnectAppCatalog()
    connect = OzmaConnect(api_base="https://connect.test")
    connect._authenticated = True
    connect._token = "test-jwt"
    connect._api_request = catalog.handle_request  # type: ignore[method-assign]

    reg_a = OzmaAppRegistry(state_path=tmp_path / "a.json", connect_client=connect)
    app_a = FastAPI()
    app_a.include_router(build_ozma_apps_router(reg_a))
    client_a = TestClient(app_a)

    # Dashboard category rejects interactive=True
    bad_dash = client_a.post(
        "/api/v1/apps",
        json={
            "app_id": "bad-dash",
            "name": "Bad Dash",
            "category": "dashboard",
            "interactive": True,
        },
    )
    assert bad_dash.status_code == 400

    # User creates a custom non-interactive rack wallboard app
    created = client_a.post(
        "/api/v1/apps",
        json={
            "app_id": "homelab-wallboard",
            "name": "Homelab Wallboard",
            "category": "dashboard",
            "delivery_methods": ["web", "display-stick", "framebuffer"],
            "fabric_bindings": [
                {
                    "binding_id": "nodes",
                    "capability": "fleet.nodes",
                    "source_endpoint": "/api/v1/nodes",
                    "refresh_ms": 3000,
                }
            ],
        },
    )
    assert created.status_code == 201
    assert created.json()["interactive"] is False

    # Publish to Ozma Connect
    pub = client_a.post("/api/v1/apps/homelab-wallboard/publish")
    assert pub.status_code == 200
    connect_id = pub.json()["connect_app_id"]
    assert connect_id == "connect-homelab-wallboard"

    # Install on a second controller via Ozma Connect catalog
    reg_b = OzmaAppRegistry(state_path=tmp_path / "b.json", connect_client=connect)
    app_b = FastAPI()
    app_b.include_router(build_ozma_apps_router(reg_b))
    client_b = TestClient(app_b)

    cat_resp = client_b.get("/api/v1/apps/connect/catalog")
    assert cat_resp.status_code == 200
    assert len(cat_resp.json()["apps"]) == 1

    inst_resp = client_b.post(
        "/api/v1/apps/connect/install",
        json={"connect_app_id": connect_id},
    )
    assert inst_resp.status_code == 201
    assert inst_resp.json()["origin"] == "connect"
    assert client_b.get(
        "/api/v1/apps/homelab-wallboard/render", params={"delivery": "framebuffer"}
    ).status_code == 200


def test_compile_and_export_system_widgets_windows_macos_kde_gnome(tmp_path: Path) -> None:
    from system_widgets import detect_desktop_widget_hosts

    assert detect_desktop_widget_hosts(platform_name="win32")[0]["target"] == "windows-widget"
    assert detect_desktop_widget_hosts(platform_name="darwin")[0]["target"] == "macos-widget"
    linux_targets = {h["target"] for h in detect_desktop_widget_hosts(platform_name="linux")}
    assert linux_targets == {"kde-plasmoid", "gnome-widget"}

    registry = OzmaAppRegistry(state_path=tmp_path / "apps.json")
    app = FastAPI()
    app.include_router(build_ozma_apps_router(registry))
    client = TestClient(app)

    hosts_resp = client.get("/api/v1/apps/system-widgets/hosts")
    assert hosts_resp.status_code == 200
    assert isinstance(hosts_resp.json()["hosts"], list)

    # Windows 11 Adaptive Card
    win = client.get("/api/v1/apps/disk-analyzer/render", params={"delivery": "windows-widget"})
    assert win.status_code == 200
    card = win.json()["system_widget"]
    assert card["type"] == "AdaptiveCard"
    assert card["version"] == "1.5"
    assert any(a["type"] == "Action.Submit" for a in card["actions"])

    # Non-interactive dashboard has 0 Windows AdaptiveCard actions
    win_dash = client.get("/api/v1/apps/system-dashboard/render", params={"delivery": "windows-widget"})
    assert win_dash.status_code == 200
    assert win_dash.json()["system_widget"]["actions"] == []

    # macOS WidgetKit
    mac = client.get("/api/v1/apps/audio-mixer/render", params={"delivery": "macos-widget"})
    assert mac.status_code == 200
    wk = mac.json()["system_widget"]
    assert wk["schema"] == "org.ozma.widgetkit/1"
    assert wk["kind"] == "labs.ozma.widget.audio-mixer"

    # KDE Plasma Plasmoid bundle export
    kde_dir = tmp_path / "kde-bundle"
    kde_exp = client.post(
        "/api/v1/apps/disk-analyzer/export-widget",
        json={"target": "kde-plasmoid", "output_dir": str(kde_dir)},
    )
    assert kde_exp.status_code == 200
    assert (kde_dir / "metadata.json").exists()
    assert "PlasmoidItem" in (kde_dir / "contents" / "ui" / "main.qml").read_text(encoding="utf-8")

    # GNOME Shell Extension bundle export
    gnome_dir = tmp_path / "gnome-bundle"
    gnome_exp = client.post(
        "/api/v1/apps/system-dashboard/export-widget",
        json={"target": "gnome-widget", "output_dir": str(gnome_dir)},
    )
    assert gnome_exp.status_code == 200
    assert (gnome_dir / "metadata.json").exists()
    assert "OzmaWidgetExtension" in (gnome_dir / "extension.js").read_text(encoding="utf-8")


def test_full_app_native_sets_standard_and_per_app_hints_and_remote_display_ir(
    tmp_path: Path,
) -> None:
    registry = OzmaAppRegistry(state_path=tmp_path / "apps.json")
    app = FastAPI()
    app.include_router(build_ozma_apps_router(registry))
    client = TestClient(app)

    sets_resp = client.get("/api/v1/apps/native-sets")
    assert sets_resp.status_code == 200
    assert set(sets_resp.json()["native_sets"]) >= {
        "kde-kirigami",
        "gnome-libadwaita",
        "winui-adaptive",
        "swiftui-widgetkit",
        "compose",
        "web-html",
        "remote-display-ir",
    }

    # Create a custom app with optional multi-set hinting across KDE, GNOME, and Remote Display IR
    created = client.post(
        "/api/v1/apps",
        json={
            "app_id": "rack-console",
            "name": "Rack Console",
            "category": "interactive",
            "set_hints": {
                "kde-kirigami": {"navigation": "column-view", "root_component": "Kirigami.ApplicationWindow"},
                "gnome-libadwaita": {"breakpoint_width": 720, "header": "AdwHeaderBar"},
                "remote-display-ir": {"overlay_mode": "hud", "z_index": 12},
            },
            "widgets_ir": {
                "schema": "org.ozma.physical-scene/1",
                "viewport": {"x": 0, "y": 0, "width": 1280, "height": 720},
                "nodes": [
                    {
                        "id": "rack-root",
                        "role": "card",
                        "label": "Rack Console",
                        "children": [
                            {"id": "power-metric", "role": "metric", "label": "Draw", "value": "340 W"},
                            {"id": "reboot-btn", "role": "button", "label": "Reboot", "action_id": "rack-reboot"},
                        ],
                    }
                ],
            },
        },
    )
    assert created.status_code == 201

    # KDE Kirigami merges standard hints + app-specific override
    kde = client.get("/api/v1/apps/rack-console/render", params={"delivery": "kde-kirigami"})
    assert kde.status_code == 200
    kde_ui = kde.json()["native_ui"]
    assert kde_ui["schema"] == "org.ozma.native-app.kde-kirigami/1"
    assert kde_ui["hints"]["navigation"] == "column-view"
    assert kde_ui["hints"]["units"] == "Kirigami.Units"
    assert "Kirigami.ApplicationWindow" in kde_ui["main_qml"]

    # GNOME Libadwaita merges standard hints + app-specific override
    gnome = client.get("/api/v1/apps/rack-console/render", params={"delivery": "gnome-libadwaita"})
    assert gnome.status_code == 200
    gnome_ui = gnome.json()["native_ui"]
    assert gnome_ui["hints"]["framework"] == "Libadwaita"
    assert gnome_ui["hints"]["breakpoint_width"] == 720
    assert any(c["widget"] == "AdwActionRow" for c in gnome_ui["controls"])

    # WinUI + SwiftUI use standard hints cleanly without app-specific overrides
    assert client.get("/api/v1/apps/rack-console/render", params={"delivery": "winui-adaptive"}).json()["native_ui"]["hints"]["framework"] == "WinUI3"
    assert client.get("/api/v1/apps/rack-console/render", params={"delivery": "swiftui-widgetkit"}).json()["native_ui"]["hints"]["framework"] == "SwiftUI"

    # Transmissible Remote Display UI IR frame
    rd_frame = client.get(
        "/api/v1/apps/rack-console/remote-display-ir",
        params={"frame_seq": 42, "overlay_mode": "hud"},
    )
    assert rd_frame.status_code == 200
    frame = rd_frame.json()
    assert frame["schema"] == "org.ozma.remote-display-ir/1"
    assert frame["frame_seq"] == 42
    assert frame["hints"]["overlay_mode"] == "hud"
    assert frame["hints"]["z_index"] == 12
    assert frame["viewport"]["width"] == 1280
    assert len(frame["nodes"]) == 1


def test_remote_display_ir_v2_delta_patch_and_reconstruction(tmp_path: Path) -> None:
    registry = OzmaAppRegistry(state_path=tmp_path / "apps.json")
    app = FastAPI()
    app.include_router(build_ozma_apps_router(registry))
    client = TestClient(app)

    created = client.post(
        "/api/v1/apps",
        json={
            "app_id": "delta-probe",
            "name": "Delta Probe",
            "category": "interactive",
            "widgets_ir": {
                "schema": "org.ozma.physical-scene/1",
                "viewport": {"x": 0, "y": 0, "width": 800, "height": 600},
                "nodes": [
                    {"id": "n-status", "role": "text", "label": "Status", "value": "Idle"},
                    {"id": "n-old", "role": "text", "label": "Old", "value": "1"},
                ],
            },
        },
    )
    assert created.status_code == 201

    # Frame 1: keyframe cached on registry
    kf_resp = client.get("/api/v1/apps/delta-probe/remote-display-ir", params={"frame_seq": 1})
    assert kf_resp.status_code == 200
    kf = kf_resp.json()
    assert kf["frame_type"] == "keyframe"
    base_nodes = kf["nodes"]
    assert len(base_nodes) == 2

    # Update nodes: replace n-status, remove n-old, insert n-new
    updated_nodes = [
        {"id": "n-status", "role": "text", "label": "Status", "value": "Running"},
        {"id": "n-new", "role": "metric", "label": "Throughput", "value": "42 MB/s"},
    ]
    upd_resp = client.put(
        "/api/v1/apps/delta-probe",
        json={
            "widgets_ir": {
                "schema": "org.ozma.physical-scene/1",
                "viewport": {"x": 0, "y": 0, "width": 800, "height": 600},
                "nodes": updated_nodes,
            }
        },
    )
    assert upd_resp.status_code == 200

    # Frame 2 with base_seq=1 emits a real delta patch
    delta_resp = client.get(
        "/api/v1/apps/delta-probe/remote-display-ir",
        params={"frame_seq": 2, "base_seq": 1},
    )
    assert delta_resp.status_code == 200
    delta = delta_resp.json()
    assert delta["frame_type"] == "delta"
    assert delta["base_seq"] == 1
    assert "nodes" not in delta
    ops = {op["op"] for op in delta["patch"]}
    assert ops == {"replace", "remove", "insert"}

    reconstructed = apply_ir_patch(base_nodes, delta["patch"])
    assert reconstructed == updated_nodes
    assert diff_ir_nodes(reconstructed, updated_nodes) == []


def test_data_binding_expressions_and_stream_topics(tmp_path: Path) -> None:
    ctx = {"disk": {"used_bytes": 1536, "free_bytes": 1073741824}, "host": {"name": "nas-01"}}
    assert eval_binding_template("Used: ${disk.used_bytes | formatBytes}", ctx) == "Used: 1.5 KB"
    assert eval_binding_template("Free: ${disk.free_bytes | formatBytes}", ctx) == "Free: 1.0 GB"
    assert eval_binding_template("Host: ${host.name | upper}", ctx) == "Host: NAS-01"

    nodes = [
        {
            "id": "root",
            "role": "card",
            "label": "${host.name | upper}",
            "children": [
                {"id": "used", "role": "metric", "label": "Used", "value": "${disk.used_bytes | formatBytes}"},
            ],
        }
    ]
    bound = bind_ir_nodes(nodes, ctx)
    assert bound[0]["label"] == "NAS-01"
    assert bound[0]["children"][0]["value"] == "1.5 KB"
    # Input nodes were not mutated
    assert nodes[0]["label"] == "${host.name | upper}"

    # Verify FabricBinding.stream_topic on reference apps
    registry = OzmaAppRegistry(state_path=tmp_path / "apps.json")
    for app_id in ("audio-mixer", "video-doorbell", "disk-analyzer"):
        app_def = registry.get_app(app_id)
        assert any(b.stream_topic for b in app_def.fabric_bindings), f"{app_id} missing stream_topic"


def test_remote_display_action_and_capability_negotiation(tmp_path: Path) -> None:
    registry = OzmaAppRegistry(state_path=tmp_path / "apps.json")
    app = FastAPI()
    app.include_router(build_ozma_apps_router(registry))
    client = TestClient(app)

    # Seed frame_seq=1 cache for audio-mixer
    assert client.get("/api/v1/apps/audio-mixer/remote-display-ir", params={"frame_seq": 1}).status_code == 200

    # Interactive action succeeds and returns optimistic_state + next_frame
    act_resp = client.post(
        "/api/v1/apps/audio-mixer/remote-display-ir/action",
        json={
            "frame_seq": 1,
            "node_id": "mixer-mute-btn",
            "action_id": "audio-mute-master",
            "params": {"muted": True},
        },
    )
    assert act_resp.status_code == 200
    act_body = act_resp.json()
    assert act_body["ok"] is True
    assert act_body["app_id"] == "audio-mixer"
    assert act_body["action_id"] == "audio-mute-master"
    assert act_body["optimistic_state"]["node_id"] == "mixer-mute-btn"
    assert act_body["optimistic_state"]["params"] == {"muted": True}
    assert act_body["next_frame"]["frame_seq"] == 2
    assert act_body["next_frame"]["frame_type"] == "delta"

    # Non-interactive dashboard rejects actions with 400
    dash_act = client.post(
        "/api/v1/apps/system-dashboard/remote-display-ir/action",
        json={
            "frame_seq": 1,
            "node_id": "dash-fleet-health",
            "action_id": "noop",
            "params": {},
        },
    )
    assert dash_act.status_code == 400

    # Capability negotiation: input=["none"] adapts interactive app to non-interactive mode
    neg_resp = client.post(
        "/api/v1/apps/audio-mixer/negotiate",
        json={
            "native_set": "winui-adaptive",
            "width": 640,
            "height": 480,
            "dpi": 144,
            "input": ["none"],
            "color_scheme": "light",
        },
    )
    assert neg_resp.status_code == 200
    neg = neg_resp.json()
    assert neg["effective_interactive"] is False
    assert neg["viewport"]["width"] == 640
    assert neg["viewport"]["height"] == 480
    assert neg["hints"]["color_scheme"] == "light"
    assert neg["hints"]["dpi"] == 144
    assert neg["remote_display_ir"]["interactive"] is False
    assert neg["remote_display_ir"]["viewport"]["width"] == 640
    assert neg["native_ui"]["hints"]["color_scheme"] == "light"
    buttons = [e for e in neg["native_ui"]["elements"] if e["type"] == "Button"]
    assert buttons and all(b["enabled"] is False for b in buttons)


@pytest.mark.parametrize(
    "action",
    [
        "audio.route.enable",
        "audio.route.disable",
        "audio.mix_bus.master_gain",
        "audio.mix_bus.mute",
    ],
)
def test_remote_audio_route_and_bus_actions_require_stable_selectors(action: str) -> None:
    descriptor = WidgetControlAction(
        action=action,
        target="windows-node-id",
        selector="stable-route-or-bus-id",
    )
    assert descriptor.action == action
    with pytest.raises(ValidationError):
        WidgetControlAction(action=action, target="windows-node-id")


def test_remote_route_output_action_requires_stable_destination_plumb() -> None:
    descriptor = WidgetControlAction(
        action="audio.route.output",
        target="windows-node-id",
        selector="saved-route-id",
        destination_id="output-plumb-id",
    )
    assert descriptor.destination_id == "output-plumb-id"
    with pytest.raises(ValidationError):
        WidgetControlAction(
            action="audio.route.output",
            target="windows-node-id",
            selector="saved-route-id",
        )
    with pytest.raises(ValidationError):
        WidgetControlAction(
            action="audio.route.gain",
            target="windows-node-id",
            selector="saved-route-id",
            destination_id="output-plumb-id",
        )


def test_remote_route_channel_map_requires_bounded_static_integer_map() -> None:
    descriptor = WidgetControlAction(
        action="audio.route.channel_map",
        target="windows-node-id",
        selector="saved-route-id",
        channel_map=[1, 0],
    )
    assert descriptor.channel_map == [1, 0]
    for invalid_map in ([], [True, 0], [-1, 0], [8], [0] * 9):
        with pytest.raises(ValidationError):
            WidgetControlAction(
                action="audio.route.channel_map",
                target="windows-node-id",
                selector="saved-route-id",
                channel_map=invalid_map,
            )
    with pytest.raises(ValidationError):
        WidgetControlAction(
            action="audio.route.channel_map",
            target="windows-node-id",
            selector="saved-route-id",
        )
    with pytest.raises(ValidationError):
        WidgetControlAction(
            action="audio.route.gain",
            target="windows-node-id",
            selector="saved-route-id",
            channel_map=[1, 0],
        )


def test_remote_mix_bus_mute_requires_boolean_descriptor_value() -> None:
    descriptor = WidgetControlAction(
        action="audio.mix_bus.mute",
        target="windows-node-id",
        selector="monitor-bus",
        muted=True,
    )
    assert descriptor.muted is True
    with pytest.raises(ValidationError):
        WidgetControlAction(
            action="audio.mix_bus.mute",
            target="windows-node-id",
            selector="monitor-bus",
            muted="true",
        )


def test_a11y_and_shortcut_propagation_across_native_sets() -> None:
    app_dict = {
        "app_id": "a11y-app",
        "name": "A11y App",
        "category": "interactive",
        "interactive": True,
        "fabric_bindings": [],
        "widgets_ir": {
            "viewport": {"x": 0, "y": 0, "width": 1080, "height": 1920},
            "nodes": [
                {
                    "id": "save-btn",
                    "role": "button",
                    "label": "Save",
                    "action_id": "save",
                    "a11y_role": "button",
                    "a11y_label": "Save configuration",
                    "shortcut": "Ctrl+S",
                }
            ],
        },
    }

    kde = compile_app_for_native_set(app_dict, "kde-kirigami")
    assert "Save configuration" in kde["main_qml"]
    assert "Ctrl+S" in kde["main_qml"]
    assert '"button"' in kde["main_qml"]

    gnome = compile_app_for_native_set(app_dict, "gnome-libadwaita")
    assert gnome["controls"][0]["a11y_role"] == "button"
    assert gnome["controls"][0]["a11y_label"] == "Save configuration"
    assert gnome["controls"][0]["shortcut"] == "Ctrl+S"

    winui = compile_app_for_native_set(app_dict, "winui-adaptive")
    assert winui["elements"][0]["a11y_role"] == "button"
    assert winui["elements"][0]["a11y_label"] == "Save configuration"
    assert winui["elements"][0]["shortcut"] == "Ctrl+S"

    swiftui = compile_app_for_native_set(app_dict, "swiftui-widgetkit")
    assert swiftui["views"][0]["a11y_role"] == "button"
    assert swiftui["views"][0]["a11y_label"] == "Save configuration"
    assert swiftui["views"][0]["shortcut"] == "Ctrl+S"


def test_extended_widget_representations_and_reference_apps(tmp_path: Path) -> None:
    expected_kinds = {
        "sankey",
        "treemap",
        "radial_treemap",
        "sunburst",
        "donut",
        "pie",
        "heatmap",
        "radar",
        "area",
        "scatter",
        "topology",
        "waterfall",
        "candlestick",
    }
    assert expected_kinds <= WIDGET_KINDS
    assert expected_kinds <= SUPPORTED_SEMANTIC_KINDS

    registry = OzmaAppRegistry(state_path=tmp_path / "apps.json")

    disk_analyzer = registry.get_app("disk-analyzer")
    disk_roles = {
        child.get("widget_role") or child.get("role")
        for node in disk_analyzer.widgets_ir.get("nodes", [])
        for child in node.get("children", [])
    }
    assert {"treemap", "radial_treemap"} <= disk_roles

    audio_mixer = registry.get_app("audio-mixer")
    audio_roles = {
        child.get("widget_role") or child.get("role")
        for node in audio_mixer.widgets_ir.get("nodes", [])
        for child in node.get("children", [])
    }
    assert "sankey" in audio_roles


def test_remote_media_widget_dispatches_transport_and_seek_with_session_context(
    tmp_path: Path,
) -> None:
    class _Controls:
        def __init__(self) -> None:
            self.actions: list[tuple[str, str, Any, dict[str, Any]]] = []

        async def _execute_action(
            self, action: str, target: str, value: Any, **kwargs: Any
        ) -> dict[str, Any]:
            self.actions.append((action, target, value, kwargs))
            return {"ok": True, "outcome": "accepted", "result": {"accepted": True}}

    controls = _Controls()
    registry = OzmaAppRegistry(state_path=tmp_path / "apps.json")
    registry.create_app(
        app_id="media-control-test",
        name="Media control test",
        widgets_ir={
            "nodes": [
                {
                    "id": "transport-play",
                    "role": "button",
                    "label": "Play",
                    "action_id": "transport-play-action",
                    "control_action": {
                        "action": "media.play",
                        "target": "node-a",
                        "session": "app:player.example",
                    },
                },
                {
                    "id": "transport-seek",
                    "role": "slider",
                    "label": "Seek",
                    "action_id": "transport-seek-action",
                    "control_action": {
                        "action": "media.seek",
                        "target": "node-a",
                        "session": "app:player.example",
                    },
                },
                {
                    "id": "route-output",
                    "role": "button",
                    "label": "Use Studio Output",
                    "action_id": "route-output-action",
                    "control_action": {
                        "action": "audio.route.output",
                        "target": "node-a",
                        "selector": "saved-route-id",
                        "destination_id": "studio-output-plumb",
                    },
                },
                {
                    "id": "route-channel-map",
                    "role": "button",
                    "label": "Map stereo channels",
                    "action_id": "route-channel-map-action",
                    "control_action": {
                        "action": "audio.route.channel_map",
                        "target": "node-a",
                        "selector": "saved-route-id",
                        "channel_map": [1, 0],
                    },
                },
            ]
        },
    )
    app = FastAPI()
    app.include_router(build_ozma_apps_router(registry, controls=controls))
    client = TestClient(app)
    assert client.get(
        "/api/v1/apps/media-control-test/remote-display-ir", params={"frame_seq": 1}
    ).status_code == 200

    play = client.post(
        "/api/v1/apps/media-control-test/remote-display-ir/action",
        json={
            "frame_seq": 1,
            "node_id": "transport-play",
            "action_id": "transport-play-action",
        },
    )
    assert play.status_code == 200
    assert play.json()["control_result"] == {"accepted": True, "outcome": "accepted"}

    seek = client.post(
        "/api/v1/apps/media-control-test/remote-display-ir/action",
        json={
            "frame_seq": 2,
            "node_id": "transport-seek",
            "action_id": "transport-seek-action",
            "value": 0.75,
        },
    )
    assert seek.status_code == 200
    output = client.post(
        "/api/v1/apps/media-control-test/remote-display-ir/action",
        json={
            "frame_seq": 3,
            "node_id": "route-output",
            "action_id": "route-output-action",
        },
    )
    assert output.status_code == 200
    channel_map = client.post(
        "/api/v1/apps/media-control-test/remote-display-ir/action",
        json={
            "frame_seq": 4,
            "node_id": "route-channel-map",
            "action_id": "route-channel-map-action",
        },
    )
    assert channel_map.status_code == 200
    dynamic_channel_map = client.post(
        "/api/v1/apps/media-control-test/remote-display-ir/action",
        json={
            "frame_seq": 5,
            "node_id": "route-channel-map",
            "action_id": "route-channel-map-action",
            "value": [0, 1],
        },
    )
    assert dynamic_channel_map.status_code == 422
    assert controls.actions == [
        ("media.play", "node-a", "app:player.example", {"session": "app:player.example"}),
        ("media.seek", "node-a", 0.75, {"session": "app:player.example"}),
        (
            "audio.route.output",
            "node-a",
            None,
            {"selector": "saved-route-id", "destination_id": "studio-output-plumb"},
        ),
        (
            "audio.route.channel_map",
            "node-a",
            None,
            {"selector": "saved-route-id", "channel_map": [1, 0]},
        ),
    ]


def test_remote_media_widget_rejects_missing_session_and_invalid_seek(tmp_path: Path) -> None:
    class _Controls:
        async def _execute_action(self, *args: Any, **kwargs: Any) -> dict[str, Any]:
            raise AssertionError("invalid media widget action must not dispatch")

    registry = OzmaAppRegistry(state_path=tmp_path / "apps.json")
    registry.create_app(
        app_id="media-control-invalid-test",
        name="Invalid media control test",
        widgets_ir={
            "nodes": [
                {
                    "id": "play-without-session",
                    "role": "button",
                    "action_id": "play-without-session-action",
                    "control_action": {"action": "media.play", "target": "node-a"},
                },
                {
                    "id": "seek",
                    "role": "slider",
                    "action_id": "seek-action",
                    "control_action": {
                        "action": "media.seek",
                        "target": "node-a",
                        "session": "app:player.example",
                    },
                },
            ]
        },
    )
    app = FastAPI()
    app.include_router(build_ozma_apps_router(registry, controls=_Controls()))
    client = TestClient(app)
    assert client.get(
        "/api/v1/apps/media-control-invalid-test/remote-display-ir",
        params={"frame_seq": 1},
    ).status_code == 200

    missing_session = client.post(
        "/api/v1/apps/media-control-invalid-test/remote-display-ir/action",
        json={
            "frame_seq": 1,
            "node_id": "play-without-session",
            "action_id": "play-without-session-action",
        },
    )
    assert missing_session.status_code == 422
    assert missing_session.json()["detail"]["code"] == "ozma_app.media_session_required"

    invalid_seek = client.post(
        "/api/v1/apps/media-control-invalid-test/remote-display-ir/action",
        json={"frame_seq": 1, "node_id": "seek", "action_id": "seek-action", "value": 1.5},
    )
    assert invalid_seek.status_code == 422
    assert invalid_seek.json()["detail"]["code"] == "ozma_app.invalid_media_seek_value"
