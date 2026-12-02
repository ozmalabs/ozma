# SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
"""Unit tests for Shaders and Modifiers schema, validation, evaluator, and REST API."""

from __future__ import annotations

import math
import sys
from pathlib import Path

import pytest
from fastapi import FastAPI
from fastapi.testclient import TestClient

_CONTROLLER_DIR = str(Path(__file__).resolve().parents[3] / "controller")
if _CONTROLLER_DIR not in sys.path:
    sys.path.insert(0, _CONTROLLER_DIR)

from display_ir import DisplayIrError, validate_ir  # noqa: E402
from shaders_modifiers import (  # noqa: E402
    MAX_MODIFIERS_PER_WIDGET,
    MAX_SHADER_SOURCE_BYTES,
    MAX_SHADERS_PER_SCENE,
    MODIFIER_KINDS,
    SHADER_BACKENDS,
    SHADER_PRESETS,
    SHADER_STAGES,
    EffectValidationError,
    build_shaders_router,
    evaluate_numeric_modifiers,
    validate_modifier,
    validate_shader,
)


def _minimal_ir() -> dict:
    return {
        "id": "cpu-gauge",
        "kind": "gauge",
        "binding": {"metric": "cpu.usage"},
        "source": {
            "format": "ozma_display_definition",
            "source_hash": "0" * 64,
        },
    }


def test_constants_and_limits() -> None:
    assert {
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
    } == set(MODIFIER_KINDS)
    assert {"background", "fragment", "post_process"} == set(SHADER_STAGES)
    assert {"wgsl", "glsl", "hlsl", "spirv", "builtin"} == set(SHADER_BACKENDS)
    assert {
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
    } == set(SHADER_PRESETS)
    assert MAX_SHADERS_PER_SCENE == 8
    assert MAX_MODIFIERS_PER_WIDGET == 16
    assert MAX_SHADER_SOURCE_BYTES == 64 * 1024


def test_validate_modifier_valid_and_errors() -> None:
    validate_modifier({"kind": "clamp", "min": 0.0, "max": 100.0})
    validate_modifier({"kind": "blur", "params": {"radius": 8.0}})
    validate_modifier({"kind": "glow", "enabled": True})

    with pytest.raises(EffectValidationError, match="unknown modifier kind"):
        validate_modifier({"kind": "nonexistent"})

    with pytest.raises(EffectValidationError, match="finite"):
        validate_modifier({"kind": "scale", "factor": math.nan})

    with pytest.raises(EffectValidationError, match="finite"):
        validate_modifier({"kind": "opacity", "params": {"alpha": math.inf}})

    with pytest.raises(EffectValidationError, match="min must be <= max"):
        validate_modifier({"kind": "clamp", "min": 10.0, "max": 5.0})

    with pytest.raises(EffectValidationError, match="between 0 and 1"):
        validate_modifier({"kind": "smooth", "alpha": 1.5})

    with pytest.raises(EffectValidationError, match="> 0"):
        validate_modifier({"kind": "quantize", "step": 0.0})

    with pytest.raises(EffectValidationError, match="must differ"):
        validate_modifier({"kind": "map_range", "in_min": 5.0, "in_max": 5.0})


