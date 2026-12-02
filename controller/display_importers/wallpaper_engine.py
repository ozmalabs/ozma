# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""Lossless Wallpaper Engine ``project.json`` / profile importer.

Wallpaper Engine projects describe a wallpaper type (``scene``, ``video``,
``web``, ``application``), user-configurable ``general.properties`` (sliders,
booleans, colors, combos), audio-reactive flags, mouse parallax, and optional
shader/effect passes. This importer converts them into Ozma Display IR widgets,
``shaders``, and ``modifiers`` without executing any local scripts or binaries.
"""

from __future__ import annotations

import json
import re
from typing import Any

from .base import (
    BaseImporter,
    ImportAsset,
    ImportContext,
    ImportError,
    ImportResult,
    make_source_capture,
    make_source_document,
    make_widget,
)

MAX_SOURCE_BYTES = 4 * 1024 * 1024
_HEX_RE = re.compile(r"^#[0-9a-fA-F]{6}$")


def _rgb_triplet_to_hex(raw: Any) -> str | None:
    if isinstance(raw, str):
        stripped = raw.strip()
        if _HEX_RE.fullmatch(stripped):
            return stripped.lower()
        parts = stripped.split()
        if len(parts) == 3:
            try:
                floats = [float(p) for p in parts]
                if all(0.0 <= v <= 1.0 for v in floats):
                    r, g, b = (round(v * 255) for v in floats)
                    return f"#{r:02x}{g:02x}{b:02x}"
            except ValueError:
                return None
    return None


def _map_effect_preset(name: str) -> str:
    low = (name or "").strip().lower()
    if "ripple" in low or "water" in low:
        return "water_ripple"
    if "aurora" in low or "nebula" in low:
        return "aurora"
    if "crt" in low or "scanline" in low:
        return "crt_scanlines"
    if "blur" in low or "glass" in low:
        return "glassmorphism"
    if "star" in low:
        return "starfield"
    if "audio" in low or "spectrum" in low or "visualizer" in low:
        return "audio_spectrum_ring"
    if "matrix" in low:
        return "matrix_rain"
    if "vignette" in low:
        return "vignette"
    if "chromatic" in low:
        return "chromatic_aberration"
    return "aurora"


class WallpaperEngineImporter(BaseImporter):
    """Import Wallpaper Engine ``project.json`` & scene profiles into Display IR."""

    format = "wallpaper_engine"
    version = "1.0.0"
    suffixes = (".we",)
    mime = "application/json"

    def sniff(self, data: bytes) -> bool:
        if len(data) > MAX_SOURCE_BYTES:
            return False
        try:
            doc = json.loads(data.decode("utf-8"))
        except (UnicodeDecodeError, json.JSONDecodeError):
            return False
        if not isinstance(doc, dict):
            return False
        if "workshopid" in doc or "contentrating" in doc:
            return True
        general = doc.get("general")
        if isinstance(general, dict) and isinstance(general.get("properties"), dict):
            return True
        if str(doc.get("type") or "").lower() in {"scene", "video", "web", "application"} and (
            "file" in doc or "title" in doc
        ):
            return True
        return False

    def parse(
        self,
        name: str,
        data: bytes,
        context: ImportContext,
    ) -> ImportResult:
        del context
        if len(data) > MAX_SOURCE_BYTES:
            raise ImportError(f"wallpaper_engine source exceeds {MAX_SOURCE_BYTES} bytes")
        try:
            text = data.decode("utf-8")
            doc = json.loads(text)
        except (UnicodeDecodeError, json.JSONDecodeError) as exc:
            raise ImportError("invalid Wallpaper Engine JSON profile") from exc
        if not isinstance(doc, dict):
            raise ImportError("Wallpaper Engine profile must be a JSON object")

        title = str(doc.get("title") or name or "Wallpaper Engine Scene").strip()
        wp_type = str(doc.get("type") or "scene").strip().lower()
        general = doc.get("general") if isinstance(doc.get("general"), dict) else {}
        props = general.get("properties") if isinstance(general.get("properties"), dict) else {}

        scene_modifiers: list[dict[str, Any]] = []
        scheme_hex = None
        if isinstance(props.get("schemecolor"), dict):
            scheme_hex = _rgb_triplet_to_hex(props["schemecolor"].get("value"))
        if scheme_hex:
            scene_modifiers.append(
                {
                    "id": "we-scheme-tint",
                    "kind": "tint",
                    "target_prop": "color",
                    "params": {"color": scheme_hex, "amount": 0.65},
                    "enabled": True,
                }
            )

        if bool(doc.get("audioprocessing")) or "audioprocessing" in str(doc).lower():
            scene_modifiers.append(
                {
                    "id": "we-audio-reactive",
                    "kind": "audio_reactive",
                    "target_prop": "scale",
                    "params": {"band": "bass", "gain": 1.25},
                    "enabled": True,
                }
            )

        if bool(doc.get("cameraparallax")) or any(
            "parallax" in str(k).lower() for k in props.keys()
        ):
            scene_modifiers.append(
                {
                    "id": "we-mouse-parallax",
                    "kind": "parallax",
                    "target_prop": "offset",
                    "params": {"depth": float(doc.get("cameraparallaxamount", 0.5) or 0.5)},
                    "enabled": True,
                }
            )

        shaders: list[dict[str, Any]] = []
        raw_effects = doc.get("effects")
        if isinstance(raw_effects, list):
            from shaders_modifiers import normalize_shader_uniforms

            for idx, eff in enumerate(raw_effects[:8]):
                if isinstance(eff, dict):
                    eff_name = str(eff.get("name") or eff.get("file") or f"effect-{idx}")
                    preset = _map_effect_preset(eff_name)
                    raw_source = eff.get("source")
                    src_str = str(raw_source) if raw_source else None
                    explicit_backend = str(eff.get("backend") or "").strip().lower()
                    eff_file = str(eff.get("file") or "").strip().lower()
                    if explicit_backend in {"wgsl", "glsl", "hlsl", "spirv", "builtin"}:
                        backend = explicit_backend
                    elif src_str:
                        if eff_file.endswith((".hlsl", ".fx")) or "SV_Target" in src_str or "float4 " in src_str:
                            backend = "hlsl"
                        elif eff_file.endswith(".spv"):
                            backend = "spirv"
                        elif eff_file.endswith(".wgsl"):
                            backend = "wgsl"
                        else:
                            backend = "glsl"
                    else:
                        backend = "builtin"
                    raw_uniforms = eff.get("uniforms")
                    uniforms = (
                        normalize_shader_uniforms(raw_uniforms)
                        if isinstance(raw_uniforms, (dict, list))
                        else []
                    )
                    shader_spec: dict[str, Any] = {
                        "id": f"we-shader-{idx}",
                        "stage": str(eff.get("stage") or "fragment"),
                        "backend": backend,
                        "preset": "custom" if src_str else preset,
                        "source": src_str,
                        "uniforms": uniforms,
                        "modifiers": [],
                    }
                    if src_str:
                        shader_spec["fallback_preset"] = preset
                    shaders.append(shader_spec)
        if not shaders and wp_type in {"scene", "video"}:
            shaders.append(
                {
                    "id": "we-scene-shader",
                    "stage": "background",
                    "backend": "builtin",
                    "preset": "audio_spectrum_ring"
                    if bool(doc.get("audioprocessing"))
                    else "aurora",
                    "uniforms": [],
                    "modifiers": [],
                }
            )

        scene_card = make_widget(
            "we-scene-card",
            "card",
            self.format,
            json.dumps({"title": title, "type": wp_type, "file": doc.get("file", "")}, sort_keys=True).encode("utf-8"),
            label=title,
            layout={"x": 16, "y": 16, "width": 448, "height": 112},
            extensions={"wallpaper_engine": {"type": wp_type, "workshopid": doc.get("workshopid")}},
        )
        if scene_modifiers:
            scene_card["modifiers"] = list(scene_modifiers)
        widgets: list[dict[str, Any]] = [scene_card]

        y_cursor = 144
        for idx, (prop_key, prop_val) in enumerate(list(props.items())[:16]):
            if not isinstance(prop_val, dict):
                continue
            prop_type = str(prop_val.get("type") or "text").lower()
            label = str(prop_val.get("text") or prop_key)
            if prop_type == "slider":
                kind = "bar"
                pmin = float(prop_val.get("min", 0) or 0)
                pmax = float(prop_val.get("max", 100) or 100)
                w_mods = [
                    {
                        "id": f"we-clamp-{idx}",
                        "kind": "clamp",
                        "target_prop": "value",
                        "params": {"min": pmin, "max": pmax},
                        "enabled": True,
                    }
                ]
            elif prop_type == "bool":
                kind = "status"
                pmin, pmax = 0.0, 1.0
                w_mods = []
            else:
                kind = "text"
                pmin, pmax = 0.0, 100.0
                w_mods = []

            prop_widget = make_widget(
                f"we-prop-{prop_key}",
                kind,
                self.format,
                json.dumps({"key": prop_key, "property": prop_val}, sort_keys=True).encode("utf-8"),
                metric=f"wallpaper_engine.{prop_key}",
                label=label,
                domain={"min": pmin, "max": pmax},
                layout={"x": 16, "y": y_cursor, "width": 448, "height": 56},
            )
            if w_mods:
                prop_widget["modifiers"] = w_mods
            widgets.append(prop_widget)
            y_cursor += 68

        assets: list[ImportAsset] = []
        for field_key in ("preview", "file"):
            ref = doc.get(field_key)
            if isinstance(ref, str) and ref.strip():
                assets.append(
                    ImportAsset(
                        path=ref.strip(),
                        data=b"",
                        kind="preview" if field_key == "preview" else "other",
                        mime="image/jpeg" if field_key == "preview" else "application/octet-stream",
                    )
                )

        return ImportResult(
            format=self.format,
            version=self.version,
            raw=data,
            widgets=widgets,
            source_document=make_source_document(
                self.format,
                self.version,
                data,
                parsed=doc,
            ),
            source_capture=make_source_capture(
                self.format,
                self.version,
                data,
                assets=assets,
                opaque=["wallpaper_engine_scripts"],
            ),
            assets=assets,
            warnings=[],
            extensions={
                "shaders": shaders,
                "workshopid": doc.get("workshopid"),
                "type": wp_type,
                "executable": False,
            },
        )
