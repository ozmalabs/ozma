# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""Lossless importer for WLED `cfg.json`, `presets.json`, and `ledmap.json`."""

from __future__ import annotations

import json
from typing import Any

from .base import (
    BaseImporter,
    ImportContext,
    ImportError,
    ImportResult,
    make_source_capture,
    make_source_document,
    make_widget,
)


class WledImporter(BaseImporter):
    """Importer for WLED configuration, presets, and 2D ledmap JSON files."""

    format = "wled"
    version = "1"
    suffixes = (".wled",)
    mime = "application/json"

    def sniff(self, data: bytes) -> bool:
        text = data.decode("utf-8", errors="ignore").lstrip()
        if not text.startswith("{"):
            return False
        try:
            doc = json.loads(text)
        except ValueError:
            return False
        if not isinstance(doc, dict):
            return False
        if "hw" in doc and isinstance(doc.get("hw"), dict) and "led" in doc["hw"]:
            return True
        if "map" in doc and isinstance(doc.get("map"), list):
            return True
        if "0" in doc and isinstance(doc.get("0"), dict) and "seg" in doc["0"]:
            return True
        if "seg" in doc and isinstance(doc.get("seg"), list) and "bri" in doc:
            return True
        return False

    def parse(self, name: str, data: bytes, ctx: ImportContext) -> ImportResult:
        raw = bytes(data)
        try:
            doc = json.loads(raw.decode("utf-8", errors="replace"))
        except ValueError as exc:
            raise ImportError(f"invalid WLED JSON: {exc}") from exc
        if not isinstance(doc, dict):
            raise ImportError("WLED JSON root must be an object")

        widgets: list[dict[str, Any]] = []
        wled_kind = "state"
        display_drivers: list[dict[str, Any]] = []

        if "hw" in doc and isinstance(doc.get("hw"), dict):
            wled_kind = "cfg"
            led_cfg = doc["hw"].get("led", {})
            total = int(led_cfg.get("total", 30))
            ins = led_cfg.get("ins", []) if isinstance(led_cfg.get("ins"), list) else []
            for idx, bus in enumerate(ins):
                if not isinstance(bus, dict):
                    continue
                count = int(bus.get("len", total))
                rgbw = bool(bus.get("rgbw", False))
                drv = {
                    "id": f"wled-bus-{idx}",
                    "name": f"WLED Bus {idx}",
                    "transport": "udp",
                    "color_order": "rgbw" if rgbw else "rgb",
                    "topology": {"kind": "linear1d", "count": count},
                }
                display_drivers.append(drv)
                widgets.append(
                    make_widget(
                        widget_id=f"wled-bus-{idx}",
                        kind="custom",
                        source_format=self.format,
                        raw=json.dumps(bus, sort_keys=True).encode("utf-8"),
                        role="display_driver",
                        label=drv["name"],
                        extensions={"wled_bus": bus},
                    )
                )
        elif "map" in doc and isinstance(doc.get("map"), list):
            wled_kind = "ledmap"
            indices = [int(x) for x in doc["map"] if isinstance(x, (int, float))]
            width = int(doc.get("width", len(indices) or 1))
            height = int(doc.get("height", 1))
            drv = {
                "id": "wled-ledmap",
                "name": str(doc.get("n") or "WLED Ledmap"),
                "transport": "udp",
                "topology": {"kind": "arbitrary", "indices": indices},
                "spatial_embedding": {
                    "kind": "grid2d",
                    "width": float(width * 10),
                    "height": float(height * 10),
                    "z": 0.0,
                },
            }
            display_drivers.append(drv)
            widgets.append(
                make_widget(
                    widget_id="wled-ledmap",
                    kind="custom",
                    source_format=self.format,
                    raw=raw,
                    role="display_driver",
                    label=drv["name"],
                    extensions={"wled_ledmap": {"width": width, "height": height, "count": len(indices)}},
                )
            )
        else:
            wled_kind = "presets" if any(k.isdigit() for k in doc) else "state"
            entries = (
                [(k, v) for k, v in doc.items() if k.isdigit() and isinstance(v, dict)]
                if wled_kind == "presets"
                else [("active", doc)]
            )
            for key, preset in entries:
                label = str(preset.get("n") or f"WLED Preset {key}")
                widgets.append(
                    make_widget(
                        widget_id=f"wled-preset-{key}",
                        kind="card",
                        source_format=self.format,
                        raw=json.dumps(preset, sort_keys=True).encode("utf-8"),
                        role="wled_preset",
                        label=label,
                        extensions={"wled_preset": preset},
                    )
                )

        source_doc = make_source_document(
            self.format,
            self.version,
            raw,
            parsed={"kind": wled_kind, "widget_count": len(widgets)},
        )
        source_capture = make_source_capture(
            self.format,
            self.version,
            raw,
            captured=["wled", wled_kind],
        )
        return ImportResult(
            format=self.format,
            version=self.version,
            raw=raw,
            widgets=widgets,
            source_document=source_doc,
            source_capture=source_capture,
            extensions={
                "wled": {
                    "kind": wled_kind,
                    "display_drivers": display_drivers,
                    "document": doc,
                }
            },
        )
