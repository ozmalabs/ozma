# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""Lossless DisplayFusion monitor profile, split, and window-rule importer."""

from __future__ import annotations

import json
from typing import Any

from .base import (
    BaseImporter,
    ImportError as DisplayImportError,
    ImportResult,
    make_source_capture,
    make_source_document,
    make_widget,
)

FORMAT = "displayfusion"
VERSION = "1.0"
MAX_SOURCE_BYTES = 1 * 1024 * 1024


class DisplayFusionImporter(BaseImporter):
    """Import DisplayFusion monitor profiles, splits, wallpaper spanning, and rules."""

    format = FORMAT
    version = VERSION
    aliases = ("displayfusion_json", "displayfusion_profile")

    def can_import(self, filename: str, raw: bytes) -> bool:
        lower = filename.lower()
        if "displayfusion" in lower or (lower.endswith(".reg") and b"DisplayFusion" in raw):
            return True
        if not lower.endswith(".json"):
            return False
        try:
            doc = json.loads(raw.decode("utf-8"))
        except Exception:
            return False
        return isinstance(doc, dict) and (
            "monitor_splits" in doc or "monitors" in doc or "wallpaper_span_mode" in doc
        ) and ("displayfusion" in json.dumps(doc).lower() or "taskbar_enabled" in json.dumps(doc).lower())

    def _parse_reg_or_ini(self, text: str) -> dict[str, Any]:
        import re

        doc: dict[str, Any] = {
            "name": "DisplayFusion Registry Import",
            "monitors": [],
            "hotkeys": [],
            "monitor_fading": {"enabled": False, "dim_inactive_monitors": False, "dim_opacity": 0.5},
            "mouse_management": {"lock_cursor_to_monitor": False, "sticky_edges_px": 0.0, "wrap_edges": False},
        }
        for line in text.splitlines():
            m = re.match(r'^"([^"]+)"\s*=\s*"([^"]*)"', line.strip())
            if not m:
                continue
            key, val = m.group(1), m.group(2)
            kl = key.lower()
            if "monitorfading" in kl and val in {"1", "true", "True"}:
                doc["monitor_fading"]["enabled"] = True
                doc["monitor_fading"]["dim_inactive_monitors"] = True
            elif "mousewrap" in kl and val in {"1", "true", "True"}:
                doc["mouse_management"]["wrap_edges"] = True
            elif "hotkey" in kl and val:
                doc["hotkeys"].append({"id": key, "accelerator": val, "action": "move_to_monitor"})
        return doc

    def parse(self, name: str, raw: bytes, context: Any = None) -> ImportResult:
        _ = context
        data = bytes(raw)
        if len(data) > MAX_SOURCE_BYTES:
            raise DisplayImportError("DisplayFusion config exceeds 1 MiB")
        text = data.decode("utf-8", errors="replace")
        if name.lower().endswith((".reg", ".ini")) or text.lstrip().startswith("Windows Registry Editor"):
            doc = self._parse_reg_or_ini(text)
        else:
            try:
                doc = json.loads(text)
            except Exception as exc:
                raise DisplayImportError(f"Invalid DisplayFusion JSON: {exc}") from exc
            if not isinstance(doc, dict):
                raise DisplayImportError("DisplayFusion root must be an object")

        from workspace_parity import compute_wallpaper_span_crops, split_monitor

        raw_monitors = doc.get("monitors") if isinstance(doc.get("monitors"), list) else []
        virtual_monitors: list[dict[str, Any]] = []
        for idx, mon in enumerate(raw_monitors[:16]):
            if not isinstance(mon, dict):
                continue
            rows = int(mon.get("split_rows") or 1)
            cols = int(mon.get("split_cols") or 1)
            if rows > 1 or cols > 1:
                virtual_monitors.extend(split_monitor(mon, rows=rows, cols=cols))
            else:
                virtual_monitors.append(
                    {
                        "id": str(mon.get("id") or f"monitor-{idx}"),
                        "x": float(mon.get("x", 0.0)),
                        "y": float(mon.get("y", 0.0)),
                        "width": float(mon.get("width", 1920.0)),
                        "height": float(mon.get("height", 1080.0)),
                        "scale": float(mon.get("scale", 1.0)),
                        "primary": bool(mon.get("primary", idx == 0)),
                        "taskbar_enabled": bool(mon.get("taskbar_enabled", True)),
                    }
                )

        span_mode = str(doc.get("wallpaper_span_mode") or "per_monitor")
        wallpaper_crops = compute_wallpaper_span_crops(virtual_monitors, mode=span_mode)

        widgets: list[dict[str, Any]] = []
        for v_idx, vm in enumerate(virtual_monitors):
            widgets.append(
                make_widget(
                    f"df-mon-{v_idx}",
                    "card",
                    self.format,
                    json.dumps(vm, sort_keys=True).encode("utf-8"),
                    label=str(vm["id"]),
                    layout={
                        "x": vm["x"],
                        "y": vm["y"],
                        "width": vm["width"],
                        "height": vm["height"],
                    },
                    extensions={"displayfusion": {"virtual_monitor": vm}},
                )
            )

        rules = doc.get("window_rules") if isinstance(doc.get("window_rules"), list) else []
        return ImportResult(
            format=self.format,
            version=self.version,
            raw=data,
            widgets=widgets,
            source_document=make_source_document(self.format, self.version, data, parsed=doc),
            source_capture=make_source_capture(
                self.format,
                self.version,
                data,
                captured=["monitors", "wallpaper_span", "window_rules"],
            ),
            assets=[],
            warnings=[],
            extensions={
                "displayfusion": {
                    "profile_name": str(doc.get("name") or "DisplayFusion Profile"),
                    "virtual_monitors": virtual_monitors,
                    "wallpaper_span_mode": span_mode,
                    "wallpaper_crops": wallpaper_crops,
                    "window_rules": rules,
                    "taskbars": doc.get("taskbars") or [],
                    "titlebar_buttons": doc.get("titlebar_buttons") or [],
                    "monitor_fading": doc.get("monitor_fading"),
                    "mouse_management": doc.get("mouse_management"),
                    "hotkeys": doc.get("hotkeys") or [],
                    "desktop_icon_profiles": doc.get("desktop_icon_profiles") or [],
                    "screensavers": doc.get("screensavers") or [],
                    "hardware_configs": doc.get("hardware_configs") or [],
                },
                "executable": False,
            },
        )
