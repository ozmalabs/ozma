// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException

use std::collections::BTreeMap;

use ozma_display_ir::{
    apply_numeric_modifier, canonical_uniform_name, validate_scene_shaders,
    validate_widget_modifiers, IrError, ModifierKind, ModifierSpec, RenderGraphicsApi,
    ResolvedShaderTarget, ShaderBackend, ShaderPreset, ShaderSpec, ShaderStage, ShaderUniform,
    ShaderUniformKind, ShaderUniformValue, MAX_MODIFIERS_PER_WIDGET, MAX_SHADERS_PER_SCENE,
    MAX_SHADER_SOURCE_BYTES,
};
use serde_json::{json, Value};

fn make_modifier(id: &str, kind: ModifierKind, target_prop: &str, params: Value) -> ModifierSpec {
    let map = params
        .as_object()
        .expect("params object")
        .iter()
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect::<BTreeMap<String, Value>>();
    ModifierSpec {
        id: id.to_owned(),
        kind,
        target_prop: target_prop.to_owned(),
        params: map,
        enabled: true,
    }
}

#[test]
fn numeric_modifiers_apply_expected_math() {
    let clamp = make_modifier(
        "m_clamp",
        ModifierKind::Clamp,
        "value",
        json!({ "min": 0.0, "max": 100.0 }),
    );
    clamp.validate().expect("valid clamp");
    assert_eq!(apply_numeric_modifier(-12.5, None, &clamp), 0.0);
    assert_eq!(apply_numeric_modifier(42.5, None, &clamp), 42.5);
    assert_eq!(apply_numeric_modifier(150.0, None, &clamp), 100.0);

    let scale = make_modifier(
        "m_scale",
        ModifierKind::Scale,
        "value",
        json!({ "factor": 1.8, "offset": 32.0 }),
    );
    scale.validate().expect("valid scale");
    assert!((apply_numeric_modifier(100.0, None, &scale) - 212.0).abs() < 1e-9);

    let map_range = make_modifier(
        "m_map",
        ModifierKind::MapRange,
        "u_heat",
        json!({ "in_min": 20.0, "in_max": 100.0, "out_min": 0.0, "out_max": 1.0, "clamp": true }),
    );
    map_range.validate().expect("valid map_range");
    assert!((apply_numeric_modifier(60.0, None, &map_range) - 0.5).abs() < 1e-9);
    assert!((apply_numeric_modifier(10.0, None, &map_range) - 0.0).abs() < 1e-9);
    assert!((apply_numeric_modifier(120.0, None, &map_range) - 1.0).abs() < 1e-9);

    let smooth = make_modifier(
        "m_smooth",
        ModifierKind::Smooth,
        "value",
        json!({ "alpha": 0.25 }),
    );
    smooth.validate().expect("valid smooth");
    assert_eq!(apply_numeric_modifier(80.0, None, &smooth), 80.0);
    assert!((apply_numeric_modifier(80.0, Some(40.0), &smooth) - 50.0).abs() < 1e-9);

    let quantize = make_modifier(
        "m_quantize",
        ModifierKind::Quantize,
        "value",
        json!({ "step": 5.0 }),
    );
    quantize.validate().expect("valid quantize");
    assert_eq!(apply_numeric_modifier(47.6, None, &quantize), 50.0);
    assert_eq!(apply_numeric_modifier(47.4, None, &quantize), 45.0);

    let mut disabled = scale.clone();
    disabled.enabled = false;
    assert_eq!(apply_numeric_modifier(100.0, None, &disabled), 100.0);

    let glow = make_modifier(
        "m_glow",
        ModifierKind::Glow,
        "style.glow",
        json!({ "radius": 8.0 }),
    );
    glow.validate().expect("valid glow");
    assert_eq!(apply_numeric_modifier(55.0, None, &glow), 55.0);
}

