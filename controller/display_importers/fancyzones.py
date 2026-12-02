# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""Lossless PowerToys FancyZones layout importer (`custom-layouts.json` / `applied-layouts.json`)."""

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

FORMAT = "fancyzones"
VERSION = "1.0"
MAX_SOURCE_BYTES = 1 * 1024 * 1024


class FancyZonesImporter(BaseImporter):
    """Import PowerToys FancyZones JSON layouts into Ozma Display IR."""

    format = FORMAT
    version = VERSION
    aliases = ("powertoys_fancyzones", "fancyzones_json")

    def can_import(self, filename: str, raw: bytes) -> bool:
        lower = filename.lower()
        if "fancyzones" in lower or lower.endswith(("custom-layouts.json", "applied-layouts.json")):
            return True
        if not lower.endswith(".json"):
            return False
        try:
            doc = json.loads(raw.decode("utf-8"))
        except Exception:
            return False
        return isinstance(doc, dict) and (
            "custom-layouts" in doc or "applied-layouts" in doc
        )

    def parse(self, name: str, raw: bytes, context: Any = None) -> ImportResult:
        _ = (name, context)
        data = bytes(raw)
        if len(data) > MAX_SOURCE_BYTES:
            raise DisplayImportError("FancyZones JSON exceeds 1 MiB")
        try:
            doc = json.loads(data.decode("utf-8"))
        except Exception as exc:
            raise DisplayImportError(f"Invalid FancyZones JSON: {exc}") from exc
        if not isinstance(doc, dict):
            raise DisplayImportError("FancyZones root must be an object")

        from workspace_parity import resolve_zones

        layouts_raw: list[dict[str, Any]] = []
        if isinstance(doc.get("custom-layouts"), list):
            layouts_raw.extend(x for x in doc["custom-layouts"] if isinstance(x, dict))
        if isinstance(doc.get("applied-layouts"), list):
            for item in doc["applied-layouts"]:
                if isinstance(item, dict) and isinstance(item.get("applied-layout"), dict):
                    layouts_raw.append(item["applied-layout"])

        widgets: list[dict[str, Any]] = []
        resolved_layouts: list[dict[str, Any]] = []

        for l_idx, entry in enumerate(layouts_raw[:16]):
            layout_name = str(entry.get("name") or f"FancyZones Layout {l_idx + 1}")
            layout_type = str(entry.get("type") or "grid").lower()
            info = entry.get("info") if isinstance(entry.get("info"), dict) else {}

            zones: list[dict[str, Any]] = []
            if layout_type == "canvas" and isinstance(info.get("zones"), list):
                ref_w = float(info.get("ref-width") or 1920.0)
                ref_h = float(info.get("ref-height") or 1080.0)
                for z_idx, z in enumerate(info["zones"]):
                    if isinstance(z, dict):
                        zones.append(
                            {
                                "id": f"fz-{l_idx}-zone-{z_idx}",
                                "index": z_idx,
                                "x": float(z.get("X", 0.0)),
                                "y": float(z.get("Y", 0.0)),
                                "width": float(z.get("width", ref_w)),
                                "height": float(z.get("height", ref_h)),
                                "label": f"{layout_name} #{z_idx + 1}",
                            }
                        )
            else:
                kind_map = {
                    "focus": "focus",
                    "columns": "columns",
                    "rows": "rows",
                    "grid": "grid",
                    "priority-grid": "priority_grid",
                }
                ozma_kind = kind_map.get(layout_type, "grid")
                rows = int(info.get("rows") or 1)
                cols = int(info.get("columns") or 3)
                zone_count = int(entry.get("zone-count") or max(1, rows * cols))
                zones = resolve_zones(
                    {
                        "kind": ozma_kind,
                        "zone_count": zone_count,
                        "spacing_px": float(info.get("spacing", 16.0)),
                        "sensitivity_radius_px": float(info.get("sensitivity-radius", 20.0)),
                    },
                    1920.0,
                    1080.0,
                )

            resolved_layouts.append(
                {
                    "id": str(entry.get("uuid") or f"fz-layout-{l_idx}"),
                    "name": layout_name,
                    "type": layout_type,
                    "zones": zones,
                }
            )
            for z_idx, z in enumerate(zones):
                widgets.append(
                    make_widget(
                        f"fz-{l_idx}-zone-{z_idx}",
                        "card",
                        self.format,
                        json.dumps(z, sort_keys=True).encode("utf-8"),
                        label=str(z.get("label") or f"Zone {z_idx + 1}"),
                        layout={
                            "x": z["x"],
                            "y": z["y"],
                            "width": z["width"],
                            "height": z["height"],
                            "zone": str(z["id"]),
                        },
                        extensions={"fancyzones": {"layout": layout_name, "type": layout_type}},
                    )
                )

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
                captured=["zone_layouts", "zone_rects"],
            ),
            assets=[],
            warnings=[],
            extensions={"fancyzones": {"layouts": resolved_layouts}, "executable": False},
        )
