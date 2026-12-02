# Shaders and Modifiers in `ozma-display-ir`

Ozma's display interchange representation (`ozma-display-ir/src/effects.rs`) defines a declarative, backend-agnostic model for **Modifiers** (`ModifierSpec`, `ModifierKind`) and **Shaders** (`ShaderSpec`, `ShaderStage`, `ShaderBackend`, `ShaderPreset`, `ShaderUniform`).

This design bridges two major desktop customization ecosystems—**Rainmeter** skins and **Wallpaper Engine** scenes—while remaining safe, bounded, and degradable on constrained embedded or e-ink displays.

---

## 1. Core IR Types

### Modifiers (`ModifierSpec`)

Each modifier targets a widget property or shader uniform (`target_prop`) with a typed `ModifierKind` and a `BTreeMap<String, serde_json::Value>` parameter bag:

- **Numeric pipeline modifiers** (evaluated deterministically in Rust via `apply_numeric_modifier(value, prev, spec)`):
  - `clamp`: bounds a value to `[min, max]`.
  - `scale`: computes `value * factor + offset`.
  - `smooth`: exponential moving average `prev + alpha * (value - prev)` (`alpha` in `[0.0, 1.0]`).
  - `quantize`: snaps to multiples of `step` (`(value / step).round() * step`).
  - `map_range`: linear remap from `[in_min, in_max]` to `[out_min, out_max]` with optional `clamp`.
- **Visual & reactive modifiers**:
  - `threshold_color`, `opacity`, `blur`, `glow`, `drop_shadow`, `tint`, `parallax`, `audio_reactive`, `pulse`, `rotate`.

### Shaders (`ShaderSpec`)

A `ShaderSpec` describes a render pass with:

- `stage`: `background` | `fragment` | `post_process`
- `backend`: `wgsl` | `glsl` | `builtin`
- `preset`: `aurora` | `crt_scanlines` | `glassmorphism` | `starfield` | `audio_spectrum_ring` | `matrix_rain` | `water_ripple` | `vignette` | `chromatic_aberration` | `custom`
- `source`: optional inline shader source (required and non-empty when `preset == custom`)
- `uniforms`: `Vec<ShaderUniform>` (`name`, `kind`, `value`, optional `bind_modifier`)
- `modifiers`: `Vec<ModifierSpec>` attached to the pass

### Resource Bounds & Validation

`ShaderSpec::validate`, `ModifierSpec::validate`, `validate_widget_modifiers`, and `validate_scene_shaders` enforce strict limits before any renderer compiles or evaluates effects:

| Constant | Limit | Purpose |
| --- | --- | --- |
| `MAX_SHADER_SOURCE_BYTES` | `64 KiB` (`65536`) | Prevents oversized inline GLSL/WGSL payloads |
| `MAX_MODIFIERS_PER_WIDGET` | `16` | Bounds per-widget/per-shader modifier chains |
| `MAX_SHADERS_PER_SCENE` | `8` | Bounds total shader passes per display scene |

All numeric uniform components (`Float`, `Vec2`, `Vec3`, `Vec4`) must be finite (`f64::is_finite`), `Custom` presets must provide non-empty `source`, and numeric modifier parameters (`alpha`, `step`, `min <= max`, `in_min != in_max`, non-negative `radius`) are checked at validation time.

---

## 2. Rainmeter Compatibility Mapping

Rainmeter `.ini` skins express data shaping on `[Measure...]` sections and visual effects on `[Meter...]` sections. Ozma maps these concepts into `ModifierSpec` chains so imported skins retain their behavior without executing arbitrary Lua or Windows GDI+ code:

| Rainmeter Construct | Ozma `ModifierKind` | Parameter Mapping |
| --- | --- | --- |
| `Measure=Calc` with `Formula=...` (linear scale/offset) | `scale` | `factor`, `offset` |
| `MinValue` / `MaxValue` or `Clamp()` in `Formula` | `clamp` | `min`, `max` |
| `AverageSize` / `DynamicVariables` smoothing | `smooth` | `alpha` (derived from `1 / AverageSize`) |
| `NumOfDecimals=0` / step rounding | `quantize` | `step` |
| `Percentual=1` / `MinValue`..`MaxValue` normalization | `map_range` | `in_min`, `in_max`, `out_min: 0.0`, `out_max: 1.0`, `clamp: true` |
| `IfAboveValue` / `IfBelowValue` color actions | `threshold_color` | `thresholds` array (`value`, `color`) |
| `Plugin=AudioLevel` (`FFTSize`, `BandIdx`, `RMS`) | `audio_reactive` | `band`, `gain`, `attack`, `decay` |
| `StringEffect=Glow` | `glow` | `radius`, `color`, `intensity` |
| `StringEffect=Shadow` / `BevelType` | `drop_shadow` | `offset_x`, `offset_y`, `radius`, `color` |
| `ImageTint` / `SolidColor` | `tint` | `color`, `mix` |
| `ImageAlpha` / `MeterStyle` alpha | `opacity` | `opacity` (`0.0..=1.0`) |
| `TransformationMatrix` rotation / `Angle` | `rotate` | `angle_deg` |

