# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""Shaders and Modifiers schema, validation, numeric evaluator, and REST API."""

from __future__ import annotations

import math
from collections.abc import Mapping
from typing import Any

from fastapi import APIRouter, Body, HTTPException
from pydantic import BaseModel, Field

MODIFIER_KINDS = frozenset(
    {
        "clamp",
        "scale",
        "smooth",
        "quantize",
        "map_range",
        "threshold_color",
        "opacity",
        "blur",
        "glow",
        "drop_shadow",
        "tint",
        "parallax",
        "audio_reactive",
        "pulse",
        "rotate",
    }
)

SHADER_STAGES = frozenset({"background", "fragment", "post_process"})
SHADER_BACKENDS = frozenset({"wgsl", "glsl", "hlsl", "spirv", "builtin"})
RENDER_API_BACKENDS: dict[str, tuple[str, ...]] = {
    "vulkan": ("spirv", "wgsl", "glsl", "hlsl", "builtin"),
    "webgpu": ("wgsl", "spirv", "builtin"),
    "metal": ("wgsl", "glsl", "hlsl", "builtin"),
    "dx12": ("hlsl", "wgsl", "builtin"),
    "webgl": ("glsl", "builtin"),
    "software": ("builtin",),
}
STANDARD_SHADER_UNIFORMS = (
    "time",
    "resolution",
    "audio_level",
    "pointer",
    "delta_time",
    "frame",
)
_UNIFORM_ALIASES: dict[str, str] = {
    "time": "time",
    "itime": "time",
    "u_time": "time",
    "g_time": "time",
    "resolution": "resolution",
    "iresolution": "resolution",
    "u_resolution": "resolution",
    "g_screen": "resolution",
    "audio_level": "audio_level",
    "u_audio_level": "audio_level",
    "iaudio": "audio_level",
    "g_audiospectrum16": "audio_level",
    "pointer": "pointer",
    "imouse": "pointer",
    "u_mouse": "pointer",
    "g_pointerposition": "pointer",
    "delta_time": "delta_time",
    "itimedelta": "delta_time",
    "u_delta_time": "delta_time",
    "frame": "frame",
    "iframe": "frame",
    "u_frame": "frame",
}
SHADER_PRESETS = frozenset(
    {
        "aurora",
        "crt_scanlines",
        "glassmorphism",
        "starfield",
        "audio_spectrum_ring",
        "matrix_rain",
        "water_ripple",
        "vignette",
        "chromatic_aberration",
        "custom",
    }
)

MAX_SHADERS_PER_SCENE = 8
MAX_MODIFIERS_PER_WIDGET = 16
MAX_SHADER_SOURCE_BYTES = 64 * 1024

_NUMERIC_MODIFIER_KINDS = frozenset({"clamp", "scale", "smooth", "quantize", "map_range"})


class EffectValidationError(ValueError):
    """Raised when a shader or modifier specification is invalid."""


def _require_finite_number(value: Any, field: str) -> float:
    if isinstance(value, bool) or not isinstance(value, (int, float)):
        raise EffectValidationError(f"`{field}` must be a number")
    number = float(value)
    if not math.isfinite(number):
        raise EffectValidationError(f"`{field}` must be finite")
    return number


def _check_finite_numbers(value: Any, path: str) -> None:
    if isinstance(value, bool):
        return
    if isinstance(value, (int, float)):
        if not math.isfinite(float(value)):
            raise EffectValidationError(f"`{path}` must be finite")
        return
    if isinstance(value, Mapping):
        for key, item in value.items():
            _check_finite_numbers(item, f"{path}.{key}")
        return
    if isinstance(value, list):
        for idx, item in enumerate(value):
            _check_finite_numbers(item, f"{path}[{idx}]")


def _param(spec: Mapping[str, Any], key: str, default: Any = None) -> Any:
    if key in spec and spec[key] is not None:
        return spec[key]
    params = spec.get("params")
    if isinstance(params, Mapping) and key in params and params[key] is not None:
        return params[key]
    return default


