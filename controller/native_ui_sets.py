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

import copy
import json
import re
import time
from typing import Any

if __package__:
    from .app_identity import AppInstanceRef, PresentationBinding
else:
    from app_identity import AppInstanceRef, PresentationBinding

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


_BINDING_RE = re.compile(r"\$\{([^}]+)\}")


def _format_bytes(val: Any) -> str:
    try:
        n = float(val)
    except (TypeError, ValueError):
        return str(val)
    units = ("B", "KB", "MB", "GB", "TB", "PB")
    idx = 0
    while abs(n) >= 1024.0 and idx < len(units) - 1:
        n /= 1024.0
        idx += 1
    if idx == 0:
        return f"{int(n)} B"
    return f"{n:.1f} {units[idx]}"


def eval_binding_template(template: str, context: dict[str, Any]) -> str:
    """Evaluate ``${a.b}`` data-binding expressions with ``formatBytes``, ``upper``, ``lower`` filters."""

    def _replace(match: re.Match[str]) -> str:
        expr = match.group(1)
        parts = [p.strip() for p in expr.split("|")]
        path = parts[0]
        filters = parts[1:]

        cur: Any = context
        for key in path.split("."):
            if isinstance(cur, dict) and key in cur:
                cur = cur[key]
            else:
                return match.group(0)

        for flt in filters:
            if flt == "formatBytes":
                cur = _format_bytes(cur)
            elif flt == "upper":
                cur = str(cur).upper()
            elif flt == "lower":
                cur = str(cur).lower()
        return str(cur)

    return _BINDING_RE.sub(_replace, template)


def bind_ir_nodes(nodes: list[dict[str, Any]], context: dict[str, Any]) -> list[dict[str, Any]]:
    """Recursively evaluate data-binding expressions across IR nodes without mutating inputs."""

    def _bind_node(node: dict[str, Any]) -> dict[str, Any]:
        out: dict[str, Any] = {}
        for k, v in node.items():
            if k == "children" and isinstance(v, list):
                out[k] = [_bind_node(c) if isinstance(c, dict) else copy.deepcopy(c) for c in v]
            elif isinstance(v, str) and "${" in v:
                out[k] = eval_binding_template(v, context)
            else:
                out[k] = copy.deepcopy(v)
        return out

    return [_bind_node(n) if isinstance(n, dict) else copy.deepcopy(n) for n in nodes]


def diff_ir_nodes(
    base_nodes: list[dict[str, Any]],
    next_nodes: list[dict[str, Any]],
) -> list[dict[str, Any]]:
    """Compute incremental node patch ops (``replace`` | ``insert`` | ``remove``) by node ``id``."""
    base_by_id = {n["id"]: n for n in base_nodes if isinstance(n, dict) and "id" in n}
    next_by_id = {n["id"]: n for n in next_nodes if isinstance(n, dict) and "id" in n}
    ops: list[dict[str, Any]] = []

    for node in base_nodes:
        if not isinstance(node, dict) or "id" not in node:
            continue
        nid = node["id"]
        if nid not in next_by_id:
            ops.append({"op": "remove", "id": nid})

    for idx, node in enumerate(next_nodes):
        if not isinstance(node, dict) or "id" not in node:
            continue
        nid = node["id"]
        if nid not in base_by_id:
            ops.append({"op": "insert", "id": nid, "index": idx, "node": copy.deepcopy(node)})
        elif base_by_id[nid] != node:
            ops.append({"op": "replace", "id": nid, "node": copy.deepcopy(node)})

    return ops


def apply_ir_patch(
    base_nodes: list[dict[str, Any]],
    ops: list[dict[str, Any]],
) -> list[dict[str, Any]]:
    """Apply incremental IR patch ops to ``base_nodes`` to reconstruct the target node list."""
    result: list[dict[str, Any]] = copy.deepcopy(list(base_nodes))
    for op in ops:
        kind = op.get("op")
        nid = op.get("id")
        if kind == "remove":
            result = [n for n in result if not (isinstance(n, dict) and n.get("id") == nid)]
        elif kind == "replace":
            new_node = copy.deepcopy(op["node"])
            replaced = False
            for idx, existing in enumerate(result):
                if isinstance(existing, dict) and existing.get("id") == nid:
                    result[idx] = new_node
                    replaced = True
                    break
            if not replaced:
                result.append(new_node)
        elif kind == "insert":
            new_node = copy.deepcopy(op["node"])
            idx = op.get("index")
            if isinstance(idx, int) and 0 <= idx <= len(result):
                result.insert(idx, new_node)
            else:
                result.append(new_node)
    return result


