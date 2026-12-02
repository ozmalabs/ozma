# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""Native UI Set compilers, standard/per-app hinting, and Remote Display IR frames.

Allows full Ozma applications (not just small widgets) to be displayed using
each platform's native UI toolkit/set with:
  * Standard hinting per native set (`STANDARD_SET_HINTS`) so every app works
    properly out of the box on each toolkit.
  * Optional per-app multi-set hinting (`set_hints`) so an app can customize
    behavior across multiple native sets simultaneously.
  * Transmissible Remote Display UI IR (`compile_remote_display_ir_frame`) so an
    app's UI IR can be sent directly over Ozma's remote display transport and
    composited/rendered on any remote display client.
"""

from __future__ import annotations

import json
import time
from typing import Any

NATIVE_UI_SETS = frozenset(
    {
        "web-html",
        "compose",
        "winui-adaptive",
        "swiftui-widgetkit",
        "kde-kirigami",
        "gnome-libadwaita",
        "remote-display-ir",
    }
)

STANDARD_SET_HINTS: dict[str, dict[str, Any]] = {
    "web-html": {
        "layout": "responsive-grid",
        "theme": "ozma-system",
        "navigation": "top-tabs",
        "density": "comfortable",
    },
    "compose": {
        "theme": "Material3",
        "scaffold": "TopAppBar+NavigationBar",
        "touch_target_dp": 48,
        "window_size_class": "adaptive",
    },
    "winui-adaptive": {
        "framework": "WinUI3",
        "navigation": "NavigationView",
        "backdrop": "Mica",
        "card_version": "1.5",
    },
    "swiftui-widgetkit": {
        "framework": "SwiftUI",
        "navigation": "NavigationSplitView",
        "material": "regularMaterial",
        "toolbar_placement": "automatic",
    },
    "kde-kirigami": {
        "framework": "Kirigami",
        "root_component": "Kirigami.ApplicationWindow",
        "navigation": "pageStack+globalDrawer",
        "units": "Kirigami.Units",
    },
    "gnome-libadwaita": {
        "framework": "Libadwaita",
        "root_component": "AdwApplicationWindow",
        "header": "AdwHeaderBar",
        "navigation": "AdwNavigationSplitView",
    },
    "remote-display-ir": {
        "transport": "display-ir-stream",
        "overlay_mode": "standalone",
        "delta_frames": True,
        "fallback_raster": "png",
        "z_index": 0,
    },
}


def resolve_set_hints(app_dict: dict[str, Any], native_set: str) -> dict[str, Any]:
    """Merge standard hints for ``native_set`` with optional per-app ``set_hints``."""
    if native_set not in NATIVE_UI_SETS:
        raise ValueError(f"unsupported native UI set: {native_set}")
    merged = dict(STANDARD_SET_HINTS[native_set])
    app_hints = (app_dict.get("set_hints") or {}).get(native_set)
    if isinstance(app_hints, dict):
        merged.update(app_hints)
    return merged


def _flatten_nodes(ir_scene: dict[str, Any]) -> list[dict[str, Any]]:
    out: list[dict[str, Any]] = []

    def _walk(node: dict[str, Any]) -> None:
        out.append(node)
        for child in node.get("children", []) or []:
            if isinstance(child, dict):
                _walk(child)

    for top in ir_scene.get("nodes", []) or []:
        if isinstance(top, dict):
            _walk(top)
    return out


def compile_remote_display_ir_frame(
    app_dict: dict[str, Any],
    *,
    frame_seq: int = 1,
    overlay_mode: str | None = None,
) -> dict[str, Any]:
    """Package an Ozma App's UI IR as a transmissible Remote Display IR frame."""
    hints = resolve_set_hints(app_dict, "remote-display-ir")
    if overlay_mode is not None:
        hints["overlay_mode"] = overlay_mode
    widgets_ir = app_dict.get("widgets_ir", {})
    return {
        "schema": "org.ozma.remote-display-ir/1",
        "frame_seq": frame_seq,
        "transmitted_at": time.time(),
        "app_id": app_dict["app_id"],
        "app_name": app_dict["name"],
        "category": app_dict["category"],
        "interactive": bool(app_dict.get("interactive", True)),
        "hints": hints,
        "viewport": widgets_ir.get("viewport", {"x": 0, "y": 0, "width": 1080, "height": 1920}),
        "nodes": widgets_ir.get("nodes", []),
        "fabric_bindings": app_dict.get("fabric_bindings", []),
    }


