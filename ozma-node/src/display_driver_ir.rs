// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Unified `DisplayDriverIR` (a 1D/2D/arbitrary subtype of `DeviceIR`),
//! 3D spatial embeddings (line, ring, 2D grid, 3D helix, explicit 3D),
//! arbitrary `DeviceDisplayEdge` graph bindings (e.g. keyboard keys -> pixels,
//! Stream Deck buttons -> LCD tiles), and a generic packet/JSON template VM.

use std::collections::BTreeMap;
use std::f64::consts::PI;
use std::sync::{Arc, Mutex};

use axum::extract::{Path as AxumPath, State};
use axum::http::StatusCode;
use axum::routing::{delete, get, post};
use axum::{Json, Router};
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DriverColorOrder {
    #[default]
    Rgb,
    Grb,
    Bgr,
    Rgbw,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DriverTransport {
    #[default]
    Udp,
    Tcp,
    Hidraw,
    Serial,
    Http,
    Sysfs,
    DeviceIr,
    OpenRgbTcp,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum DisplayTopology {
    Linear1d {
        count: usize,
    },
    Matrix2d {
        width: usize,
        height: usize,
        #[serde(default)]
        serpentine: bool,
        #[serde(default = "default_true")]
        row_major: bool,
    },
    Arbitrary {
        indices: Vec<u32>,
    },
}

fn default_true() -> bool {
    true
}

impl Default for DisplayTopology {
    fn default() -> Self {
        Self::Linear1d { count: 30 }
    }
}

impl DisplayTopology {
    pub fn pixel_count(&self) -> usize {
        match self {
            Self::Linear1d { count } => *count,
            Self::Matrix2d { width, height, .. } => width.saturating_mul(*height),
            Self::Arbitrary { indices } => indices.len(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SpatialEmbedding {
    Line {
        start: [f64; 3],
        end: [f64; 3],
    },
    Ring {
        radius: f64,
        #[serde(default)]
        start_deg: f64,
        #[serde(default)]
        z: f64,
    },
    Helix {
        radius: f64,
        pitch: f64,
        turns: f64,
        #[serde(default)]
        center: [f64; 3],
    },
    Grid2d {
        width: f64,
        height: f64,
        #[serde(default)]
        z: f64,
    },
    Explicit3d {
        points: Vec<[f64; 3]>,
    },
}

impl Default for SpatialEmbedding {
    fn default() -> Self {
        Self::Line {
            start: [0.0, 0.0, 0.0],
            end: [100.0, 0.0, 0.0],
        }
    }
}

/// Generate physical 3D room coordinates `(x, y, z)` for every logical pixel
/// in `topology` according to `embedding`.
pub fn generate_3d_points(topology: &DisplayTopology, embedding: &SpatialEmbedding) -> Vec<[f64; 3]> {
    let n = topology.pixel_count();
    if n == 0 {
        return Vec::new();
    }
    match embedding {
        SpatialEmbedding::Explicit3d { points } => {
            let mut out = Vec::with_capacity(n);
            for i in 0..n {
                out.push(points.get(i).copied().unwrap_or([i as f64, 0.0, 0.0]));
            }
            out
        }
        SpatialEmbedding::Line { start, end } => (0..n)
            .map(|i| {
                let t = if n <= 1 { 0.0 } else { i as f64 / (n - 1) as f64 };
                [
                    start[0] + (end[0] - start[0]) * t,
                    start[1] + (end[1] - start[1]) * t,
                    start[2] + (end[2] - start[2]) * t,
                ]
            })
            .collect(),
        SpatialEmbedding::Ring {
            radius,
            start_deg,
            z,
        } => (0..n)
            .map(|i| {
                let angle = (start_deg * PI / 180.0) + (2.0 * PI * i as f64 / n as f64);
                [radius * angle.cos(), radius * angle.sin(), *z]
            })
            .collect(),
        SpatialEmbedding::Helix {
            radius,
            pitch,
            turns,
            center,
        } => (0..n)
            .map(|i| {
                let t = if n <= 1 { 0.0 } else { i as f64 / (n - 1) as f64 };
                let angle = 2.0 * PI * turns * t;
                [
                    center[0] + radius * angle.cos(),
                    center[1] + pitch * turns * t,
                    center[2] + radius * angle.sin(),
                ]
            })
            .collect(),
        SpatialEmbedding::Grid2d { width, height, z } => {
            let (cols, rows, serpentine) = match topology {
                DisplayTopology::Matrix2d {
                    width: w,
                    height: h,
                    serpentine,
                    ..
                } => ((*w).max(1), (*h).max(1), *serpentine),
                _ => (n.max(1), 1, false),
            };
            let mut out = Vec::with_capacity(n);
            for i in 0..n {
                let row = i / cols;
                let mut col = i % cols;
                if serpentine && row % 2 == 1 {
                    col = cols - 1 - col;
                }
                let x = if cols <= 1 {
                    0.0
                } else {
                    (col as f64 / (cols - 1) as f64) * width
                };
                let y = if rows <= 1 {
                    0.0
                } else {
                    (row as f64 / (rows - 1) as f64) * height
                };
                out.push([x, y, *z]);
            }
            out
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum PacketTemplateToken {
    ConstBytes { bytes: Vec<u8> },
    ChunkIndexU8,
    ChunkLedCountU8,
    LedCountU16Be,
    LedCountU16Le,
    LedCountMinusOneHi,
    LedCountMinusOneLo,
    LedCountMinusOneXor55,
    ByteOffsetU32Be,
    ByteLengthU16Be,
    PixelsRgb,
    PixelsRgbw,
    ZeroPadTo { len: usize },
    JsonTemplate { template: String },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DisplayDriverIR {
    pub id: String,
    pub name: String,
    #[serde(default = "default_device_ir_subtype")]
    pub device_ir_subtype: String,
    #[serde(default)]
    pub vid: Option<u16>,
    #[serde(default)]
    pub pid: Option<u16>,
    #[serde(default)]
    pub transport: DriverTransport,
    #[serde(default)]
    pub default_endpoint: Option<String>,
    #[serde(default)]
    pub color_order: DriverColorOrder,
    #[serde(default = "default_max_chunk")]
    pub max_leds_per_chunk: usize,
    /// Optional per-device refresh rate in Hz (nominal default is 60 Hz; no hard cap).
    #[serde(default)]
    pub target_refresh_hz: Option<f64>,
    #[serde(default)]
    pub topology: DisplayTopology,
    #[serde(default)]
    pub spatial_embedding: SpatialEmbedding,
    #[serde(default)]
    pub init_frames: Vec<Vec<PacketTemplateToken>>,
    #[serde(default)]
    pub frame_template: Vec<PacketTemplateToken>,
}

fn default_device_ir_subtype() -> String {
    "display_driver".to_string()
}

fn default_max_chunk() -> usize {
    480
}

fn swizzle_rgb(rgb: [u8; 3], order: DriverColorOrder) -> [u8; 3] {
    match order {
        DriverColorOrder::Rgb | DriverColorOrder::Rgbw => rgb,
        DriverColorOrder::Grb => [rgb[1], rgb[0], rgb[2]],
        DriverColorOrder::Bgr => [rgb[2], rgb[1], rgb[0]],
    }
}

fn rgb_to_rgbw(rgb: [u8; 3]) -> [u8; 4] {
    let w = rgb[0].min(rgb[1]).min(rgb[2]);
    [rgb[0] - w, rgb[1] - w, rgb[2] - w, w]
}

fn eval_template_tokens(
    tokens: &[PacketTemplateToken],
    chunk: &[[u8; 3]],
    chunk_idx: usize,
    byte_offset: u32,
    order: DriverColorOrder,
) -> Vec<u8> {
    let mut out = Vec::new();
    let count_minus_1 = chunk.len().saturating_sub(1) as u16;
    let hi = (count_minus_1 >> 8) as u8;
    let lo = (count_minus_1 & 0xff) as u8;
    let byte_len = (chunk.len() * 3).min(u16::MAX as usize) as u16;

    for tok in tokens {
        match tok {
            PacketTemplateToken::ConstBytes { bytes } => out.extend_from_slice(bytes),
            PacketTemplateToken::ChunkIndexU8 => out.push((chunk_idx & 0xff) as u8),
            PacketTemplateToken::ChunkLedCountU8 => out.push((chunk.len() & 0xff) as u8),
            PacketTemplateToken::LedCountU16Be => {
                out.extend_from_slice(&(chunk.len() as u16).to_be_bytes())
            }
            PacketTemplateToken::LedCountU16Le => {
                out.extend_from_slice(&(chunk.len() as u16).to_le_bytes())
            }
            PacketTemplateToken::LedCountMinusOneHi => out.push(hi),
            PacketTemplateToken::LedCountMinusOneLo => out.push(lo),
            PacketTemplateToken::LedCountMinusOneXor55 => out.push(hi ^ lo ^ 0x55),
            PacketTemplateToken::ByteOffsetU32Be => {
                out.extend_from_slice(&byte_offset.to_be_bytes())
            }
            PacketTemplateToken::ByteLengthU16Be => {
                out.extend_from_slice(&byte_len.to_be_bytes())
            }
            PacketTemplateToken::PixelsRgb => {
                for p in chunk {
                    out.extend_from_slice(&swizzle_rgb(*p, order));
                }
            }
            PacketTemplateToken::PixelsRgbw => {
                for p in chunk {
                    out.extend_from_slice(&rgb_to_rgbw(*p));
                }
            }
            PacketTemplateToken::ZeroPadTo { len } => {
                if out.len() < *len {
                    out.resize(*len, 0);
                }
            }
            PacketTemplateToken::JsonTemplate { template } => {
                let first = chunk.first().copied().unwrap_or([0, 0, 0]);
                let rendered = template
                    .replace("{{r}}", &first[0].to_string())
                    .replace("{{g}}", &first[1].to_string())
                    .replace("{{b}}", &first[2].to_string())
                    .replace("{{count}}", &chunk.len().to_string());
                out.extend_from_slice(rendered.as_bytes());
            }
        }
    }
    out
}

/// Generic packet VM: renders `pixels` into transport frames using `driver.frame_template`.
pub fn render_driver_packets(driver: &DisplayDriverIR, pixels: &[[u8; 3]]) -> Vec<Vec<u8>> {
    let chunk_size = driver.max_leds_per_chunk.max(1);
    if pixels.is_empty() {
        return Vec::new();
    }
    pixels
        .chunks(chunk_size)
        .enumerate()
        .map(|(idx, chunk)| {
            let offset = (idx * chunk_size * 3) as u32;
            eval_template_tokens(
                &driver.frame_template,
                chunk,
                idx,
                offset,
                driver.color_order,
            )
        })
        .collect()
}

/// Arbitrary many-to-many graph edge connecting a `DeviceIR` node to a `DisplayDriverIR` target.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum DisplayTargetRegion {
    Pixel { index: usize },
    Point { x: f64, y: f64, z: f64 },
    Range { start: usize, count: usize },
    Rect { x: f64, y: f64, width: f64, height: f64 },
    Surface,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DeviceDisplayEdge {
    pub id: String,
    pub source_device_id: String,
    pub source_node_id: String,
    pub target_display_id: String,
    pub target_region: DisplayTargetRegion,
    #[serde(default)]
    pub role: Option<String>,
}

/// Pure data-driven catalog of built-in `DisplayDriverIR` definitions (zero per-vendor Rust encoders).
pub fn builtin_display_driver_catalog() -> Vec<DisplayDriverIR> {
    const CATALOG_JSON: &str = r#"[
      {
        "id": "wled-drgb",
        "name": "WLED DRGB UDP",
        "transport": "udp",
        "default_endpoint": "21324",
        "color_order": "rgb",
        "max_leds_per_chunk": 490,
        "frame_template": [
          {"op": "const_bytes", "bytes": [2, 2]},
          {"op": "pixels_rgb"}
        ]
      },
      {
        "id": "wled-drgbw",
        "name": "WLED DRGBW UDP",
        "transport": "udp",
        "default_endpoint": "21324",
        "color_order": "rgbw",
        "max_leds_per_chunk": 367,
        "frame_template": [
          {"op": "const_bytes", "bytes": [3, 2]},
          {"op": "pixels_rgbw"}
        ]
      },
      {
        "id": "wled-dnrgb",
        "name": "WLED DNRGB UDP (>490 LEDs)",
        "transport": "udp",
        "default_endpoint": "21324",
        "color_order": "rgb",
        "max_leds_per_chunk": 489,
        "frame_template": [
          {"op": "const_bytes", "bytes": [4, 2]},
          {"op": "led_count_u16_be"},
          {"op": "pixels_rgb"}
        ]
      },
      {
        "id": "ddp-v1",
        "name": "DDP v1 UDP",
        "transport": "udp",
        "default_endpoint": "4048",
        "color_order": "rgb",
        "max_leds_per_chunk": 480,
        "frame_template": [
          {"op": "const_bytes", "bytes": [65, 0, 1, 1]},
          {"op": "byte_offset_u32_be"},
          {"op": "byte_length_u16_be"},
          {"op": "pixels_rgb"}
        ]
      },
      {
        "id": "adalight-serial",
        "name": "Adalight Serial",
        "transport": "serial",
        "default_endpoint": "/dev/ttyUSB0",
        "color_order": "rgb",
        "max_leds_per_chunk": 512,
        "frame_template": [
          {"op": "const_bytes", "bytes": [65, 100, 97]},
          {"op": "led_count_minus_one_hi"},
          {"op": "led_count_minus_one_lo"},
          {"op": "led_count_minus_one_xor55"},
          {"op": "pixels_rgb"}
        ]
      },
      {
        "id": "govee-lan",
        "name": "Govee LAN UDP",
        "transport": "udp",
        "default_endpoint": "4003",
        "color_order": "rgb",
        "max_leds_per_chunk": 1,
        "frame_template": [
          {"op": "json_template", "template": "{\"msg\":{\"cmd\":\"colorwc\",\"data\":{\"color\":{\"r\":{{r}},\"g\":{{g}},\"b\":{{b}}},\"colorTemInKelvin\":0}}}"}
        ]
      },
      {
        "id": "corsair-hid-generic",
        "name": "Corsair USB HID RGB",
        "vid": 6940,
        "transport": "hidraw",
        "color_order": "rgb",
        "max_leds_per_chunk": 20,
        "frame_template": [
          {"op": "const_bytes", "bytes": [7]},
          {"op": "chunk_index_u8"},
          {"op": "chunk_led_count_u8"},
          {"op": "pixels_rgb"},
          {"op": "zero_pad_to", "len": 64}
        ]
      },
      {
        "id": "razer-chroma-hid",
        "name": "Razer Chroma USB HID",
        "vid": 5426,
        "transport": "hidraw",
        "color_order": "rgb",
        "max_leds_per_chunk": 24,
        "frame_template": [
          {"op": "const_bytes", "bytes": [0, 255]},
          {"op": "chunk_index_u8"},
          {"op": "chunk_led_count_u8"},
          {"op": "pixels_rgb"},
          {"op": "zero_pad_to", "len": 90}
        ]
      },
      {
        "id": "elgato-streamdeck-lcd",
        "name": "Elgato Stream Deck Button/Strip Surface",
        "vid": 4057,
        "transport": "hidraw",
        "color_order": "rgb",
        "max_leds_per_chunk": 32,
        "topology": {"kind": "matrix2d", "width": 5, "height": 3, "serpentine": false, "row_major": true},
        "spatial_embedding": {"kind": "grid2d", "width": 120.0, "height": 72.0, "z": 0.0},
        "frame_template": [
          {"op": "const_bytes", "bytes": [2, 7]},
          {"op": "chunk_index_u8"},
          {"op": "chunk_led_count_u8"},
          {"op": "pixels_rgb"},
          {"op": "zero_pad_to", "len": 1024}
        ]
      },
      {
        "id": "keychron-q3-max-rgb",
        "name": "Keychron Q3 Max Per-Key RGB (Mesh Device Driver IR)",
        "vid": 13364,
        "pid": 2352,
        "transport": "hidraw",
        "color_order": "rgb",
        "max_leds_per_chunk": 9,
        "target_refresh_hz": 120.0,
        "topology": {"kind": "matrix2d", "width": 17, "height": 6, "serpentine": false, "row_major": true},
        "spatial_embedding": {"kind": "grid2d", "width": 355.0, "height": 135.0, "z": 0.0},
        "frame_template": [
          {"op": "const_bytes", "bytes": [0, 255]},
          {"op": "chunk_index_u8"},
          {"op": "chunk_led_count_u8"},
          {"op": "pixels_rgb"},
          {"op": "zero_pad_to", "len": 32}
        ]
      }
    ]"#;
    serde_json::from_str(CATALOG_JSON).unwrap_or_default()
}

#[derive(Clone)]
pub struct DisplayDriverRegistryState {
    pub drivers: Arc<Mutex<BTreeMap<String, DisplayDriverIR>>>,
    pub edges: Arc<Mutex<Vec<DeviceDisplayEdge>>>,
}

impl Default for DisplayDriverRegistryState {
    fn default() -> Self {
        let mut map = BTreeMap::new();
        for drv in builtin_display_driver_catalog() {
            map.insert(drv.id.clone(), drv);
        }
        Self {
            drivers: Arc::new(Mutex::new(map)),
            edges: Arc::new(Mutex::new(Vec::new())),
        }
    }
}

#[derive(Serialize)]
struct DriversListResponse {
    drivers: Vec<DisplayDriverIR>,
}

#[derive(Serialize)]
struct EdgesListResponse {
    edges: Vec<DeviceDisplayEdge>,
}

#[derive(Deserialize)]
struct RenderPacketsRequest {
    driver_id: String,
    pixels: Vec<[u8; 3]>,
}

#[derive(Serialize)]
struct RenderPacketsResponse {
    driver_id: String,
    packets_hex: Vec<String>,
}

async fn list_drivers(State(state): State<DisplayDriverRegistryState>) -> Json<DriversListResponse> {
    let guard = state.drivers.lock().unwrap_or_else(|e| e.into_inner());
    Json(DriversListResponse {
        drivers: guard.values().cloned().collect(),
    })
}

async fn register_driver(
    State(state): State<DisplayDriverRegistryState>,
    Json(driver): Json<DisplayDriverIR>,
) -> (StatusCode, Json<DisplayDriverIR>) {
    let mut guard = state.drivers.lock().unwrap_or_else(|e| e.into_inner());
    guard.insert(driver.id.clone(), driver.clone());
    (StatusCode::OK, Json(driver))
}

async fn delete_driver(
    State(state): State<DisplayDriverRegistryState>,
    AxumPath(id): AxumPath<String>,
) -> StatusCode {
    let mut guard = state.drivers.lock().unwrap_or_else(|e| e.into_inner());
    if guard.remove(&id).is_some() {
        StatusCode::NO_CONTENT
    } else {
        StatusCode::NOT_FOUND
    }
}

async fn list_edges(State(state): State<DisplayDriverRegistryState>) -> Json<EdgesListResponse> {
    let guard = state.edges.lock().unwrap_or_else(|e| e.into_inner());
    Json(EdgesListResponse {
        edges: guard.clone(),
    })
}

async fn upsert_edge(
    State(state): State<DisplayDriverRegistryState>,
    Json(edge): Json<DeviceDisplayEdge>,
) -> (StatusCode, Json<DeviceDisplayEdge>) {
    let mut guard = state.edges.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(existing) = guard.iter_mut().find(|e| e.id == edge.id) {
        *existing = edge.clone();
    } else {
        guard.push(edge.clone());
    }
    (StatusCode::OK, Json(edge))
}

async fn render_driver_preview(
    State(state): State<DisplayDriverRegistryState>,
    Json(req): Json<RenderPacketsRequest>,
) -> Result<Json<RenderPacketsResponse>, StatusCode> {
    let guard = state.drivers.lock().unwrap_or_else(|e| e.into_inner());
    let driver = guard.get(&req.driver_id).ok_or(StatusCode::NOT_FOUND)?;
    let pkts = render_driver_packets(driver, &req.pixels);
    let packets_hex = pkts
        .into_iter()
        .map(|pkt| pkt.iter().map(|b| format!("{b:02x}")).collect::<String>())
        .collect();
    Ok(Json(RenderPacketsResponse {
        driver_id: req.driver_id,
        packets_hex,
    }))
}

/// Composable 3D sub-part for any physical device (mouse shell/wheel, keycap,
/// Stream Deck tile, fan ring, bulb dome, strip diffuser, etc.).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DevicePart3d {
    pub id: String,
    pub role: String,
    pub center_mm: [f64; 3],
    pub size_mm: [f64; 3],
    #[serde(default)]
    pub rotation_deg: [f64; 3],
    #[serde(default)]
    pub translucency: f64,
}

/// Physical LED emitter + optical diffusion cone for any 3D device.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DeviceLedEmitter3d {
    pub led_index: usize,
    pub position_mm: [f64; 3],
    #[serde(default = "default_up_normal")]
    pub normal_vec: [f64; 3],
    #[serde(default = "default_beam_angle")]
    pub beam_half_angle_deg: f64,
    #[serde(default = "default_diffusion_radius")]
    pub diffusion_radius_mm: f64,
}

fn default_up_normal() -> [f64; 3] {
    [0.0, 0.0, 1.0]
}
fn default_beam_angle() -> f64 {
    60.0
}
fn default_diffusion_radius() -> f64 {
    16.0
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Device3dModel {
    pub device_id: String,
    pub device_kind: String,
    pub bounds_mm: [f64; 3],
    #[serde(default)]
    pub parts: Vec<DevicePart3d>,
    #[serde(default)]
    pub emitters: Vec<DeviceLedEmitter3d>,
}

/// Evaluate physical diffused RGB radiance `[r, g, b]` at any 3D point `sample_mm`
/// on or around any `Device3dModel` (mouse, keyboard, Stream Deck, lamp, etc.).
pub fn simulate_device_diffusion_field(
    model: &Device3dModel,
    led_colors: &[[u8; 3]],
    sample_mm: [f64; 3],
) -> [f64; 3] {
    let mut accum = [0.0_f64; 3];
    for em in &model.emitters {
        let Some(&rgb) = led_colors.get(em.led_index) else {
            continue;
        };
        let r_max = em.diffusion_radius_mm.max(1.0);
        let dx = sample_mm[0] - em.position_mm[0];
        let dy = sample_mm[1] - em.position_mm[1];
        let dz = sample_mm[2] - em.position_mm[2];
        let dist_sq = dx * dx + dy * dy + dz * dz;
        let sigma_sq = r_max * r_max * 0.5;
        let weight = (-dist_sq / sigma_sq).exp();
        accum[0] += rgb[0] as f64 * weight;
        accum[1] += rgb[1] as f64 * weight;
        accum[2] += rgb[2] as f64 * weight;
    }
    [
        accum[0].clamp(0.0, 255.0),
        accum[1].clamp(0.0, 255.0),
        accum[2].clamp(0.0, 255.0),
    ]
}

/// Example composable 3D model for a multi-zone RGB mouse (scroll wheel, palm
/// logo, and rear underglow diffuser).
pub fn build_generic_mouse_3d_model() -> Device3dModel {
    Device3dModel {
        device_id: "mouse-rgb-3d".to_string(),
        device_kind: "mouse".to_string(),
        bounds_mm: [64.0, 125.0, 40.0],
        parts: vec![
            DevicePart3d {
                id: "shell".into(),
                role: "chassis".into(),
                center_mm: [32.0, 62.5, 20.0],
                size_mm: [64.0, 125.0, 40.0],
                rotation_deg: [0.0, 0.0, 0.0],
                translucency: 0.05,
            },
            DevicePart3d {
                id: "scroll-wheel".into(),
                role: "scroll_wheel".into(),
                center_mm: [32.0, 26.0, 34.0],
                size_mm: [8.0, 22.0, 12.0],
                rotation_deg: [0.0, 0.0, 0.0],
                translucency: 0.75,
            },
            DevicePart3d {
                id: "palm-logo".into(),
                role: "logo_diffuser".into(),
                center_mm: [32.0, 88.0, 36.0],
                size_mm: [18.0, 18.0, 2.0],
                rotation_deg: [-15.0, 0.0, 0.0],
                translucency: 0.85,
            },
        ],
        emitters: vec![
            DeviceLedEmitter3d {
                led_index: 0,
                position_mm: [32.0, 26.0, 30.0],
                normal_vec: [0.0, 0.0, 1.0],
                beam_half_angle_deg: 65.0,
                diffusion_radius_mm: 15.0,
            },
            DeviceLedEmitter3d {
                led_index: 1,
                position_mm: [32.0, 88.0, 33.0],
                normal_vec: [0.0, 0.25, 0.97],
                beam_half_angle_deg: 70.0,
                diffusion_radius_mm: 18.0,
            },
            DeviceLedEmitter3d {
                led_index: 2,
                position_mm: [32.0, 118.0, 3.0],
                normal_vec: [0.0, 0.5, -0.86],
                beam_half_angle_deg: 80.0,
                diffusion_radius_mm: 24.0,
            },
        ],
    }
}

async fn get_device_model3d(
    AxumPath(id): AxumPath<String>,
) -> Result<Json<Device3dModel>, StatusCode> {
    if id == "mouse-rgb-3d" {
        Ok(Json(build_generic_mouse_3d_model()))
    } else {
        Err(StatusCode::NOT_FOUND)
    }
}

pub fn display_driver_ir_router() -> Router {
    let state = DisplayDriverRegistryState::default();
    Router::new()
        .route("/api/v1/node/display-drivers", get(list_drivers))
        .route("/api/v1/node/display-drivers/register", post(register_driver))
        .route("/api/v1/node/display-drivers/{id}", delete(delete_driver))
        .route(
            "/api/v1/node/display-drivers/{id}/model3d",
            get(get_device_model3d),
        )
        .route(
            "/api/v1/node/display-drivers/edges",
            get(list_edges).post(upsert_edge),
        )
        .route("/api/v1/node/display-drivers/render", post(render_driver_preview))
        .with_state(state)
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::http::Request;
    use tower::ServiceExt;

    #[test]
    fn helix_embedding_and_generic_packet_vm() {
        let topo = DisplayTopology::Linear1d { count: 5 };
        let helix = SpatialEmbedding::Helix {
            radius: 10.0,
            pitch: 20.0,
            turns: 1.0,
            center: [0.0, 0.0, 0.0],
        };
        let pts = generate_3d_points(&topo, &helix);
        assert_eq!(pts.len(), 5);
        assert!((pts[0][0] - 10.0).abs() < 1e-6);
        assert!((pts[4][1] - 20.0).abs() < 1e-6);

        let catalog = builtin_display_driver_catalog();
        let wled_drgb = catalog.iter().find(|d| d.id == "wled-drgb").unwrap();
        let pkts = render_driver_packets(wled_drgb, &[[10, 20, 30]]);
        assert_eq!(pkts, vec![vec![2, 2, 10, 20, 30]]);

        let govee = catalog.iter().find(|d| d.id == "govee-lan").unwrap();
        let gpkts = render_driver_packets(govee, &[[255, 128, 0]]);
        let text = String::from_utf8(gpkts[0].clone()).unwrap();
        assert!(text.contains("\"r\":255"));
        assert!(text.contains("\"g\":128"));

        let mouse = build_generic_mouse_3d_model();
        assert_eq!(mouse.device_kind, "mouse");
        assert_eq!(mouse.emitters.len(), 3);
        let at_wheel = simulate_device_diffusion_field(
            &mouse,
            &[[0, 200, 255], [0, 0, 0], [0, 0, 0]],
            mouse.emitters[0].position_mm,
        );
        assert!(at_wheel[2] > 250.0);
    }

    #[tokio::test]
    async fn dynamic_driver_and_streamdeck_edge_router() {
        let app = display_driver_ir_router();
        let edge_payload = serde_json::json!({
            "id": "sd-btn-4",
            "source_device_id": "streamdeck-1",
            "source_node_id": "Button4",
            "target_display_id": "elgato-streamdeck-lcd",
            "target_region": {"kind": "rect", "x": 216.0, "y": 0.0, "width": 72.0, "height": 72.0},
            "role": "lcd_tile"
        });
        let res = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/v1/node/display-drivers/edges")
                    .header("content-type", "application/json")
                    .body(Body::from(edge_payload.to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::OK);

        let render_res = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/v1/node/display-drivers/render")
                    .header("content-type", "application/json")
                    .body(Body::from(
                        serde_json::json!({"driver_id": "wled-drgbw", "pixels": [[10, 20, 30]]}).to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(render_res.status(), StatusCode::OK);
        let bytes = axum::body::to_bytes(render_res.into_body(), 1024 * 16)
            .await
            .unwrap();
        let parsed: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        // DRGBW header [3, 2] + RGBW [0, 10, 20, 10] -> 0302000a140a
        assert_eq!(parsed["packets_hex"][0], "0302000a140a");
    }
}
