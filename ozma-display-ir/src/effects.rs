// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Shaders and Modifiers IR for Ozma display scenes and widgets.
//!
//! Defines declarative, backend-agnostic effect pipelines:
//! - [`ModifierKind`] and [`ModifierSpec`] for Rainmeter-style data transforms
//!   (`clamp`, `scale`, `smooth`, `quantize`, `map_range`) and visual/reactive
//!   modifiers (`opacity`, `blur`, `glow`, `drop_shadow`, `tint`, `parallax`,
//!   `audio_reactive`, `pulse`, `rotate`, `threshold_color`).
//! - [`ShaderStage`], [`ShaderBackend`], [`ShaderPreset`], [`ShaderUniform`],
//!   and [`ShaderSpec`] for Wallpaper Engine-style background, fragment, and
//!   post-process shader passes with strict resource bounds.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{require_non_empty, require_non_negative, require_unit_interval, IrError, IrResult};

/// Maximum permitted byte length of inline custom shader source (`64 KiB`).
pub const MAX_SHADER_SOURCE_BYTES: usize = 64 * 1024;

/// Maximum number of modifiers attached to a single widget or shader pass.
pub const MAX_MODIFIERS_PER_WIDGET: usize = 16;

/// Maximum number of shader passes attached to a single display scene.
pub const MAX_SHADERS_PER_SCENE: usize = 8;

/// Kind of numeric, visual, or reactive modifier applied to a widget or uniform.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ModifierKind {
    /// Clamp a numeric value to `[min, max]`.
    Clamp,
    /// Multiply a numeric value by `factor` and add `offset`.
    Scale,
    /// Exponential moving average smoothing against the previous sample.
    Smooth,
    /// Snap a numeric value to multiples of `step`.
    Quantize,
    /// Linearly remap a numeric value from `[in_min, in_max]` to `[out_min, out_max]`.
    MapRange,
    /// Map a numeric value across threshold bands to a discrete color.
    ThresholdColor,
    /// Adjust alpha/opacity in `[0.0, 1.0]`.
    Opacity,
    /// Apply Gaussian or box blur with `radius`.
    Blur,
    /// Apply outer/inner glow with `radius` and `color`.
    Glow,
    /// Apply drop shadow with `offset_x`, `offset_y`, `radius`, and `color`.
    DropShadow,
    /// Apply color tint/multiply.
    Tint,
    /// Offset position/UVs based on pointer or tilt input.
    Parallax,
    /// Drive a property or uniform from an audio FFT/RMS band.
    AudioReactive,
    /// Periodic pulsing animation driven by frequency and amplitude.
    Pulse,
    /// Rotate a widget or UV coordinates by an angle in degrees/radians.
    Rotate,
}

fn default_enabled() -> bool {
    true
}

/// Declarative modifier attached to a widget property or shader uniform.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ModifierSpec {
    /// Stable identifier within the owning widget or shader.
    pub id: String,
    /// Modifier operation kind.
    pub kind: ModifierKind,
    /// Target property or uniform name (e.g. `"value"`, `"opacity"`, `"u_intensity"`).
    pub target_prop: String,
    /// Kind-specific parameter map.
    #[serde(default)]
    pub params: BTreeMap<String, Value>,
    /// Whether this modifier is active.
    #[serde(default = "default_enabled")]
    pub enabled: bool,
}