def compile_app_for_native_set(app_dict: dict[str, Any], native_set: str) -> dict[str, Any]:
    """Compile a full Ozma App into a native UI set representation with hints."""
    hints = resolve_set_hints(app_dict, native_set)
    flat = _flatten_nodes(app_dict.get("widgets_ir", {}))

    if native_set == "remote-display-ir":
        return compile_remote_display_ir_frame(app_dict)

    if native_set == "kde-kirigami":
        root_comp = str(hints.get("root_component", "Kirigami.ApplicationWindow"))
        lines = [
            "import QtQuick",
            "import QtQuick.Layouts",
            "import org.kde.kirigami as Kirigami",
            "import QtQuick.Controls as QQC2",
            "",
            f"{root_comp} {{",
            f'    title: {json.dumps(app_dict["name"])}',
            "    pageStack.initialPage: Kirigami.ScrollablePage {",
            f'        title: {json.dumps(app_dict["name"])}',
            "        ColumnLayout {",
        ]
        for node in flat:
            role = str(node.get("role") or "")
            label = str(node.get("label") or node.get("id") or "")
            if role in ("text", "metric", "card") and label and label != app_dict["name"]:
                text = f"{label}: {node['value']}" if node.get("value") is not None else label
                lines.append(f"            QQC2.Label {{ text: {json.dumps(text)} }}")
            elif role == "button" and app_dict.get("interactive", True):
                lines.append(f"            QQC2.Button {{ text: {json.dumps(label)} }}")
        lines.extend(["        }", "    }", "}"])
        return {
            "schema": "org.ozma.native-app.kde-kirigami/1",
            "native_set": native_set,
            "hints": hints,
            "main_qml": "\n".join(lines) + "\n",
            "fabric_bindings": app_dict.get("fabric_bindings", []),
        }

    if native_set == "gnome-libadwaita":
        controls = [
            {
                "widget": "AdwActionRow" if n.get("role") in ("text", "metric", "card") else "GtkButton",
                "id": str(n.get("id") or ""),
                "title": str(n.get("label") or n.get("id") or ""),
                "subtitle": str(n.get("value") or ""),
                "action_id": str(n.get("action_id") or "") if app_dict.get("interactive", True) else "",
            }
            for n in flat
            if n.get("role") in ("text", "metric", "card", "button")
        ]
        return {
            "schema": "org.ozma.native-app.gnome-libadwaita/1",
            "native_set": native_set,
            "hints": hints,
            "title": app_dict["name"],
            "controls": controls,
            "fabric_bindings": app_dict.get("fabric_bindings", []),
        }

    if native_set == "winui-adaptive":
        return {
            "schema": "org.ozma.native-app.winui/1",
            "native_set": native_set,
            "hints": hints,
            "title": app_dict["name"],
            "elements": [
                {
                    "type": "Button" if n.get("role") == "button" else "TextBlock",
                    "id": str(n.get("id") or ""),
                    "text": str(n.get("label") or ""),
                    "value": n.get("value"),
                    "enabled": bool(app_dict.get("interactive", True)) if n.get("role") == "button" else True,
                }
                for n in flat
                if n.get("role") in ("text", "metric", "card", "button")
            ],
            "fabric_bindings": app_dict.get("fabric_bindings", []),
        }

    if native_set == "swiftui-widgetkit":
        return {
            "schema": "org.ozma.native-app.swiftui/1",
            "native_set": native_set,
            "hints": hints,
            "navigationTitle": app_dict["name"],
            "views": [
                {
                    "type": "Button" if n.get("role") == "button" else "LabeledContent",
                    "id": str(n.get("id") or ""),
                    "label": str(n.get("label") or ""),
                    "value": str(n.get("value") or ""),
                }
                for n in flat
                if n.get("role") in ("text", "metric", "card", "button")
                and (n.get("role") != "button" or app_dict.get("interactive", True))
            ],
            "fabric_bindings": app_dict.get("fabric_bindings", []),
        }

    # web-html or compose
    return {
        "schema": f"org.ozma.native-app.{native_set}/1",
        "native_set": native_set,
        "hints": hints,
        "title": app_dict["name"],
        "interactive": bool(app_dict.get("interactive", True)),
        "display_ir": app_dict.get("widgets_ir", {}),
        "fabric_bindings": app_dict.get("fabric_bindings", []),
    }