#[test]
fn modifier_validation_rejects_invalid_bounds() {
    let bad_clamp = make_modifier(
        "bad_clamp",
        ModifierKind::Clamp,
        "value",
        json!({ "min": 10.0, "max": 5.0 }),
    );
    assert!(matches!(
        bad_clamp.validate(),
        Err(IrError::InvalidValue { .. })
    ));

    let bad_smooth = make_modifier(
        "bad_smooth",
        ModifierKind::Smooth,
        "value",
        json!({ "alpha": 1.5 }),
    );
    assert!(matches!(
        bad_smooth.validate(),
        Err(IrError::InvalidValue { .. })
    ));

    let bad_quantize = make_modifier(
        "bad_quantize",
        ModifierKind::Quantize,
        "value",
        json!({ "step": 0.0 }),
    );
    assert!(matches!(
        bad_quantize.validate(),
        Err(IrError::InvalidValue { .. })
    ));

    let bad_map = make_modifier(
        "bad_map",
        ModifierKind::MapRange,
        "value",
        json!({ "in_min": 50.0, "in_max": 50.0, "out_min": 0.0, "out_max": 1.0 }),
    );
    assert!(matches!(
        bad_map.validate(),
        Err(IrError::InvalidValue { .. })
    ));
}

#[test]
fn builtin_and_custom_shaders_validate_and_roundtrip() {
    let builtin = ShaderSpec {
        id: "bg-aurora".to_owned(),
        stage: ShaderStage::Background,
        backend: ShaderBackend::Builtin,
        preset: ShaderPreset::Aurora,
        fallback_preset: None,
        source: None,
        uniforms: vec![
            ShaderUniform {
                name: "u_speed".to_owned(),
                kind: ShaderUniformKind::Float,
                value: ShaderUniformValue::Float(0.65),
                bind_modifier: Some("m_smooth".to_owned()),
            },
            ShaderUniform {
                name: "u_tint".to_owned(),
                kind: ShaderUniformKind::Color,
                value: ShaderUniformValue::Text("#18e0b0".to_owned()),
                bind_modifier: None,
            },
        ],
        modifiers: vec![make_modifier(
            "m_smooth",
            ModifierKind::Smooth,
            "u_speed",
            json!({ "alpha": 0.2 }),
        )],
    };
    builtin.validate().expect("builtin shader validates");

    let encoded = serde_json::to_string(&builtin).expect("serializes");
    let decoded: ShaderSpec = serde_json::from_str(&encoded).expect("deserializes");
    assert_eq!(builtin, decoded);

    let custom = ShaderSpec {
        id: "fx-crt".to_owned(),
        stage: ShaderStage::PostProcess,
        backend: ShaderBackend::Wgsl,
        preset: ShaderPreset::Custom,
        fallback_preset: None,
        source: Some(
            "@fragment fn fs_main() -> @location(0) vec4<f32> { return vec4<f32>(1.0); }"
                .to_owned(),
        ),
        uniforms: vec![ShaderUniform {
            name: "u_resolution".to_owned(),
            kind: ShaderUniformKind::Vec2,
            value: ShaderUniformValue::Vec2([1920.0, 1080.0]),
            bind_modifier: None,
        }],
        modifiers: vec![],
    };
    custom.validate().expect("custom WGSL shader validates");
}