impl ModifierSpec {
    /// Validate identifier, target property, and kind-specific parameter bounds.
    pub fn validate(&self) -> IrResult<()> {
        require_non_empty(&self.id, "modifier.id")?;
        require_non_empty(&self.target_prop, "modifier.target_prop")?;

        for (key, val) in &self.params {
            if let Some(num) = val.as_f64() {
                if !num.is_finite() {
                    return Err(IrError::InvalidValue {
                        field: "modifier.params",
                        message: format!("parameter `{key}` must be finite"),
                    });
                }
            }
        }

        match self.kind {
            ModifierKind::Clamp => {
                if let (Some(min), Some(max)) = (
                    param_f64(&self.params, &["min"]),
                    param_f64(&self.params, &["max"]),
                ) {
                    if min > max {
                        return Err(IrError::InvalidValue {
                            field: "modifier.params",
                            message: format!("clamp `min` ({min}) must be <= `max` ({max})"),
                        });
                    }
                }
            }
            ModifierKind::Smooth => {
                if let Some(alpha) = param_f64(&self.params, &["alpha", "factor", "smoothing"]) {
                    require_unit_interval(alpha, "modifier.params.alpha")?;
                }
            }
            ModifierKind::Quantize => {
                if let Some(step) = param_f64(&self.params, &["step"]) {
                    if !step.is_finite() || step <= 0.0 {
                        return Err(IrError::InvalidValue {
                            field: "modifier.params",
                            message: format!("quantize `step` must be > 0, got {step}"),
                        });
                    }
                }
            }
            ModifierKind::MapRange => {
                if let (Some(in_min), Some(in_max)) = (
                    param_f64(&self.params, &["in_min"]),
                    param_f64(&self.params, &["in_max"]),
                ) {
                    if (in_max - in_min).abs() <= f64::EPSILON {
                        return Err(IrError::InvalidValue {
                            field: "modifier.params",
                            message: format!(
                                "map_range `in_min` ({in_min}) and `in_max` ({in_max}) must differ"
                            ),
                        });
                    }
                }
            }
            ModifierKind::Opacity => {
                if let Some(opacity) = param_f64(&self.params, &["opacity", "value"]) {
                    require_unit_interval(opacity, "modifier.params.opacity")?;
                }
            }
            ModifierKind::Blur | ModifierKind::Glow | ModifierKind::DropShadow => {
                if let Some(radius) = param_f64(&self.params, &["radius"]) {
                    require_non_negative(radius, "modifier.params.radius")?;
                }
            }
            _ => {}
        }

        Ok(())
    }
}

fn param_f64(params: &BTreeMap<String, Value>, keys: &[&str]) -> Option<f64> {
    keys.iter()
        .find_map(|key| params.get(*key).and_then(Value::as_f64))
}

fn param_bool(params: &BTreeMap<String, Value>, keys: &[&str]) -> Option<bool> {
    keys.iter()
        .find_map(|key| params.get(*key).and_then(Value::as_bool))
}

/// Apply a numeric [`ModifierSpec`] (`Clamp`, `Scale`, `Smooth`, `Quantize`,
/// `MapRange`) to `value`.
///
/// Disabled modifiers, non-finite inputs, and non-numeric modifier kinds return
/// `value` unchanged.
pub fn apply_numeric_modifier(value: f64, prev: Option<f64>, spec: &ModifierSpec) -> f64 {
    if !spec.enabled || !value.is_finite() {
        return value;
    }

    match spec.kind {
        ModifierKind::Clamp => {
            let min = param_f64(&spec.params, &["min"]).unwrap_or(f64::NEG_INFINITY);
            let max = param_f64(&spec.params, &["max"]).unwrap_or(f64::INFINITY);
            let (lo, hi) = if min <= max { (min, max) } else { (max, min) };
            value.clamp(lo, hi)
        }
        ModifierKind::Scale => {
            let factor = param_f64(&spec.params, &["factor", "multiplier", "scale"]).unwrap_or(1.0);
            let offset = param_f64(&spec.params, &["offset"]).unwrap_or(0.0);
            value * factor + offset
        }
        ModifierKind::Smooth => {
            let alpha = param_f64(&spec.params, &["alpha", "factor", "smoothing"])
                .unwrap_or(0.5)
                .clamp(0.0, 1.0);
            match prev.filter(|p| p.is_finite()) {
                Some(p) => p + alpha * (value - p),
                None => value,
            }
        }
        ModifierKind::Quantize => {
            let step = param_f64(&spec.params, &["step"]).unwrap_or(1.0);
            if step.is_finite() && step > 0.0 {
                (value / step).round() * step
            } else {
                value
            }
        }
        ModifierKind::MapRange => {
            let in_min = param_f64(&spec.params, &["in_min"]).unwrap_or(0.0);
            let in_max = param_f64(&spec.params, &["in_max"]).unwrap_or(1.0);
            let out_min = param_f64(&spec.params, &["out_min"]).unwrap_or(0.0);
            let out_max = param_f64(&spec.params, &["out_max"]).unwrap_or(1.0);
            let clamp_output = param_bool(&spec.params, &["clamp"]).unwrap_or(false);

            let span = in_max - in_min;
            if span.abs() <= f64::EPSILON {
                return out_min;
            }
            let mut t = (value - in_min) / span;
            if clamp_output {
                t = t.clamp(0.0, 1.0);
            }
            out_min + t * (out_max - out_min)
        }
        _ => value,
    }
}

/// Pipeline stage where a shader executes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ShaderStage {
    /// Full-scene background layer behind all widgets.
    Background,
    /// Per-widget or surface fragment shader pass.
    Fragment,
    /// Full-screen post-processing pass after widget composition.
    PostProcess,
}