def validate_modifier(spec: Mapping[str, Any]) -> None:
    """Validate a widget modifier specification."""
    if not isinstance(spec, Mapping):
        raise EffectValidationError("modifier spec must be an object")

    kind = spec.get("kind")
    if kind not in MODIFIER_KINDS:
        raise EffectValidationError(f"unknown modifier kind `{kind}`")

    enabled = spec.get("enabled")
    if enabled is not None and not isinstance(enabled, bool):
        raise EffectValidationError("modifier `enabled` must be a boolean")

    params = spec.get("params")
    if params is not None and not isinstance(params, Mapping):
        raise EffectValidationError("modifier `params` must be an object")

    _check_finite_numbers(spec, f"modifier({kind})")

    if kind == "clamp":
        lo = _param(spec, "min")
        hi = _param(spec, "max")
        lo_val = _require_finite_number(lo, "min") if lo is not None else None
        hi_val = _require_finite_number(hi, "max") if hi is not None else None
        if lo_val is not None and hi_val is not None and lo_val > hi_val:
            raise EffectValidationError("`clamp` min must be <= max")
    elif kind == "scale":
        factor = _param(spec, "factor")
        if factor is not None:
            _require_finite_number(factor, "factor")
        offset = _param(spec, "offset")
        if offset is not None:
            _require_finite_number(offset, "offset")
    elif kind == "smooth":
        alpha = _param(spec, "alpha", _param(spec, "factor"))
        if alpha is not None:
            alpha_val = _require_finite_number(alpha, "alpha")
            if not 0.0 <= alpha_val <= 1.0:
                raise EffectValidationError("`smooth` alpha must be between 0 and 1")
    elif kind == "quantize":
        step = _param(spec, "step")
        if step is not None:
            step_val = _require_finite_number(step, "step")
            if step_val <= 0.0:
                raise EffectValidationError("`quantize` step must be > 0")
    elif kind == "map_range":
        in_min = _param(spec, "in_min")
        in_max = _param(spec, "in_max")
        out_min = _param(spec, "out_min")
        out_max = _param(spec, "out_max")
        in_min_val = _require_finite_number(in_min, "in_min") if in_min is not None else None
        in_max_val = _require_finite_number(in_max, "in_max") if in_max is not None else None
        if out_min is not None:
            _require_finite_number(out_min, "out_min")
        if out_max is not None:
            _require_finite_number(out_max, "out_max")
        if in_min_val is not None and in_max_val is not None and in_min_val == in_max_val:
            raise EffectValidationError("`map_range` in_min and in_max must differ")


def validate_shader(spec: Mapping[str, Any]) -> None:
    """Validate a scene or widget shader specification."""
    if not isinstance(spec, Mapping):
        raise EffectValidationError("shader spec must be an object")

    preset = spec.get("preset")
    if preset not in SHADER_PRESETS:
        raise EffectValidationError(f"unknown shader preset `{preset}`")

    if "stage" in spec and spec["stage"] not in SHADER_STAGES:
        raise EffectValidationError(f"unknown shader stage `{spec['stage']}`")

    if "backend" in spec and spec["backend"] not in SHADER_BACKENDS:
        raise EffectValidationError(f"unknown shader backend `{spec['backend']}`")

    fallback_preset = spec.get("fallback_preset")
    if fallback_preset is not None:
        if fallback_preset not in SHADER_PRESETS or fallback_preset == "custom":
            raise EffectValidationError(
                f"shader `fallback_preset` must be a built-in preset, got `{fallback_preset}`"
            )

    enabled = spec.get("enabled")
    if enabled is not None and not isinstance(enabled, bool):
        raise EffectValidationError("shader `enabled` must be a boolean")

    uniforms = spec.get("uniforms")
    if uniforms is not None and not isinstance(uniforms, Mapping):
        raise EffectValidationError("shader `uniforms` must be an object")

    _check_finite_numbers(spec, f"shader({preset})")

    source = spec.get("source")
    if source is not None:
        if not isinstance(source, str):
            raise EffectValidationError("shader `source` must be a string")
        if len(source.encode("utf-8")) > MAX_SHADER_SOURCE_BYTES:
            raise EffectValidationError(
                f"shader `source` exceeds maximum of {MAX_SHADER_SOURCE_BYTES} bytes"
            )

    if preset == "custom" and (not isinstance(source, str) or not source.strip()):
        raise EffectValidationError("custom shader requires non-empty `source`")