Chained Rainmeter measures (e.g. `AudioLevel` -> `Calc` -> `Clamp` -> `Meter`) map cleanly to ordered `Vec<ModifierSpec>` pipelines where `ShaderUniform::bind_modifier` can also feed a smoothed sensor or audio band directly into a shader uniform.

---

## 3. Wallpaper Engine Compatibility Mapping

Wallpaper Engine scenes layer animated backgrounds, per-material fragment shaders, audio-reactive uniforms, mouse parallax, and post-processing effects:

| Wallpaper Engine Concept | Ozma IR Mapping | Notes |
| --- | --- | --- |
| Scene background shader / procedural layer | `ShaderStage::Background` | Often uses `ShaderPreset::Aurora`, `Starfield`, `MatrixRain`, or `Custom` |
| Layer/material fragment effect | `ShaderStage::Fragment` | Per-widget or surface shader (`Glassmorphism`, `WaterRipple`, `AudioSpectrumRing`, `Custom`) |
| Full-screen post-processing pass | `ShaderStage::PostProcess` | `Vignette`, `ChromaticAberration`, `CrtScanlines`, or `Custom` |
| `.frag` / `.vert` GLSL source | `ShaderBackend::Glsl` + `ShaderPreset::Custom` | Inline source bounded by `MAX_SHADER_SOURCE_BYTES` |
| WebGPU / WGSL port | `ShaderBackend::Wgsl` + `ShaderPreset::Custom` | Preferred for Ozma's browser/WebGPU and native `wgpu` renderers |
| Built-in stock effects | `ShaderBackend::Builtin` + named `ShaderPreset` | Zero shader compilation required on targets with native preset implementations |
| Mouse parallax (`g_PointerPosition` / layer depth) | `ModifierKind::Parallax` | `depth`, `axis`, `max_offset_px` |
| Audio spectrum / bass uniforms (`g_AudioSpectrum16`) | `ModifierKind::AudioReactive` + `ShaderUniform::bind_modifier` | Binds smoothed audio FFT/RMS output to `u_audio` / `u_intensity` |
| Pulse / breathing animation | `ModifierKind::Pulse` | `freq_hz`, `min`, `max` |

Standard uniform names (`u_time`, `u_resolution`, `u_pointer`, `u_audio_rms`) can be declared in `ShaderSpec::uniforms` with typed `ShaderUniformKind` (`float`, `vec2`, `vec3`, `vec4`, `color`, `int`, `bool`) and optional `bind_modifier` links.

---

## 4. Graceful Degradation on Constrained Displays

Ozma targets heterogeneous displays ranging from 4K GPU-composited desktops down to browser SVG views, LVGL microcontrollers, and monochrome e-ink panels. Adapters degrade effects deterministically without failing scene load:

1. **Numeric modifiers always run**: `clamp`, `scale`, `smooth`, `quantize`, and `map_range` operate purely on `f64` values in CPU/IR space (`apply_numeric_modifier`), so gauges, bars, and text remain accurate on every target—including e-ink and headless renderers.
2. **Visual modifiers degrade by capability**:
   - `blur` and `glassmorphism` fall back to translucent solid fills (or crisp 1px borders on 1-bit/e-ink displays).
   - `glow` and `drop_shadow` fall back to high-contrast outlines or are omitted on non-composited surfaces.
   - `threshold_color` maps to palette tokens or monochrome emphasis/inversion on mono displays.
   - `parallax`, `pulse`, and `rotate` are suppressed when `effective_interactive` is `false` or refresh rate is e-ink/low-power.
3. **Shader passes degrade by stage and backend**:
   - `ShaderBackend::Builtin` presets (`aurora`, `vignette`, `crt_scanlines`, etc.) allow constrained targets to substitute lightweight CSS/Canvas approximations or static theme background colors.
   - `ShaderBackend::Glsl` and `Wgsl` `Custom` passes are skipped on targets without a GPU shader pipeline, while the lossless IR retains the full `ShaderSpec` and records any omitted visual passes in the export `TranslationReport`.