/// Target shading language or built-in runtime backend.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ShaderBackend {
    /// WebGPU Shading Language (`.wgsl`).
    Wgsl,
    /// OpenGL / WebGL / Wallpaper Engine GLSL.
    Glsl,
    /// Direct3D / Windows / Wallpaper Engine HLSL.
    Hlsl,
    /// Precompiled SPIR-V binary module (base64 or hex in `source`, for Vulkan / WebGPU).
    Spirv,
    /// Native built-in preset implemented by the target renderer without compiling source.
    Builtin,
}

/// Host graphics API target used to select or compile Ozma shaders.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RenderGraphicsApi {
    /// Native Vulkan (direct SPIR-V or WGSL/GLSL/HLSL via Naga/wgpu).
    Vulkan,
    /// Browser or native WebGPU (`wgpu`).
    WebGpu,
    /// Browser WebGL / OpenGL ES.
    WebGl,
    /// Apple Metal (via `wgpu` / Naga).
    Metal,
    /// Windows Direct3D 12 (via `wgpu` / Naga).
    Dx12,
    /// CPU / embedded software renderer (built-in presets only).
    Software,
}

impl RenderGraphicsApi {
    /// Ordered shader backends supported by this graphics API (most preferred first).
    #[must_use]
    pub const fn preferred_shader_backends(self) -> &'static [ShaderBackend] {
        match self {
            Self::Vulkan => &[
                ShaderBackend::Spirv,
                ShaderBackend::Wgsl,
                ShaderBackend::Glsl,
                ShaderBackend::Hlsl,
                ShaderBackend::Builtin,
            ],
            Self::WebGpu => &[
                ShaderBackend::Wgsl,
                ShaderBackend::Spirv,
                ShaderBackend::Builtin,
            ],
            Self::Metal => &[
                ShaderBackend::Wgsl,
                ShaderBackend::Glsl,
                ShaderBackend::Hlsl,
                ShaderBackend::Builtin,
            ],
            Self::Dx12 => &[
                ShaderBackend::Hlsl,
                ShaderBackend::Wgsl,
                ShaderBackend::Builtin,
            ],
            Self::WebGl => &[ShaderBackend::Glsl, ShaderBackend::Builtin],
            Self::Software => &[ShaderBackend::Builtin],
        }
    }

    /// Return `true` if `backend` can run on this graphics API (natively or via Naga/wgpu).
    #[must_use]
    pub fn supports_backend(self, backend: ShaderBackend) -> bool {
        self.preferred_shader_backends().contains(&backend)
    }
}

/// Canonical Ozma shader uniform names shared across ShaderToy, Wallpaper Engine, and WGSL/GLSL/HLSL.
pub const STANDARD_SHADER_UNIFORMS: &[&str] = &[
    "time",
    "resolution",
    "audio_level",
    "pointer",
    "delta_time",
    "frame",
];

/// Map ShaderToy / Wallpaper Engine uniform aliases to Ozma's canonical uniform name.
#[must_use]
pub fn canonical_uniform_name(name: &str) -> Option<&'static str> {
    match name.trim().to_ascii_lowercase().as_str() {
        "time" | "itime" | "u_time" | "g_time" => Some("time"),
        "resolution" | "iresolution" | "u_resolution" | "g_screen" => Some("resolution"),
        "audio_level" | "u_audio_level" | "iaudio" | "g_audiospectrum16" => Some("audio_level"),
        "pointer" | "imouse" | "u_mouse" | "g_pointerposition" => Some("pointer"),
        "delta_time" | "itimedelta" | "u_delta_time" => Some("delta_time"),
        "frame" | "iframe" | "u_frame" => Some("frame"),
        _ => None,
    }
}

/// Built-in shader presets or `Custom` user-provided source.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ShaderPreset {
    /// Flowing aurora borealis gradient ribbons.
    Aurora,
    /// Retro CRT scanlines and phosphor mask.
    CrtScanlines,
    /// Frosted glass blur + specular border highlight.
    Glassmorphism,
    /// Procedural parallax starfield.
    Starfield,
    /// Circular audio spectrum visualizer ring.
    AudioSpectrumRing,
    /// Falling glyph/matrix rain columns.
    MatrixRain,
    /// Interactive or periodic water ripple distortion.
    WaterRipple,
    /// Edge darkening vignette post-process.
    Vignette,
    /// RGB channel separation post-process.
    ChromaticAberration,
    /// Custom inline shader source in `ShaderSpec::source`.
    Custom,
}

/// Type tag for a [`ShaderUniform`] value.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ShaderUniformKind {
    /// 32/64-bit scalar float.
    Float,
    /// 2-component float vector.
    Vec2,
    /// 3-component float vector.
    Vec3,
    /// 4-component float vector.
    Vec4,
    /// Hex or CSS color string, or RGBA float4.
    Color,
    /// Signed integer scalar.
    Int,
    /// Boolean flag.
    Bool,
}