#[test]
fn invalid_and_oversized_shaders_are_rejected() {
    let missing_source = ShaderSpec {
        id: "custom-no-src".to_owned(),
        stage: ShaderStage::Fragment,
        backend: ShaderBackend::Glsl,
        preset: ShaderPreset::Custom,
        fallback_preset: None,
        source: None,
        uniforms: vec![],
        modifiers: vec![],
    };
    assert!(matches!(
        missing_source.validate(),
        Err(IrError::MissingField("shader.source"))
    ));

    let empty_source = ShaderSpec {
        source: Some("   \n\t ".to_owned()),
        ..missing_source.clone()
    };
    assert!(matches!(
        empty_source.validate(),
        Err(IrError::EmptyField("shader.source"))
    ));

    let oversized_source = ShaderSpec {
        source: Some("a".repeat(MAX_SHADER_SOURCE_BYTES + 1)),
        ..missing_source
    };
    assert!(matches!(
        oversized_source.validate(),
        Err(IrError::InvalidValue {
            field: "shader.source",
            ..
        })
    ));

    let nan_uniform = ShaderSpec {
        id: "nan-uniform".to_owned(),
        stage: ShaderStage::Background,
        backend: ShaderBackend::Builtin,
        preset: ShaderPreset::Starfield,
        fallback_preset: None,
        source: None,
        uniforms: vec![ShaderUniform {
            name: "u_drift".to_owned(),
            kind: ShaderUniformKind::Float,
            value: ShaderUniformValue::Float(f64::NAN),
            bind_modifier: None,
        }],
        modifiers: vec![],
    };
    assert!(matches!(
        nan_uniform.validate(),
        Err(IrError::InvalidValue {
            field: "shader.uniforms",
            ..
        })
    ));

    let inf_vec_uniform = ShaderSpec {
        uniforms: vec![ShaderUniform {
            name: "u_dir".to_owned(),
            kind: ShaderUniformKind::Vec2,
            value: ShaderUniformValue::Vec2([1.0, f64::INFINITY]),
            bind_modifier: None,
        }],
        ..nan_uniform
    };
    assert!(matches!(
        inf_vec_uniform.validate(),
        Err(IrError::InvalidValue {
            field: "shader.uniforms",
            ..
        })
    ));

    let too_many_modifiers: Vec<ModifierSpec> = (0..=MAX_MODIFIERS_PER_WIDGET)
        .map(|i| {
            make_modifier(
                &format!("m_{i}"),
                ModifierKind::Scale,
                "value",
                json!({ "factor": 1.0 }),
            )
        })
        .collect();
    assert!(matches!(
        validate_widget_modifiers(&too_many_modifiers),
        Err(IrError::InvalidValue {
            field: "modifiers",
            ..
        })
    ));

    let too_many_shaders: Vec<ShaderSpec> = (0..=MAX_SHADERS_PER_SCENE)
        .map(|i| ShaderSpec {
            id: format!("s_{i}"),
            stage: ShaderStage::Background,
            backend: ShaderBackend::Builtin,
            preset: ShaderPreset::Vignette,
            fallback_preset: None,
            source: None,
            uniforms: vec![],
            modifiers: vec![],
        })
        .collect();
    assert!(matches!(
        validate_scene_shaders(&too_many_shaders),
        Err(IrError::InvalidValue {
            field: "shaders",
            ..
        })
    ));
}

#[test]
fn spirv_hlsl_vulkan_resolution_and_canonical_uniforms() {
    let spirv_shader = ShaderSpec {
        id: "vk-ripple".to_owned(),
        stage: ShaderStage::PostProcess,
        backend: ShaderBackend::Spirv,
        preset: ShaderPreset::Custom,
        fallback_preset: Some(ShaderPreset::WaterRipple),
        source: Some("base64:AGFzc2VtYmx5".to_owned()),
        uniforms: vec![],
        modifiers: vec![],
    };
    spirv_shader.validate().expect("spirv shader validates");
    assert_eq!(
        spirv_shader.resolve_for_api(RenderGraphicsApi::Vulkan),
        ResolvedShaderTarget::Native(ShaderBackend::Spirv)
    );
    assert_eq!(
        spirv_shader.resolve_for_api(RenderGraphicsApi::WebGl),
        ResolvedShaderTarget::FallbackBuiltin(ShaderPreset::WaterRipple)
    );

    let hlsl_shader = ShaderSpec {
        id: "dx-effect".to_owned(),
        stage: ShaderStage::Fragment,
        backend: ShaderBackend::Hlsl,
        preset: ShaderPreset::Custom,
        fallback_preset: Some(ShaderPreset::Aurora),
        source: Some(
            "float4 main(float2 uv : TEXCOORD) : SV_Target { return float4(uv, 0.0, 1.0); }"
                .to_owned(),
        ),
        uniforms: vec![],
        modifiers: vec![],
    };
    hlsl_shader.validate().expect("hlsl shader validates");
    assert_eq!(
        hlsl_shader.resolve_for_api(RenderGraphicsApi::Vulkan),
        ResolvedShaderTarget::Native(ShaderBackend::Hlsl)
    );
    assert_eq!(
        hlsl_shader.resolve_for_api(RenderGraphicsApi::Software),
        ResolvedShaderTarget::FallbackBuiltin(ShaderPreset::Aurora)
    );

    assert_eq!(canonical_uniform_name("iTime"), Some("time"));
    assert_eq!(canonical_uniform_name("g_Screen"), Some("resolution"));
    assert_eq!(
        canonical_uniform_name("g_AudioSpectrum16"),
        Some("audio_level")
    );
    assert_eq!(canonical_uniform_name("iMouse"), Some("pointer"));
    assert_eq!(canonical_uniform_name("unknown_var"), None);
}
