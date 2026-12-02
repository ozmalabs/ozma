# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""Lossless importer for SignalRGB layouts, device settings, and HTML/GLSL themes.

Supports:
1. SignalRGB JSON layouts/settings (`canvas`, `devices` with VID/PID, 2D/3D
   position, rotation, scale, color order, brightness, gamma, and LED coords,
   plus `effect` preset/parameters).
2. SignalRGB HTML/GLSL effect themes (`<title>`, `<meta property="..." ...>`
   parameter declarations, and optional fragment/canvas source). JavaScript is
   never executed (`script_executed: False`).
"""

from __future__ import annotations

from html.parser import HTMLParser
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

_KNOWN_ROOT_KEYS = {
    "format",
    "version",
    "signalrgb",
    "canvas",
    "devices",
    "effect",
    "room_id",
    "location_id",
    "coordinate_frame",
}

_KNOWN_DEVICE_KEYS = {
    "id",
    "name",
    "vid",
    "vendorId",
    "pid",
    "productId",
    "room_id",
    "location_id",
    "zone_id",
    "x",
    "y",
    "z",
    "width",
    "height",
    "depth",
    "rotation",
    "rotation_deg",
    "rotation_x_deg",
    "rotation_y_deg",
    "scale",
    "brightness",
    "gamma",
    "colorOrder",
    "color_order",
    "driver",
    "endpoint",
    "leds",
    "ledPositions",
    "ledCoordinates",
}


def _parse_int_id(value: Any) -> int | None:
    if value is None or isinstance(value, bool):
        return None
    if isinstance(value, int):
        return value
    if isinstance(value, str):
        text = value.strip()
        if not text:
            return None
        try:
            return int(text, 16) if text.lower().startswith("0x") else int(text)
        except ValueError:
            return None
    return None


def _normalize_leds(raw_leds: Any) -> list[dict[str, Any]]:
    if not isinstance(raw_leds, list):
        return []
    out: list[dict[str, Any]] = []
    for item in raw_leds:
        if isinstance(item, dict):
            pt: dict[str, Any] = {
                "x": float(item.get("x", 0.0)),
                "y": float(item.get("y", 0.0)),
                "z": float(item.get("z", 0.0)),
            }
            if item.get("name") is not None:
                pt["name"] = str(item["name"])
            out.append(pt)
        elif isinstance(item, (list, tuple)) and len(item) >= 2:
            out.append(
                {
                    "x": float(item[0]),
                    "y": float(item[1]),
                    "z": float(item[2]) if len(item) >= 3 else 0.0,
                }
            )
    return out


def _normalize_color_order(value: Any) -> str:
    text = str(value or "rgb").strip().lower()
    if text in ("rgb", "grb", "bgr"):
        return text
    return "rgb"


class _SignalRgbHtmlParser(HTMLParser):
    def __init__(self) -> None:
        super().__init__()
        self.in_title = False
        self.in_script = False
        self.title_parts: list[str] = []
        self.meta_properties: list[dict[str, str]] = []
        self.scripts: list[dict[str, str]] = []
        self._current_script_attrs: dict[str, str] = {}
        self._current_script_body: list[str] = []

    def handle_starttag(self, tag: str, attrs: list[tuple[str, str | None]]) -> None:
        attr_map = {k.lower(): (v or "") for k, v in attrs}
        t = tag.lower()
        if t == "title":
            self.in_title = True
        elif t == "meta" and "property" in attr_map:
            self.meta_properties.append(attr_map)
        elif t == "script":
            self.in_script = True
            self._current_script_attrs = attr_map
            self._current_script_body = []

    def handle_endtag(self, tag: str) -> None:
        t = tag.lower()
        if t == "title":
            self.in_title = False
        elif t == "script" and self.in_script:
            self.in_script = False
            self.scripts.append(
                {
                    "type": self._current_script_attrs.get("type", "text/javascript"),
                    "src": self._current_script_attrs.get("src", ""),
                    "body": "".join(self._current_script_body).strip(),
                }
            )

    def handle_data(self, data: str) -> None:
        if self.in_title:
            self.title_parts.append(data)
        elif self.in_script:
            self._current_script_body.append(data)


def _meta_kind(meta_type: str) -> str:
    t = meta_type.strip().lower()
    if t in ("number", "slider", "range"):
        return "gauge"
    if t in ("boolean", "checkbox"):
        return "status"
    return "text"


class SignalRgbImporter(BaseImporter):
    """Importer for SignalRGB layouts, settings, and HTML/GLSL themes."""

    format = "signalrgb"
    version = "1"
    suffixes = (".signalrgb",)
    mime = "application/json"

    def sniff(self, data: bytes) -> bool:
        try:
            text = data.decode("utf-8", errors="ignore").lstrip()
        except Exception:
            return False
        if not text:
            return False
        if text.startswith("{"):
            try:
                parsed = json.loads(text)
            except ValueError:
                return False
            if not isinstance(parsed, dict):
                return False
            if str(parsed.get("format", "")).lower() == "signalrgb":
                return True
            if "signalrgb" in parsed:
                return True
            if "canvas" in parsed and isinstance(parsed.get("devices"), list):
                return True
            return False
        lower = text.lower()
        return "<meta" in lower and "property=" in lower and (
            "signalrgb" in lower or "x-shader" in lower or "label=" in lower
        )

    def parse(self, name: str, data: bytes, ctx: ImportContext) -> ImportResult:
        raw = bytes(data)
        text = raw.decode("utf-8", errors="replace").lstrip()
        if text.startswith("{"):
            return self._parse_json(raw, text)
        if "<meta" in text.lower() or "<html" in text.lower():
            return self._parse_html_theme(raw, text, ctx, name)
        raise ImportError("unsupported SignalRGB payload (expected JSON or HTML theme)")

    def _parse_json(self, raw: bytes, text: str) -> ImportResult:
        try:
            doc = json.loads(text)
        except ValueError as exc:
            raise ImportError(f"invalid SignalRGB JSON: {exc}") from exc
        if not isinstance(doc, dict):
            raise ImportError("SignalRGB JSON root must be an object")

        canvas = doc.get("canvas") if isinstance(doc.get("canvas"), dict) else {}
        raw_devices = doc.get("devices") if isinstance(doc.get("devices"), list) else []
        raw_effect = doc.get("effect") if isinstance(doc.get("effect"), dict) else {}

        has_z = "depth" in canvas or any(
            isinstance(d, dict) and float(d.get("z", 0.0) or 0.0) != 0.0
            for d in raw_devices
        )
        presentation_mode = str(
            canvas.get("presentation_mode") or ("3d" if has_z else "2d")
        ).lower()
        if presentation_mode not in ("2d", "3d"):
            presentation_mode = "2d"

        normalized_devices: list[dict[str, Any]] = []
        widgets: list[dict[str, Any]] = []
        unknown_device_fields: dict[str, dict[str, Any]] = {}

        for idx, dev in enumerate(raw_devices):
            if not isinstance(dev, dict):
                continue
            dev_id = str(dev.get("id") or f"signalrgb-dev-{idx + 1}")
            leds = _normalize_leds(
                dev.get("leds")
                or dev.get("ledPositions")
                or dev.get("ledCoordinates")
                or []
            )
            norm = {
                "id": dev_id,
                "name": str(dev.get("name") or dev_id),
                "vid": _parse_int_id(dev.get("vid") if "vid" in dev else dev.get("vendorId")),
                "pid": _parse_int_id(dev.get("pid") if "pid" in dev else dev.get("productId")),
                "room_id": dev.get("room_id") or doc.get("room_id"),
                "location_id": dev.get("location_id") or doc.get("location_id"),
                "zone_id": dev.get("zone_id"),
                "x": float(dev.get("x", 0.0)),
                "y": float(dev.get("y", 0.0)),
                "z": float(dev.get("z", 0.0)),
                "width": float(dev.get("width", 10.0)),
                "height": float(dev.get("height", 10.0)),
                "depth": float(dev.get("depth", 10.0)),
                "rotation_deg": float(
                    dev.get("rotation_deg", dev.get("rotation", 0.0))
                ),
                "rotation_x_deg": float(dev.get("rotation_x_deg", 0.0)),
                "rotation_y_deg": float(dev.get("rotation_y_deg", 0.0)),
                "scale": float(dev.get("scale", 1.0)),
                "brightness": float(dev.get("brightness", 1.0)),
                "gamma": float(dev.get("gamma", 2.2)),
                "color_order": _normalize_color_order(
                    dev.get("color_order") or dev.get("colorOrder")
                ),
                "driver": str(dev.get("driver") or "wled_udp"),
                "endpoint": dev.get("endpoint"),
                "leds": leds,
            }
            normalized_devices.append(norm)
            extra = {k: v for k, v in dev.items() if k not in _KNOWN_DEVICE_KEYS}
            if extra:
                unknown_device_fields[dev_id] = extra

            widgets.append(
                make_widget(
                    widget_id=f"signalrgb-{dev_id}",
                    kind="custom",
                    source_format=self.format,
                    raw=json.dumps(dev, sort_keys=True).encode("utf-8"),
                    role="rgb_device",
                    label=norm["name"],
                    layout={
                        "x": int(round(norm["x"])),
                        "y": int(round(norm["y"])),
                        "width": max(1, int(round(norm["width"]))),
                        "height": max(1, int(round(norm["height"]))),
                    },
                    extensions={"signalrgb_device": norm},
                )
            )

        rgb_graph_layout = {
            "room_id": canvas.get("room_id") or doc.get("room_id"),
            "location_id": canvas.get("location_id") or doc.get("location_id"),
            "coordinate_frame": canvas.get("coordinate_frame")
            or doc.get("coordinate_frame")
            or "room_3d",
            "canvas_w": float(canvas.get("width", canvas.get("canvas_w", 320.0))),
            "canvas_h": float(canvas.get("height", canvas.get("canvas_h", 200.0))),
            "canvas_d": float(canvas.get("depth", canvas.get("canvas_d", 100.0))),
            "presentation_mode": presentation_mode,
            "devices": normalized_devices,
        }
        rgb_graph_effect = {
            "preset": str(
                raw_effect.get("preset")
                or raw_effect.get("name")
                or "rainbow_wave"
            ),
            "color": raw_effect.get("color", [0, 180, 255]),
            "phase": float(raw_effect.get("phase", 0.0)),
            "audio_level": float(raw_effect.get("audio_level", 0.0)),
            "speed": float(raw_effect.get("speed", 1.0)),
            "params": dict(raw_effect.get("params", {})),
        }

        unknown_root = {
            k: v for k, v in doc.items() if k not in _KNOWN_ROOT_KEYS
        }
        unknown: dict[str, Any] = {}
        if unknown_root or unknown_device_fields:
            unknown["signalrgb"] = {
                "root": unknown_root,
                "devices": unknown_device_fields,
            }

        source_doc = make_source_document(
            self.format,
            str(doc.get("version") or self.version),
            raw,
            parsed={"kind": "layout", "device_count": len(normalized_devices)},
            unknown=unknown,
        )
        source_capture = make_source_capture(
            self.format,
            str(doc.get("version") or self.version),
            raw,
            captured=["layout", "devices", "effect"],
            opaque=list(unknown_root.keys()),
        )
        return ImportResult(
            format=self.format,
            version=str(doc.get("version") or self.version),
            raw=raw,
            widgets=widgets,
            source_document=source_doc,
            source_capture=source_capture,
            unknown=unknown,
            extensions={
                "signalrgb": {
                    "kind": "layout",
                    "script_executed": False,
                    "rgb_graph": {
                        "layout": rgb_graph_layout,
                        "effect": rgb_graph_effect,
                    },
                }
            },
        )

    def _parse_html_theme(
        self, raw: bytes, text: str, ctx: ImportContext, name: str = ""
    ) -> ImportResult:
        parser = _SignalRgbHtmlParser()
        parser.feed(text)
        parser.close()

        title = "".join(parser.title_parts).strip() or ctx.name or name or "SignalRGB Theme"
        params: dict[str, Any] = {}
        widgets: list[dict[str, Any]] = []

        for idx, meta in enumerate(parser.meta_properties):
            prop = meta.get("property", f"param_{idx + 1}")
            label = meta.get("label") or prop
            meta_type = meta.get("type", "text")
            default_val = meta.get("default", "")
            params[prop] = default_val
            domain: dict[str, Any] | None = None
            if "min" in meta and "max" in meta:
                try:
                    domain = {"min": float(meta["min"]), "max": float(meta["max"])}
                except ValueError:
                    domain = None
            widgets.append(
                make_widget(
                    widget_id=f"signalrgb-meta-{prop}",
                    kind=_meta_kind(meta_type),
                    source_format=self.format,
                    raw=json.dumps(meta, sort_keys=True).encode("utf-8"),
                    label=label,
                    domain=domain,
                    extensions={"signalrgb_meta": dict(meta)},
                )
            )

        shader_sources = [
            s for s in parser.scripts if "shader" in s.get("type", "").lower()
        ]
        js_scripts = [
            s for s in parser.scripts if "shader" not in s.get("type", "").lower()
        ]
        unknown: dict[str, Any] = {}
        if js_scripts:
            unknown["signalrgb"] = {"unexecuted_scripts": js_scripts}

        source_doc = make_source_document(
            self.format,
            self.version,
            raw,
            parsed={
                "kind": "theme",
                "title": title,
                "meta_count": len(parser.meta_properties),
            },
            unknown=unknown,
        )
        source_capture = make_source_capture(
            self.format,
            self.version,
            raw,
            captured=["theme_meta", "shaders"],
            opaque=["scripts"] if js_scripts else [],
        )
        return ImportResult(
            format=self.format,
            version=self.version,
            raw=raw,
            widgets=widgets,
            source_document=source_doc,
            source_capture=source_capture,
            unknown=unknown,
            extensions={
                "signalrgb": {
                    "kind": "theme",
                    "title": title,
                    "script_executed": False,
                    "params": params,
                    "shaders": shader_sources,
                    "rgb_graph": {
                        "effect": {
                            "preset": "rainbow_wave",
                            "params": params,
                        }
                    },
                }
            },
        )