def negotiate_display_capabilities(
    app_dict: dict[str, Any],
    capabilities: dict[str, Any],
) -> dict[str, Any]:
    """Negotiate display capabilities, adapting interactivity, viewport, and hints."""
    native_set = str(capabilities.get("native_set") or "remote-display-ir")
    hints = resolve_set_hints(app_dict, native_set)

    input_caps = capabilities.get("input")
    if input_caps is None:
        effective_interactive = bool(app_dict.get("interactive", True))
    else:
        normalized_inputs = [str(item).strip().lower() for item in input_caps if str(item).strip()]
        if not normalized_inputs or all(item == "none" for item in normalized_inputs):
            effective_interactive = False
        else:
            effective_interactive = bool(app_dict.get("interactive", True))

    adapted_app = copy.deepcopy(app_dict)
    adapted_app["interactive"] = effective_interactive

    widgets_ir = adapted_app.setdefault("widgets_ir", {})
    viewport = dict(widgets_ir.get("viewport") or {"x": 0, "y": 0, "width": 1080, "height": 1920})
    if capabilities.get("width") is not None:
        viewport["width"] = int(capabilities["width"])
    if capabilities.get("height") is not None:
        viewport["height"] = int(capabilities["height"])
    widgets_ir["viewport"] = viewport

    color_scheme = capabilities.get("color_scheme")
    dpi = capabilities.get("dpi")
    if color_scheme is not None:
        hints["color_scheme"] = color_scheme
    if dpi is not None:
        hints["dpi"] = int(dpi)

    set_hints = adapted_app.setdefault("set_hints", {})
    for target_set in {native_set, "remote-display-ir"}:
        target_hints = dict(set_hints.get(target_set) or {})
        if color_scheme is not None:
            target_hints["color_scheme"] = color_scheme
        if dpi is not None:
            target_hints["dpi"] = int(dpi)
        set_hints[target_set] = target_hints

    return {
        "app_id": app_dict["app_id"],
        "native_set": native_set,
        "effective_interactive": effective_interactive,
        "viewport": viewport,
        "hints": hints,
        "adapted_app": adapted_app,
    }


def compile_remote_display_ir_frame(
    app_dict: dict[str, Any],
    *,
    frame_seq: int = 1,
    overlay_mode: str | None = None,
    base_seq: int | None = None,
    base_nodes: list[dict[str, Any]] | None = None,
    window_targets: dict[str, str] | None = None,
    window_placements: dict[str, dict[str, Any]] | None = None,
    instance: AppInstanceRef | None = None,
    binding: PresentationBinding | None = None,
) -> dict[str, Any]:
    """Package an Ozma App's UI IR as a transmissible Remote Display IR keyframe or delta frame."""
    hints = resolve_set_hints(app_dict, "remote-display-ir")
    if overlay_mode is not None:
        hints["overlay_mode"] = overlay_mode
    widgets_ir = app_dict.get("widgets_ir", {})
    nodes = widgets_ir.get("nodes", [])
    frame: dict[str, Any] = {
        "schema": "org.ozma.remote-display-ir/1",
        "frame_seq": frame_seq,
        "transmitted_at": time.time(),
        "app_id": app_dict["app_id"],
        "app_name": app_dict["name"],
        "category": app_dict["category"],
        "interactive": bool(app_dict.get("interactive", True)),
        "hints": hints,
        "viewport": widgets_ir.get("viewport", {"x": 0, "y": 0, "width": 1080, "height": 1920}),
        "fabric_bindings": app_dict.get("fabric_bindings", []),
        # The application and its top-level windows are first-class graph
        # nodes.  This graph is separate from the widget tree: moving a window
        # between display nodes must not require rebuilding the app UI.
        "graph": compile_application_graph(
            app_dict,
            revision=frame_seq,
            window_targets=window_targets,
            window_placements=window_placements,
            instance=instance,
            binding=binding,
        ),
    }
    if base_nodes is not None:
        frame["frame_type"] = "delta"
        frame["base_seq"] = base_seq
        frame["patch"] = diff_ir_nodes(base_nodes, nodes)
    else:
        frame["frame_type"] = "keyframe"
        frame["nodes"] = copy.deepcopy(nodes)
    return frame