def test_validate_shader_valid_and_rejection() -> None:
    validate_shader({"preset": "aurora", "stage": "background", "backend": "builtin"})
    validate_shader(
        {
            "preset": "custom",
            "stage": "fragment",
            "backend": "wgsl",
            "source": "@fragment fn main() -> @location(0) vec4<f32> { return vec4(1.0); }",
            "uniforms": {"intensity": 0.8},
        }
    )

    with pytest.raises(EffectValidationError, match="unknown shader preset"):
        validate_shader({"preset": "lava_lamp"})

    with pytest.raises(EffectValidationError, match="unknown shader stage"):
        validate_shader({"preset": "aurora", "stage": "vertex"})

    with pytest.raises(EffectValidationError, match="unknown shader backend"):
        validate_shader({"preset": "aurora", "backend": "metal_sl"})

    with pytest.raises(EffectValidationError, match="fallback_preset"):
        validate_shader({"preset": "aurora", "backend": "spirv", "fallback_preset": "custom"})

    with pytest.raises(EffectValidationError, match="non-empty"):
        validate_shader({"preset": "custom", "source": "   "})

    with pytest.raises(EffectValidationError, match="non-empty"):
        validate_shader({"preset": "custom"})

    oversized = "a" * (MAX_SHADER_SOURCE_BYTES + 1)
    with pytest.raises(EffectValidationError, match="exceeds maximum"):
        validate_shader({"preset": "custom", "source": oversized})

    with pytest.raises(EffectValidationError, match="finite"):
        validate_shader({"preset": "vignette", "uniforms": {"radius": math.inf}})


def test_evaluate_numeric_modifiers_pipeline() -> None:
    assert evaluate_numeric_modifiers(150.0, [{"kind": "clamp", "min": 0.0, "max": 100.0}]) == 100.0
    assert evaluate_numeric_modifiers(10.0, [{"kind": "scale", "factor": 2.5, "offset": 5.0}]) == 30.0
    assert evaluate_numeric_modifiers(10.0, [{"kind": "smooth", "alpha": 0.25}], prev=None) == 10.0
    assert evaluate_numeric_modifiers(10.0, [{"kind": "smooth", "alpha": 0.25}], prev=2.0) == 4.0
    assert evaluate_numeric_modifiers(3.7, [{"kind": "quantize", "step": 0.5}]) == 3.5
    assert (
        evaluate_numeric_modifiers(
            50.0,
            [{"kind": "map_range", "in_min": 0.0, "in_max": 100.0, "out_min": 0.0, "out_max": 1.0}],
        )
        == 0.5
    )

    # Chained pipeline with disabled modifier and visual passthrough
    result = evaluate_numeric_modifiers(
        25.0,
        [
            {"kind": "map_range", "in_min": 0.0, "in_max": 100.0, "out_min": 0.0, "out_max": 10.0},
            {"kind": "scale", "factor": 2.0},
            {"kind": "scale", "factor": 99.0, "enabled": False},
            {"kind": "glow", "intensity": 0.5},
            {"kind": "quantize", "step": 1.0},
            {"kind": "clamp", "min": 0.0, "max": 4.0},
        ],
    )
    assert result == 4.0


def test_display_ir_validate_ir_with_shaders_and_modifiers() -> None:
    ir = _minimal_ir()
    ir["shaders"] = [{"preset": "crt_scanlines", "stage": "post_process", "backend": "glsl"}]
    ir["modifiers"] = [
        {"kind": "clamp", "min": 0.0, "max": 100.0},
        {"kind": "glow", "intensity": 0.4},
    ]
    validate_ir(ir)

    too_many_shaders = _minimal_ir()
    too_many_shaders["shaders"] = [{"preset": "aurora"}] * (MAX_SHADERS_PER_SCENE + 1)
    with pytest.raises(DisplayIrError, match="exceeds maximum"):
        validate_ir(too_many_shaders)

    too_many_modifiers = _minimal_ir()
    too_many_modifiers["modifiers"] = [{"kind": "opacity", "value": 0.5}] * (
        MAX_MODIFIERS_PER_WIDGET + 1
    )
    with pytest.raises(DisplayIrError, match="exceeds maximum"):
        validate_ir(too_many_modifiers)

    bad_shader_ir = _minimal_ir()
    bad_shader_ir["shaders"] = [{"preset": "custom", "source": ""}]
    with pytest.raises(DisplayIrError, match="non-empty"):
        validate_ir(bad_shader_ir)

    bad_mod_ir = _minimal_ir()
    bad_mod_ir["modifiers"] = [{"kind": "unknown_mod"}]
    with pytest.raises(DisplayIrError, match="unknown modifier kind"):
        validate_ir(bad_mod_ir)


