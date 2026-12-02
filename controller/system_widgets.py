# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""Native OS system-widget compilers for Ozma Apps.

Compiles any Ozma App (`widgets_ir` + `fabric_bindings`) into native desktop
widget payloads/bundles across all four major desktop widget ecosystems:
  * Windows 11 Widgets Board -> Adaptive Cards v1.5 JSON (`IWidgetProvider`)
  * macOS WidgetKit          -> Timeline entry + SwiftUI view descriptor JSON
  * KDE Plasma               -> Plasmoid (`metadata.json` + `main.qml`)
  * GNOME Shell              -> GJS extension (`metadata.json` + `extension.js`)
"""

from __future__ import annotations

import json
import os
import shutil
import sys
from pathlib import Path
from typing import Any, Callable

SYSTEM_WIDGET_TARGETS = frozenset(
    {"windows-widget", "macos-widget", "kde-plasmoid", "gnome-widget"}
)


def _flatten_ir_nodes(ir_scene: dict[str, Any]) -> list[dict[str, Any]]:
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


def detect_desktop_widget_hosts(
    *,
    platform_name: str | None = None,
    which_fn: Callable[[str], str | None] = shutil.which,
) -> list[dict[str, Any]]:
    """Detect available native OS widget hosts on the current machine."""
    plat = platform_name or sys.platform
    hosts: list[dict[str, Any]] = []

    if plat.startswith("win"):
        hosts.append(
            {
                "target": "windows-widget",
                "platform": "windows",
                "host": "Windows 11 Widgets Board (Adaptive Cards)",
                "available": True,
                "tooling": which_fn("powershell") or which_fn("pwsh") or "win32",
            }
        )
    elif plat == "darwin":
        hosts.append(
            {
                "target": "macos-widget",
                "platform": "macos",
                "host": "macOS WidgetKit / Notification Center",
                "available": True,
                "tooling": which_fn("osascript") or "WidgetKit",
            }
        )
    else:
        kde_tool = which_fn("kpackagetool6") or which_fn("plasmapkg2")
        gnome_tool = which_fn("gnome-extensions") or which_fn("gnome-shell")
        desktop = os.environ.get("XDG_CURRENT_DESKTOP", "").lower()
        hosts.append(
            {
                "target": "kde-plasmoid",
                "platform": "linux",
                "host": "KDE Plasma Plasmoid (QML)",
                "available": bool(kde_tool or "kde" in desktop),
                "tooling": kde_tool or "",
            }
        )
        hosts.append(
            {
                "target": "gnome-widget",
                "platform": "linux",
                "host": "GNOME Shell Extension (GJS)",
                "available": bool(gnome_tool or "gnome" in desktop),
                "tooling": gnome_tool or "",
            }
        )
    return hosts


def compile_windows_adaptive_card(app_dict: dict[str, Any]) -> dict[str, Any]:
    """Compile an Ozma App into a Windows 11 Adaptive Cards v1.5 JSON payload."""
    flat = _flatten_ir_nodes(app_dict.get("widgets_ir", {}))
    body: list[dict[str, Any]] = [
        {
            "type": "TextBlock",
            "text": app_dict["name"],
            "weight": "Bolder",
            "size": "Medium",
        }
    ]
    facts: list[dict[str, str]] = []
    actions: list[dict[str, Any]] = []

    for node in flat:
        role = str(node.get("role") or "")
        label = str(node.get("label") or node.get("id") or "")
        value = node.get("value")
        if role in ("text", "metric") and value is not None:
            facts.append({"title": label, "value": str(value)})
        elif role == "card" and label and label != app_dict["name"]:
            body.append({"type": "TextBlock", "text": label, "wrap": True})
        elif role == "button" and app_dict.get("interactive", True):
            actions.append(
                {
                    "type": "Action.Submit",
                    "title": label or str(node.get("action_id") or "Run"),
                    "data": {
                        "app_id": app_dict["app_id"],
                        "action_id": str(node.get("action_id") or node.get("id") or ""),
                    },
                }
            )

    if facts:
        body.append({"type": "FactSet", "facts": facts})

    return {
        "$schema": "http://adaptivecards.io/schemas/adaptive-card.json",
        "type": "AdaptiveCard",
        "version": "1.5",
        "ozma_app_id": app_dict["app_id"],
        "ozma_category": app_dict["category"],
        "body": body,
        "actions": actions,
    }


def compile_macos_widgetkit(app_dict: dict[str, Any]) -> dict[str, Any]:
    """Compile an Ozma App into a macOS WidgetKit timeline/SwiftUI descriptor."""
    flat = _flatten_ir_nodes(app_dict.get("widgets_ir", {}))
    rows: list[dict[str, Any]] = []
    intents: list[dict[str, Any]] = []
    for node in flat:
        role = str(node.get("role") or "")
        label = str(node.get("label") or node.get("id") or "")
        if role in ("text", "metric", "card") and label:
            rows.append(
                {
                    "id": str(node.get("id") or label),
                    "kind": "metric" if role == "metric" else "label",
                    "title": label,
                    "value": str(node.get("value") or ""),
                }
            )
        elif role == "button" and app_dict.get("interactive", True):
            intents.append(
                {
                    "intent": "OzmaFabricActionIntent",
                    "title": label,
                    "action_id": str(node.get("action_id") or ""),
                }
            )
    refresh_ms = min(
        [int(b.get("refresh_ms", 5000)) for b in app_dict.get("fabric_bindings", [])] or [5000]
    )
    return {
        "schema": "org.ozma.widgetkit/1",
        "kind": f"labs.ozma.widget.{app_dict['app_id']}",
        "displayName": app_dict["name"],
        "description": app_dict.get("description", ""),
        "supportedFamilies": ["systemSmall", "systemMedium", "systemLarge"],
        "relevanceRefreshSeconds": max(15, refresh_ms // 1000),
        "interactive": bool(app_dict.get("interactive", True)),
        "rows": rows,
        "appIntents": intents,
        "fabricBindings": app_dict.get("fabric_bindings", []),
    }


def compile_kde_plasmoid(app_dict: dict[str, Any]) -> dict[str, Any]:
    """Compile an Ozma App into a KDE Plasma 6 Plasmoid (`metadata.json` + QML)."""
    app_id = app_dict["app_id"]
    flat = _flatten_ir_nodes(app_dict.get("widgets_ir", {}))
    labels = [
        f"{n.get('label')}: {n.get('value')}"
        if n.get("value") is not None
        else str(n.get("label") or "")
        for n in flat
        if n.get("role") in ("text", "metric", "card") and n.get("label")
    ]
    buttons = [
        {
            "label": str(n.get("label") or n.get("action_id") or "Run"),
            "action_id": str(n.get("action_id") or ""),
        }
        for n in flat
        if n.get("role") == "button" and app_dict.get("interactive", True)
    ]

    metadata = {
        "KPackageStructure": "Plasma/Applet",
        "KPlugin": {
            "Id": f"labs.ozma.plasmoid.{app_id}",
            "Name": app_dict["name"],
            "Description": app_dict.get("description", ""),
            "Version": app_dict.get("version", "1.0.0"),
            "Category": "System Information",
        },
        "X-Plasma-API-Minimum-Version": "6.0",
    }

    qml_lines = [
        "import QtQuick",
        "import QtQuick.Layouts",
        "import org.kde.plasma.plasmoid",
        "import org.kde.plasma.components as PlasmaComponents",
        "",
        "PlasmoidItem {",
        "    ColumnLayout {",
        "        anchors.fill: parent",
        f'        PlasmaComponents.Label {{ text: {json.dumps(app_dict["name"])}; font.bold: true }}',
    ]
    for item_text in labels[:8]:
        qml_lines.append(
            f"        PlasmaComponents.Label {{ text: {json.dumps(item_text)} }}"
        )
    for btn in buttons[:4]:
        qml_lines.append(
            f'        PlasmaComponents.Button {{ text: {json.dumps(btn["label"])}; '
            f'onClicked: console.log("ozma-action:" + {json.dumps(btn["action_id"])}) }}'
        )
    qml_lines.extend(["    }", "}"])

    return {
        "schema": "org.ozma.kde-plasmoid/1",
        "plugin_id": metadata["KPlugin"]["Id"],
        "metadata_json": metadata,
        "main_qml": "\n".join(qml_lines) + "\n",
        "fabric_bindings": app_dict.get("fabric_bindings", []),
    }


def compile_gnome_widget(app_dict: dict[str, Any]) -> dict[str, Any]:
    """Compile an Ozma App into a GNOME Shell GJS widget extension bundle."""
    app_id = app_dict["app_id"]
    uuid = f"ozma-{app_id}@ozma.labs"
    metadata = {
        "uuid": uuid,
        "name": app_dict["name"],
        "description": app_dict.get("description", ""),
        "shell-version": ["45", "46", "47"],
        "version": 1,
    }
    flat = _flatten_ir_nodes(app_dict.get("widgets_ir", {}))
    summary_items = [
        str(n.get("label") or n.get("id"))
        for n in flat
        if n.get("role") in ("text", "metric", "card") and n.get("label")
    ][:6]

    extension_js = (
        "import St from 'gi://St';\n"
        "import {Extension} from 'resource:///org/gnome/shell/extensions/extension.js';\n"
        "import * as Main from 'resource:///org/gnome/shell/ui/main.js';\n"
        "import * as PanelMenu from 'resource:///org/gnome/shell/ui/panelMenu.js';\n\n"
        "export default class OzmaWidgetExtension extends Extension {\n"
        "    enable() {\n"
        "        this._indicator = new PanelMenu.Button(0.0, "
        f"{json.dumps(app_dict['name'])}, false);\n"
        "        this._label = new St.Label({ text: "
        f"{json.dumps(app_dict['name'])} }});\n"
        "        this._indicator.add_child(this._label);\n"
        "        Main.panel.addToStatusArea(this.uuid, this._indicator);\n"
        "    }\n"
        "    disable() {\n"
        "        if (this._indicator) { this._indicator.destroy(); this._indicator = null; }\n"
        "    }\n"
        "}\n"
    )
    return {
        "schema": "org.ozma.gnome-widget/1",
        "uuid": uuid,
        "metadata_json": metadata,
        "extension_js": extension_js,
        "items": summary_items,
        "fabric_bindings": app_dict.get("fabric_bindings", []),
    }


def compile_system_widget(app_dict: dict[str, Any], target: str) -> dict[str, Any]:
    """Compile an Ozma App dictionary into the requested OS native widget target."""
    if target == "windows-widget":
        return compile_windows_adaptive_card(app_dict)
    if target == "macos-widget":
        return compile_macos_widgetkit(app_dict)
    if target == "kde-plasmoid":
        return compile_kde_plasmoid(app_dict)
    if target == "gnome-widget":
        return compile_gnome_widget(app_dict)
    raise ValueError(f"unsupported system widget target: {target}")


def export_system_widget_bundle(
    app_dict: dict[str, Any],
    target: str,
    output_dir: str | Path,
) -> list[str]:
    """Write a compiled native system-widget bundle to ``output_dir``."""
    compiled = compile_system_widget(app_dict, target)
    dest = Path(output_dir).expanduser().resolve()
    dest.mkdir(parents=True, exist_ok=True)
    written: list[str] = []

    if target in ("windows-widget", "macos-widget"):
        out_file = dest / f"{app_dict['app_id']}.{target}.json"
        out_file.write_text(json.dumps(compiled, indent=2), encoding="utf-8")
        written.append(str(out_file))
    elif target == "kde-plasmoid":
        meta_path = dest / "metadata.json"
        qml_dir = dest / "contents" / "ui"
        qml_dir.mkdir(parents=True, exist_ok=True)
        qml_path = qml_dir / "main.qml"
        meta_path.write_text(json.dumps(compiled["metadata_json"], indent=2), encoding="utf-8")
        qml_path.write_text(compiled["main_qml"], encoding="utf-8")
        written.extend([str(meta_path), str(qml_path)])
    elif target == "gnome-widget":
        meta_path = dest / "metadata.json"
        ext_path = dest / "extension.js"
        meta_path.write_text(json.dumps(compiled["metadata_json"], indent=2), encoding="utf-8")
        ext_path.write_text(compiled["extension_js"], encoding="utf-8")
        written.extend([str(meta_path), str(ext_path)])
    return written