def compile_application_graph(
    app_dict: dict[str, Any],
    *,
    revision: int = 0,
    window_targets: dict[str, str] | None = None,
    window_placements: dict[str, dict[str, Any]] | None = None,
    instance: AppInstanceRef | None = None,
    binding: PresentationBinding | None = None,
) -> dict[str, Any]:
    """Build the platform-neutral application/window presentation graph.

    `widgets_ir.windows` is optional; legacy apps get one stable `main`
    window.  A window's display_id is a logical Ozma display/node ID and is
    intentionally independent of native monitor numbering.
    """
    app_id = str(app_dict["app_id"])
    app_node_id = instance.graph_id() if instance is not None else f"app:{app_id}"
    raw_windows = (app_dict.get("widgets_ir") or {}).get("windows") or []
    raw_windows = [window for window in raw_windows if isinstance(window, dict)]
    if not raw_windows:
        raw_windows = [{
            "id": "main",
            "title": app_dict.get("name", app_id),
            "node_ids": [
                str(node.get("id"))
                for node in (app_dict.get("widgets_ir") or {}).get("nodes", [])
                if isinstance(node, dict) and node.get("id")
            ],
        }]
    nodes: list[dict[str, Any]] = [
        {
            "id": app_node_id,
            "kind": "application",
            "name": app_dict.get("name", app_id),
            "category": app_dict.get("category", "custom"),
            "interactive": bool(app_dict.get("interactive", True)),
            "task_switcher": True,
        }
    ]
    if instance is not None:
        nodes[0]["instance"] = instance.model_dump()
    seen_window_ids: set[str] = set()
    widget_nodes = [
        node
        for node in (app_dict.get("widgets_ir") or {}).get("nodes", [])
        if isinstance(node, dict) and node.get("id")
    ]
    for window in raw_windows:
        window_id = str(window.get("id") or "main")
        if not window_id or window_id in seen_window_ids:
            continue
        seen_window_ids.add(window_id)
        raw_node_ids = window.get("node_ids")
        if not isinstance(raw_node_ids, list):
            raw_node_ids = [
                node["id"]
                for node in widget_nodes
                if node.get("window_id") == window_id
                or (len(raw_windows) == 1 and not node.get("window_id"))
            ]
        widget_node_ids = (
            [str(node_id) for node_id in raw_node_ids]
            if isinstance(raw_node_ids, list)
            else []
        )
        placement = (window_placements or {}).get(window_id, {})
        bounds = placement.get("bounds", window.get("bounds"))
        layout = placement.get("display_layout", [])
        default_display_id = window.get("display_id") if instance is None else None
        window_node_id = (
            instance.graph_id(window_id) if instance is not None else f"window:{app_id}:{window_id}"
        )
        node = {
            "id": window_node_id,
            "kind": "window",
            "parent_id": app_node_id,
            "application_id": app_id,
            "window_id": window_id,
            "name": str(window.get("title") or app_dict.get("name", app_id)),
            "title": str(window.get("title") or app_dict.get("name", app_id)),
            "display_id": (window_targets or {}).get(
                window_id, placement.get("display_id", default_display_id)
            ),
            "widget_node_ids": widget_node_ids,
            "coordinate_space": "desktop_global",
            "window_behavior": "native_top_level",
            "visible_regions": _window_visible_regions(bounds, layout),
        }
        if isinstance(bounds, dict):
            node["bounds"] = copy.deepcopy(bounds)
        if instance is not None:
            node["window"] = {"instance": instance.model_dump(), "window_id": window_id}
        if binding is not None and binding.window.window_id == window_id:
            node["presentation_binding"] = binding.model_dump()
            node["display_id"] = binding.display_id
        nodes.append(node)
    return {
        "schema": "org.ozma.application-graph/1",
        "revision": revision,
        "nodes": nodes,
    }