def test_shaders_rest_api_endpoints() -> None:
    app = FastAPI()
    app.include_router(build_shaders_router())
    client = TestClient(app)

    presets_resp = client.get("/api/v1/display/effects/presets")
    assert presets_resp.status_code == 200
    presets_body = presets_resp.json()
    assert set(presets_body["modifier_kinds"]) == set(MODIFIER_KINDS)
    assert set(presets_body["shader_stages"]) == set(SHADER_STAGES)
    assert set(presets_body["shader_backends"]) == set(SHADER_BACKENDS)
    assert set(presets_body["shader_presets"]) == set(SHADER_PRESETS)

    valid_resp = client.post(
        "/api/v1/display/effects/validate",
        json={
            "shaders": [{"preset": "starfield", "stage": "background"}],
            "modifiers": [{"kind": "clamp", "min": 0.0, "max": 1.0}],
        },
    )
    assert valid_resp.status_code == 200
    assert valid_resp.json() == {"valid": True, "shaders_count": 1, "modifiers_count": 1}

    invalid_resp = client.post(
        "/api/v1/display/effects/validate",
        json={"shaders": [{"preset": "custom", "source": ""}]},
    )
    assert invalid_resp.status_code == 422

    over_limit_resp = client.post(
        "/api/v1/display/effects/validate",
        json={"shaders": [{"preset": "aurora"}] * (MAX_SHADERS_PER_SCENE + 1)},
    )
    assert over_limit_resp.status_code == 422

    eval_resp = client.post(
        "/api/v1/display/effects/evaluate",
        json={
            "value": 80.0,
            "prev": 40.0,
            "modifiers": [
                {"kind": "smooth", "alpha": 0.5},
                {"kind": "scale", "factor": 0.5},
            ],
        },
    )
    assert eval_resp.status_code == 200
    assert eval_resp.json() == {"value": 30.0}

    eval_bad_resp = client.post(
        "/api/v1/display/effects/evaluate",
        json={"value": 10.0, "modifiers": [{"kind": "nope"}]},
    )
    assert eval_bad_resp.status_code == 422


def test_spirv_hlsl_vulkan_resolution_and_uniform_normalization() -> None:
    from shaders_modifiers import (
        normalize_shader_uniforms,
        resolve_shader_for_api,
        transpile_hlsl_fragment_to_wgsl,
    )

    spirv_spec = {
        "preset": "custom",
        "backend": "spirv",
        "fallback_preset": "water_ripple",
        "source": "base64:AGFzc2VtYmx5",
    }
    assert resolve_shader_for_api(spirv_spec, "vulkan")["mode"] == "native"
    webgl_fallback = resolve_shader_for_api(spirv_spec, "webgl")
    assert webgl_fallback["mode"] == "fallback_builtin"
    assert webgl_fallback["backend"] == "builtin"
    assert webgl_fallback["preset"] == "water_ripple"

    hlsl_src = "float4 main(float2 uv) : SV_Target { return float4(lerp(uv, float2(1.0, 1.0), saturate(iTime)), 0.0, 1.0); }"
    wgsl_out = transpile_hlsl_fragment_to_wgsl(hlsl_src)
    assert "vec4<f32>" in wgsl_out
    assert "mix(" in wgsl_out
    assert "clamp(" in wgsl_out
    assert "ozma: OzmaUniforms" in wgsl_out

    hlsl_resolved = resolve_shader_for_api(
        {"preset": "custom", "backend": "hlsl", "fallback_preset": "aurora", "source": hlsl_src},
        "vulkan",
    )
    assert hlsl_resolved["mode"] == "native"
    assert hlsl_resolved["transpiled_backend"] == "wgsl"

    norm = normalize_shader_uniforms({"iTime": 1.5, "g_Screen": [1920, 1080], "g_AudioSpectrum16": 0.8})
    assert norm == {"time": 1.5, "resolution": [1920, 1080], "audio_level": 0.8}