def normalize_shader_uniforms(uniforms: Mapping[str, Any] | list[dict[str, Any]]) -> Any:
    """Normalize ShaderToy / Wallpaper Engine uniform names to Ozma canonical names."""
    if isinstance(uniforms, Mapping):
        normalized: dict[str, Any] = {}
        for key, value in uniforms.items():
            canonical = _UNIFORM_ALIASES.get(str(key).strip().lower(), str(key))
            normalized[canonical] = value
        return normalized

    normalized_list: list[dict[str, Any]] = []
    for item in uniforms:
        entry = dict(item)
        raw_name = str(entry.get("name") or "")
        canonical = _UNIFORM_ALIASES.get(raw_name.strip().lower())
        if canonical:
            entry["name"] = canonical
        normalized_list.append(entry)
    return normalized_list


def transpile_hlsl_fragment_to_wgsl(source: str) -> str:
    """Translate common HLSL fragment expressions/uniforms into WGSL-compatible form."""
    if not isinstance(source, str) or not source.strip():
        raise EffectValidationError("HLSL source must be a non-empty string")
    if len(source.encode("utf-8")) > MAX_SHADER_SOURCE_BYTES:
        raise EffectValidationError(
            f"shader `source` exceeds maximum of {MAX_SHADER_SOURCE_BYTES} bytes"
        )

    import re

    translated = source
    replacements = (
        (r"\bfloat4\b", "vec4<f32>"),
        (r"\bfloat3\b", "vec3<f32>"),
        (r"\bfloat2\b", "vec2<f32>"),
        (r"\bfloat\b", "f32"),
        (r"\blerp\s*\(", "mix("),
        (r"\bfrac\s*\(", "fract("),
        (r"\bddx\s*\(", "dpdx("),
        (r"\bddy\s*\(", "dpdy("),
        (r"\batan2\s*\(", "atan2("),
        (r"\bsaturate\s*\(([^()]+)\)", r"clamp(\1, 0.0, 1.0)"),
        (r"\bmul\s*\(\s*([^,()]+)\s*,\s*([^()]+)\s*\)", r"(\1 * \2)"),
    )
    for pattern, repl in replacements:
        translated = re.sub(pattern, repl, translated)

    for alias, canonical in _UNIFORM_ALIASES.items():
        if alias != canonical:
            translated = re.sub(rf"\b{re.escape(alias)}\b", canonical, translated, flags=re.IGNORECASE)

    return (
        "// Transpiled from HLSL to WGSL (Ozma compatibility layer)\n"
        "struct OzmaUniforms {\n"
        "  time: f32,\n"
        "  delta_time: f32,\n"
        "  audio_level: f32,\n"
        "  frame: u32,\n"
        "  resolution: vec2<f32>,\n"
        "  pointer: vec4<f32>,\n"
        "};\n"
        "@group(0) @binding(0) var<uniform> ozma: OzmaUniforms;\n\n"
        + translated
    )


def resolve_shader_for_api(spec: Mapping[str, Any], api: str = "vulkan") -> dict[str, Any]:
    """Resolve a shader spec for ``api`` (`vulkan`, `webgpu`, `webgl`, `metal`, `dx12`, `software`)."""
    validate_shader(spec)
    api_key = str(api).strip().lower()
    if api_key not in RENDER_API_BACKENDS:
        raise EffectValidationError(f"unknown render graphics api `{api}`")

    supported = RENDER_API_BACKENDS[api_key]
    backend = str(spec.get("backend") or "builtin")
    preset = str(spec.get("preset") or "aurora")
    fallback = spec.get("fallback_preset") or ("aurora" if preset == "custom" else preset)

    if backend in supported:
        resolved: dict[str, Any] = {
            "api": api_key,
            "mode": "native",
            "backend": backend,
            "preset": preset,
        }
        if backend == "hlsl" and api_key in {"vulkan", "webgpu", "metal"} and spec.get("source"):
            resolved["transpiled_backend"] = "wgsl"
            resolved["transpiled_source"] = transpile_hlsl_fragment_to_wgsl(str(spec["source"]))
        return resolved

    return {
        "api": api_key,
        "mode": "fallback_builtin",
        "backend": "builtin",
        "preset": fallback,
    }