def _window_visible_regions(
    window_bounds: Any, display_layout: Any
) -> list[dict[str, Any]]:
    """Clip one global desktop window rectangle to every intersecting display."""
    if not isinstance(window_bounds, dict) or not isinstance(display_layout, list):
        return []
    try:
        wx, wy = int(window_bounds["x"]), int(window_bounds["y"])
        ww, wh = int(window_bounds["width"]), int(window_bounds["height"])
    except (KeyError, TypeError, ValueError):
        return []
    if ww <= 0 or wh <= 0:
        return []
    regions: list[dict[str, Any]] = []
    for display in display_layout:
        if not isinstance(display, dict) or not isinstance(display.get("bounds"), dict):
            continue
        try:
            dx, dy = int(display["bounds"]["x"]), int(display["bounds"]["y"])
            dw, dh = int(display["bounds"]["width"]), int(display["bounds"]["height"])
        except (KeyError, TypeError, ValueError):
            continue
        left, top = max(wx, dx), max(wy, dy)
        right, bottom = min(wx + ww, dx + dw), min(wy + wh, dy + dh)
        if right > left and bottom > top:
            regions.append({
                "display_id": str(display.get("display_id", display.get("id", ""))),
                "bounds": {"x": left, "y": top, "width": right-left, "height": bottom-top},
            })
    return regions


def _node_role(node: dict[str, Any]) -> str:
    """Return the widget role, retaining reference-app roles in ``widget_role``."""
    return str(node.get("widget_role") or node.get("role") or "")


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
            role = _node_role(node)
            label = str(node.get("label") or node.get("id") or "")
            a11y_role = str(node.get("a11y_role") or "")
            a11y_label = str(node.get("a11y_label") or "")
            shortcut = str(node.get("shortcut") or "")
            a11y_parts: list[str] = []
            if a11y_role:
                a11y_parts.append(f"Accessible.role: {json.dumps(a11y_role)}")
            if a11y_label:
                a11y_parts.append(f"Accessible.name: {json.dumps(a11y_label)}")
            if shortcut:
                a11y_parts.append(f"Shortcut {{ sequence: {json.dumps(shortcut)} }}")
            extra = ("; " + "; ".join(a11y_parts)) if a11y_parts else ""
            if role in ("text", "metric", "card") and label and label != app_dict["name"]:
                text = f"{label}: {node['value']}" if node.get("value") is not None else label
                lines.append(f"            QQC2.Label {{ text: {json.dumps(text)}{extra} }}")
            elif role == "button" and app_dict.get("interactive", True):
                lines.append(f"            QQC2.Button {{ text: {json.dumps(label)}{extra} }}")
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
                "widget": "AdwActionRow" if _node_role(n) in ("text", "metric", "card") else "GtkButton",
                "id": str(n.get("id") or ""),
                "title": str(n.get("label") or n.get("id") or ""),
                "subtitle": str(n.get("value") or ""),
                "action_id": str(n.get("action_id") or "") if app_dict.get("interactive", True) else "",
                "a11y_role": str(n.get("a11y_role") or ""),
                "a11y_label": str(n.get("a11y_label") or ""),
                "shortcut": str(n.get("shortcut") or ""),
            }
            for n in flat
            if _node_role(n) in ("text", "metric", "card", "button")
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
                    "type": "Button" if _node_role(n) == "button" else "TextBlock",
                    "id": str(n.get("id") or ""),
                    "text": str(n.get("label") or ""),
                    "value": n.get("value"),
                    "enabled": bool(app_dict.get("interactive", True)) if _node_role(n) == "button" else True,
                    "a11y_role": str(n.get("a11y_role") or ""),
                    "a11y_label": str(n.get("a11y_label") or ""),
                    "shortcut": str(n.get("shortcut") or ""),
                }
                for n in flat
                if _node_role(n) in ("text", "metric", "card", "button")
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
                    "type": "Button" if _node_role(n) == "button" else "LabeledContent",
                    "id": str(n.get("id") or ""),
                    "label": str(n.get("label") or ""),
                    "value": str(n.get("value") or ""),
                    "a11y_role": str(n.get("a11y_role") or ""),
                    "a11y_label": str(n.get("a11y_label") or ""),
                    "shortcut": str(n.get("shortcut") or ""),
                }
                for n in flat
                if _node_role(n) in ("text", "metric", "card", "button")
                and (_node_role(n) != "button" or app_dict.get("interactive", True))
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
