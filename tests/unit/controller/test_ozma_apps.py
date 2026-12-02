# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""Unit and integration tests for Ozma Apps (composable widget + fabric interfaces)."""

from __future__ import annotations

import sys
from pathlib import Path
from typing import Any

from fastapi import FastAPI
from fastapi.testclient import TestClient

_CONTROLLER_DIR = str(Path(__file__).resolve().parents[3] / "controller")
if _CONTROLLER_DIR not in sys.path:
    sys.path.insert(0, _CONTROLLER_DIR)

from connect import OzmaConnect  # noqa: E402
from ozma_apps import OzmaAppRegistry, build_ozma_apps_router  # noqa: E402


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