def evaluate_numeric_modifiers(
    value: float,
    modifiers: list[dict[str, Any]],
    *,
    prev: float | None = None,
) -> float:
    """Evaluate a chain of numeric modifiers on ``value``."""
    current = _require_finite_number(value, "value")
    prev_val = _require_finite_number(prev, "prev") if prev is not None else None

    for mod in modifiers:
        validate_modifier(mod)
        if mod.get("enabled") is False:
            continue
        kind = mod["kind"]
        if kind not in _NUMERIC_MODIFIER_KINDS:
            continue

        if kind == "clamp":
            lo = _param(mod, "min")
            hi = _param(mod, "max")
            if lo is not None:
                current = max(current, float(lo))
            if hi is not None:
                current = min(current, float(hi))
        elif kind == "scale":
            factor = float(_param(mod, "factor", 1.0))
            offset = float(_param(mod, "offset", 0.0))
            current = current * factor + offset
        elif kind == "smooth":
            if prev_val is not None:
                alpha = float(_param(mod, "alpha", _param(mod, "factor", 0.5)))
                current = alpha * current + (1.0 - alpha) * prev_val
        elif kind == "quantize":
            step = float(_param(mod, "step", 1.0))
            current = round(current / step) * step
        elif kind == "map_range":
            in_min = float(_param(mod, "in_min", 0.0))
            in_max = float(_param(mod, "in_max", 1.0))
            out_min = float(_param(mod, "out_min", 0.0))
            out_max = float(_param(mod, "out_max", 1.0))
            if in_min == in_max:
                raise EffectValidationError("`map_range` in_min and in_max must differ")
            t = (current - in_min) / (in_max - in_min)
            if bool(_param(mod, "clamp", False)):
                t = max(0.0, min(1.0, t))
            current = out_min + t * (out_max - out_min)

    return _require_finite_number(current, "result")


class _ValidateEffectsRequest(BaseModel):
    shaders: list[dict[str, Any]] = Field(default_factory=list)
    modifiers: list[dict[str, Any]] = Field(default_factory=list)


class _EvaluateModifiersRequest(BaseModel):
    value: float
    prev: float | None = None
    modifiers: list[dict[str, Any]] = Field(default_factory=list)


def build_shaders_router() -> APIRouter:
    """Build FastAPI router for display shaders and modifiers (`/api/v1/display/effects/*`)."""
    router = APIRouter(prefix="/api/v1/display/effects", tags=["display-effects"])

    @router.get("/presets")
    def get_presets() -> dict[str, Any]:
        return {
            "modifier_kinds": sorted(MODIFIER_KINDS),
            "shader_stages": sorted(SHADER_STAGES),
            "shader_backends": sorted(SHADER_BACKENDS),
            "shader_presets": sorted(SHADER_PRESETS),
            "render_apis": {api: list(backends) for api, backends in RENDER_API_BACKENDS.items()},
            "standard_uniforms": list(STANDARD_SHADER_UNIFORMS),
            "limits": {
                "max_shaders_per_scene": MAX_SHADERS_PER_SCENE,
                "max_modifiers_per_widget": MAX_MODIFIERS_PER_WIDGET,
                "max_shader_source_bytes": MAX_SHADER_SOURCE_BYTES,
            },
        }

    @router.post("/validate")
    def validate_effects(payload: _ValidateEffectsRequest = Body(...)) -> dict[str, Any]:
        try:
            if len(payload.shaders) > MAX_SHADERS_PER_SCENE:
                raise EffectValidationError(
                    f"`shaders` exceeds maximum of {MAX_SHADERS_PER_SCENE}"
                )
            if len(payload.modifiers) > MAX_MODIFIERS_PER_WIDGET:
                raise EffectValidationError(
                    f"`modifiers` exceeds maximum of {MAX_MODIFIERS_PER_WIDGET}"
                )
            for shader in payload.shaders:
                validate_shader(shader)
            for modifier in payload.modifiers:
                validate_modifier(modifier)
        except EffectValidationError as err:
            raise HTTPException(status_code=422, detail=str(err)) from err
        return {
            "valid": True,
            "shaders_count": len(payload.shaders),
            "modifiers_count": len(payload.modifiers),
        }

    @router.post("/evaluate")
    def evaluate_effects(payload: _EvaluateModifiersRequest = Body(...)) -> dict[str, Any]:
        try:
            result = evaluate_numeric_modifiers(
                payload.value,
                payload.modifiers,
                prev=payload.prev,
            )
        except EffectValidationError as err:
            raise HTTPException(status_code=422, detail=str(err)) from err
        return {"value": result}

    return router