/// Typed value carried by a [`ShaderUniform`].
///
/// Serialized untagged. Deserialization is written by hand: a derived
/// untagged enum buffers its input, and with serde_json
/// `arbitrary_precision` (enabled workspace-wide) buffered floats arrive as
/// maps and match no variant.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(untagged)]
pub enum ShaderUniformValue {
    /// Boolean uniform.
    Bool(bool),
    /// Integer uniform.
    Int(i64),
    /// Scalar floating-point uniform.
    Float(f64),
    /// 2-component vector uniform.
    Vec2([f64; 2]),
    /// 3-component vector uniform.
    Vec3([f64; 3]),
    /// 4-component vector uniform.
    Vec4([f64; 4]),
    /// String / color uniform.
    Text(String),
}

impl<'de> Deserialize<'de> for ShaderUniformValue {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        fn vector<const N: usize>(items: &[Value]) -> Option<[f64; N]> {
            let mut out = [0.0; N];
            for (slot, item) in out.iter_mut().zip(items) {
                *slot = item.as_f64()?;
            }
            Some(out)
        }
        // Same variant order as the untagged derive: bool, i64, f64,
        // vec2..vec4, string.
        let value = Value::deserialize(deserializer)?;
        let parsed = match &value {
            Value::Bool(b) => Some(Self::Bool(*b)),
            Value::Number(n) => n
                .as_i64()
                .map(Self::Int)
                .or_else(|| n.as_f64().map(Self::Float)),
            Value::Array(items) => match items.len() {
                2 => vector(items).map(Self::Vec2),
                3 => vector(items).map(Self::Vec3),
                4 => vector(items).map(Self::Vec4),
                _ => None,
            },
            Value::String(text) => Some(Self::Text(text.clone())),
            Value::Null | Value::Object(_) => None,
        };
        parsed.ok_or_else(|| {
            serde::de::Error::custom(
                "data did not match any variant of untagged enum ShaderUniformValue",
            )
        })
    }
}

impl ShaderUniformValue {
    /// Verify all floating-point components are finite.
    fn ensure_finite(&self, uniform_name: &str) -> IrResult<()> {
        let all_finite = match self {
            Self::Float(v) => v.is_finite(),
            Self::Vec2(vs) => vs.iter().all(|v| v.is_finite()),
            Self::Vec3(vs) => vs.iter().all(|v| v.is_finite()),
            Self::Vec4(vs) => vs.iter().all(|v| v.is_finite()),
            Self::Bool(_) | Self::Int(_) | Self::Text(_) => true,
        };
        if !all_finite {
            return Err(IrError::InvalidValue {
                field: "shader.uniforms",
                message: format!("uniform `{uniform_name}` contains non-finite number"),
            });
        }
        Ok(())
    }
}

/// Uniform input bound to a [`ShaderSpec`], optionally driven by a [`ModifierSpec`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ShaderUniform {
    /// Uniform symbol name (e.g. `"u_time"`, `"u_intensity"`).
    pub name: String,
    /// Expected uniform type.
    pub kind: ShaderUniformKind,
    /// Default or current uniform value.
    pub value: ShaderUniformValue,
    /// Optional modifier id whose output drives this uniform.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bind_modifier: Option<String>,
}

impl ShaderUniform {
    /// Validate uniform name, finite numeric components, and kind/value compatibility.
    pub fn validate(&self) -> IrResult<()> {
        require_non_empty(&self.name, "shader.uniform.name")?;
        self.value.ensure_finite(&self.name)?;

        if let Some(ref modifier_id) = self.bind_modifier {
            require_non_empty(modifier_id, "shader.uniform.bind_modifier")?;
        }

        let compatible = matches!(
            (&self.kind, &self.value),
            (
                ShaderUniformKind::Float,
                ShaderUniformValue::Float(_) | ShaderUniformValue::Int(_)
            ) | (ShaderUniformKind::Vec2, ShaderUniformValue::Vec2(_))
                | (ShaderUniformKind::Vec3, ShaderUniformValue::Vec3(_))
                | (ShaderUniformKind::Vec4, ShaderUniformValue::Vec4(_))
                | (
                    ShaderUniformKind::Color,
                    ShaderUniformValue::Text(_)
                        | ShaderUniformValue::Vec3(_)
                        | ShaderUniformValue::Vec4(_)
                )
                | (ShaderUniformKind::Int, ShaderUniformValue::Int(_))
                | (ShaderUniformKind::Bool, ShaderUniformValue::Bool(_))
        );

        if !compatible {
            return Err(IrError::InvalidValue {
                field: "shader.uniforms",
                message: format!(
                    "uniform `{}` value does not match declared kind `{:?}`",
                    self.name, self.kind
                ),
            });
        }

        Ok(())
    }
}

/// Declarative shader pass specification for a scene or widget.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ShaderSpec {
    /// Stable shader pass identifier.
    pub id: String,
    /// Execution stage (`background`, `fragment`, `post_process`).
    pub stage: ShaderStage,
    /// Target shading language or built-in renderer backend.
    pub backend: ShaderBackend,
    /// Built-in preset or `custom`.
    pub preset: ShaderPreset,
    /// Optional built-in fallback preset when the target renderer cannot execute `backend`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fallback_preset: Option<ShaderPreset>,
    /// Optional inline shader source (required when `preset == ShaderPreset::Custom`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    /// Uniform inputs passed to the shader.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub uniforms: Vec<ShaderUniform>,
    /// Modifiers attached to this shader pass.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub modifiers: Vec<ModifierSpec>,
}

/// Resolution outcome for executing a [`ShaderSpec`] on a concrete [`RenderGraphicsApi`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ResolvedShaderTarget {
    /// Run the shader's declared backend directly (or via Naga/wgpu translation on that API).
    Native(ShaderBackend),
    /// Fall back to a built-in preset because the API does not support the declared backend.
    FallbackBuiltin(ShaderPreset),
}

impl ShaderSpec {
    /// Resolve how this shader should execute on `api`, falling back to `fallback_preset` if needed.
    #[must_use]
    pub fn resolve_for_api(&self, api: RenderGraphicsApi) -> ResolvedShaderTarget {
        if api.supports_backend(self.backend) {
            return ResolvedShaderTarget::Native(self.backend);
        }
        let fallback = match self.fallback_preset {
            Some(ShaderPreset::Custom) | None => {
                if self.preset == ShaderPreset::Custom {
                    ShaderPreset::Aurora
                } else {
                    self.preset
                }
            }
            Some(preset) => preset,
        };
        ResolvedShaderTarget::FallbackBuiltin(fallback)
    }

    /// Validate shader id, source presence/size, modifier count, uniforms, and modifiers.
    pub fn validate(&self) -> IrResult<()> {
        require_non_empty(&self.id, "shader.id")?;

        if matches!(self.fallback_preset, Some(ShaderPreset::Custom)) {
            return Err(IrError::InvalidValue {
                field: "shader.fallback_preset",
                message: "fallback_preset must be a built-in preset, not `custom`".to_owned(),
            });
        }

        if self.preset == ShaderPreset::Custom {
            match &self.source {
                Some(src) => require_non_empty(src, "shader.source")?,
                None => return Err(IrError::MissingField("shader.source")),
            }
        }

        if let Some(ref src) = self.source {
            if src.len() > MAX_SHADER_SOURCE_BYTES {
                return Err(IrError::InvalidValue {
                    field: "shader.source",
                    message: format!(
                        "shader source exceeds maximum of {MAX_SHADER_SOURCE_BYTES} bytes (got {} bytes)",
                        src.len()
                    ),
                });
            }
        }

        validate_widget_modifiers(&self.modifiers)?;

        for uniform in &self.uniforms {
            uniform.validate()?;
        }

        Ok(())
    }
}

/// Validate a slice of widget/shader modifiers against [`MAX_MODIFIERS_PER_WIDGET`].
pub fn validate_widget_modifiers(modifiers: &[ModifierSpec]) -> IrResult<()> {
    if modifiers.len() > MAX_MODIFIERS_PER_WIDGET {
        return Err(IrError::InvalidValue {
            field: "modifiers",
            message: format!(
                "modifier count ({}) exceeds maximum of {MAX_MODIFIERS_PER_WIDGET}",
                modifiers.len()
            ),
        });
    }
    for modifier in modifiers {
        modifier.validate()?;
    }
    Ok(())
}

/// Validate a slice of scene shaders against [`MAX_SHADERS_PER_SCENE`].
pub fn validate_scene_shaders(shaders: &[ShaderSpec]) -> IrResult<()> {
    if shaders.len() > MAX_SHADERS_PER_SCENE {
        return Err(IrError::InvalidValue {
            field: "shaders",
            message: format!(
                "shader count ({}) exceeds maximum of {MAX_SHADERS_PER_SCENE}",
                shaders.len()
            ),
        });
    }
    for shader in shaders {
        shader.validate()?;
    }
    Ok(())
}
