// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Unified `DisplayDriverIR` (a 1D/2D/arbitrary subtype of `DeviceIR`),
//! 3D spatial embeddings (line, ring, 2D grid, 3D helix, explicit 3D),
//! arbitrary `DeviceDisplayEdge` graph bindings (e.g. keyboard keys -> pixels,
//! Stream Deck buttons -> LCD tiles), and a generic packet/JSON template VM.

use std::collections::BTreeMap;
use std::f64::consts::PI;
use std::fs;
use std::path::PathBuf;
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
#[serde(remote = "Self", tag = "kind", rename_all = "snake_case")]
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

// Deserialized through `serde_json::Value`: serde buffers internally tagged,
// untagged and flattened input, and with serde_json `arbitrary_precision`
// (enabled workspace-wide) buffered floats arrive as maps that no `f32`/`f64`
// field accepts. `remote = "Self"` keeps the derived code as inherent fns.
impl<'de> serde::Deserialize<'de> for SpatialEmbedding {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = <serde_json::Value as serde::Deserialize>::deserialize(deserializer)?;
        SpatialEmbedding::deserialize(value).map_err(serde::de::Error::custom)
    }
}

impl serde::Serialize for SpatialEmbedding {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        SpatialEmbedding::serialize(self, serializer)
    }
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
pub fn generate_3d_points(
    topology: &DisplayTopology,
    embedding: &SpatialEmbedding,
) -> Vec<[f64; 3]> {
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
                let t = if n <= 1 {
                    0.0
                } else {
                    i as f64 / (n - 1) as f64
                };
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
                let t = if n <= 1 {
                    0.0
                } else {
                    i as f64 / (n - 1) as f64
                };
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
            PacketTemplateToken::ByteLengthU16Be => out.extend_from_slice(&byte_len.to_be_bytes()),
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
#[serde(remote = "Self", tag = "kind", rename_all = "snake_case")]
pub enum DisplayTargetRegion {
    Pixel {
        index: usize,
    },
    Point {
        x: f64,
        y: f64,
        z: f64,
    },
    Range {
        start: usize,
        count: usize,
    },
    Rect {
        x: f64,
        y: f64,
        width: f64,
        height: f64,
    },
    Surface,
}

// Deserialized through `serde_json::Value`: serde buffers internally tagged,
// untagged and flattened input, and with serde_json `arbitrary_precision`
// (enabled workspace-wide) buffered floats arrive as maps that no `f32`/`f64`
// field accepts. `remote = "Self"` keeps the derived code as inherent fns.
impl<'de> serde::Deserialize<'de> for DisplayTargetRegion {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = <serde_json::Value as serde::Deserialize>::deserialize(deserializer)?;
        DisplayTargetRegion::deserialize(value).map_err(serde::de::Error::custom)
    }
}

impl serde::Serialize for DisplayTargetRegion {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        DisplayTargetRegion::serialize(self, serializer)
    }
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
    pub frame_edges: Arc<Mutex<Vec<WorldFrameEdge>>>,
    frame_edges_path: Option<PathBuf>,
}

impl Default for DisplayDriverRegistryState {
    fn default() -> Self {
        Self::with_frame_edges_path(frame_edges_path_from_env())
    }
}

impl DisplayDriverRegistryState {
    fn with_frame_edges_path(path: Option<PathBuf>) -> Self {
        let mut map = BTreeMap::new();
        for drv in builtin_display_driver_catalog() {
            map.insert(drv.id.clone(), drv);
        }
        let frame_edges = path
            .as_ref()
            .and_then(|path| {
                fs::read(path)
                    .ok()
                    .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            })
            .unwrap_or_default();
        Self {
            drivers: Arc::new(Mutex::new(map)),
            edges: Arc::new(Mutex::new(Vec::new())),
            frame_edges: Arc::new(Mutex::new(frame_edges)),
            frame_edges_path: path,
        }
    }
}

fn frame_edges_path_from_env() -> Option<PathBuf> {
    std::env::var_os("OZMA_WORLD_FRAME_EDGES_PATH")
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("OZMA_NODE_CONFIG_DIR")
                .map(|dir| PathBuf::from(dir).join("world-frame-edges.json"))
        })
}

fn save_frame_edges(path: &std::path::Path, edges: &[WorldFrameEdge]) -> std::io::Result<()> {
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(std::path::Path::new("."));
    fs::create_dir_all(parent)?;
    let bytes = serde_json::to_vec_pretty(edges).map_err(std::io::Error::other)?;
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let temp = parent.join(format!(".{name}.{}.tmp", std::process::id()));
    let result = (|| {
        use std::io::Write;
        let mut file = fs::File::create(&temp)?;
        file.write_all(&bytes)?;
        file.sync_all()?;
        fs::rename(&temp, path)?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(temp);
    }
    result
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

async fn list_drivers(
    State(state): State<DisplayDriverRegistryState>,
) -> Json<DriversListResponse> {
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

/// Composable 3D sub-part belonging to the World Model (mouse shell/wheel,
/// keycap, Stream Deck tile, desk surface, fan ring, bulb dome, helix, etc.).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct WorldPart3d {
    pub id: String,
    pub role: String,
    pub center_mm: [f64; 3],
    pub size_mm: [f64; 3],
    #[serde(default)]
    pub rotation_deg: [f64; 3],
    #[serde(default)]
    pub translucency: f64,
}

/// Physical light emitter & optical diffusion cone inside the World Model.
/// Connected to actual hardware LEDs/pixels via `WorldDeviceEdge` rather than
/// being owned by the device driver itself.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct WorldLedEmitter3d {
    pub emitter_id: String,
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
pub struct WorldObject3d {
    pub world_object_id: String,
    pub kind: String,
    #[serde(default)]
    pub site: Option<String>,
    #[serde(default)]
    pub space: Option<String>,
    #[serde(default)]
    pub zone: Option<String>,
    #[serde(default)]
    pub placement: Option<String>,
    #[serde(default)]
    pub mobile: bool,
    #[serde(default = "default_quality")]
    pub quality: String,
    #[serde(default)]
    pub pose_mm: [f64; 3],
    #[serde(default)]
    pub rotation_deg: [f64; 3],
    pub bounds_mm: [f64; 3],
    #[serde(default)]
    pub parts: Vec<WorldPart3d>,
    #[serde(default)]
    pub emitters: Vec<WorldLedEmitter3d>,
}

fn default_quality() -> String {
    "assumed".to_string()
}

/// Evidence attached to a value when producing world-model records. Kept
/// additive/optional so existing WorldObject3d JSON remains compatible.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct WorldValueEvidence {
    pub provenance: String,
    pub confidence: f64,
    /// Standard deviation in the value's declared unit; `None` means unknown.
    #[serde(default)]
    pub uncertainty: Option<f64>,
}

impl WorldValueEvidence {
    pub fn validate(&self) -> Result<(), &'static str> {
        if !self.confidence.is_finite() || !(0.0..=1.0).contains(&self.confidence) {
            return Err("confidence must be finite and within [0, 1]");
        }
        if self.uncertainty.is_some_and(|v| !v.is_finite() || v < 0.0) {
            return Err("uncertainty must be finite and non-negative when known");
        }
        Ok(())
    }
}

/// Graph edge connecting a 3D World Model emitter/part to a Device / DisplayDriverIR pixel.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorldDeviceEdge {
    pub id: String,
    pub world_object_id: String,
    pub emitter_id: String,
    pub device_id: String,
    pub led_index: usize,
}

/// Evaluate physical diffused RGB radiance `[r, g, b]` at any 3D world point
/// `sample_mm` by resolving each `WorldLedEmitter3d` through `WorldDeviceEdge`s.
pub fn simulate_world_diffusion_field(
    obj: &WorldObject3d,
    edges: &[WorldDeviceEdge],
    device_frames: &BTreeMap<String, Vec<[u8; 3]>>,
    sample_mm: [f64; 3],
) -> [f64; 3] {
    let mut accum = [0.0_f64; 3];
    for em in &obj.emitters {
        let Some(edge) = edges
            .iter()
            .find(|e| e.world_object_id == obj.world_object_id && e.emitter_id == em.emitter_id)
        else {
            continue;
        };
        let Some(pixels) = device_frames.get(&edge.device_id) else {
            continue;
        };
        let Some(&rgb) = pixels.get(edge.led_index) else {
            continue;
        };
        let r_max = if em.diffusion_radius_mm.is_finite() {
            em.diffusion_radius_mm.max(1.0)
        } else {
            continue;
        };
        if !em.position_mm.iter().all(|v| v.is_finite())
            || !em.normal_vec.iter().all(|v| v.is_finite())
            || !sample_mm.iter().all(|v| v.is_finite())
            || !obj.pose_mm.iter().all(|v| v.is_finite())
            || !obj.rotation_deg.iter().all(|v| v.is_finite())
            || !em.beam_half_angle_deg.is_finite()
        {
            continue;
        }
        let local = rotate_xyz(em.position_mm, obj.rotation_deg);
        let wx = obj.pose_mm[0] + local[0];
        let wy = obj.pose_mm[1] + local[1];
        let wz = obj.pose_mm[2] + local[2];
        let dx = sample_mm[0] - wx;
        let dy = sample_mm[1] - wy;
        let dz = sample_mm[2] - wz;
        let dist_sq = dx * dx + dy * dy + dz * dz;
        if !dist_sq.is_finite() {
            continue;
        }
        let sigma_sq = r_max * r_max * 0.5;
        let distance = dist_sq.sqrt();
        let normal = rotate_xyz(em.normal_vec, obj.rotation_deg);
        let normal_len =
            (normal[0] * normal[0] + normal[1] * normal[1] + normal[2] * normal[2]).sqrt();
        let beam = if distance <= 1.0e-9 {
            1.0
        } else if !normal_len.is_finite() || normal_len <= 1.0e-9 {
            0.0
        } else {
            let dot = (normal[0] * dx + normal[1] * dy + normal[2] * dz) / (normal_len * distance);
            let angle = em.beam_half_angle_deg.clamp(0.0, 180.0).to_radians();
            let edge_cos = angle.cos();
            if dot < edge_cos {
                0.0
            } else if edge_cos >= 1.0 - 1.0e-12 {
                1.0
            } else {
                (dot.clamp(-1.0, 1.0).acos() / angle.max(1.0e-12))
                    .cos()
                    .max(0.0)
            }
        };
        let weight = (-dist_sq / sigma_sq).exp() * beam;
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

fn rotate_xyz(v: [f64; 3], rotation_deg: [f64; 3]) -> [f64; 3] {
    let (sx, cx) = rotation_deg[0].to_radians().sin_cos();
    let (sy, cy) = rotation_deg[1].to_radians().sin_cos();
    let (sz, cz) = rotation_deg[2].to_radians().sin_cos();
    let x = [v[0], v[1] * cx - v[2] * sx, v[1] * sx + v[2] * cx];
    let y = [x[0] * cy + x[2] * sy, x[1], -x[0] * sy + x[2] * cy];
    [y[0] * cz - y[1] * sz, y[0] * sz + y[1] * cz, y[2]]
}

type Rotation3 = [[f64; 3]; 3];
fn rotation_matrix(r: [f64; 3]) -> Rotation3 {
    let (sx, cx) = r[0].to_radians().sin_cos();
    let (sy, cy) = r[1].to_radians().sin_cos();
    let (sz, cz) = r[2].to_radians().sin_cos();
    [
        [cz * cy, cz * sy * sx - sz * cx, cz * sy * cx + sz * sx],
        [sz * cy, sz * sy * sx + cz * cx, sz * sy * cx - cz * sx],
        [-sy, cy * sx, cy * cx],
    ]
}
fn multiply_rotation(a: Rotation3, b: Rotation3) -> Rotation3 {
    let mut o = [[0.0; 3]; 3];
    for i in 0..3 {
        for j in 0..3 {
            for k in 0..3 {
                o[i][j] += a[i][k] * b[k][j];
            }
        }
    }
    o
}
fn apply_rotation(r: Rotation3, v: [f64; 3]) -> [f64; 3] {
    [
        r[0][0] * v[0] + r[0][1] * v[1] + r[0][2] * v[2],
        r[1][0] * v[0] + r[1][1] * v[1] + r[1][2] * v[2],
        r[2][0] * v[0] + r[2][1] * v[1] + r[2][2] * v[2],
    ]
}

/// Example composable 3D World Model object for a multi-zone mouse (connectable
/// to any mouse device via `WorldDeviceEdge`s).
pub fn build_generic_mouse_world_object() -> WorldObject3d {
    WorldObject3d {
        world_object_id: "world-mouse-3d".to_string(),
        kind: "mouse".to_string(),
        site: Some("home".to_string()),
        space: Some("studio".to_string()),
        zone: Some("desk_area".to_string()),
        placement: Some("on_desk".to_string()),
        mobile: true,
        quality: "user".to_string(),
        pose_mm: [0.0, 0.0, 0.0],
        rotation_deg: [0.0, 0.0, 0.0],
        bounds_mm: [64.0, 125.0, 40.0],
        parts: vec![
            WorldPart3d {
                id: "shell".into(),
                role: "chassis".into(),
                center_mm: [32.0, 62.5, 20.0],
                size_mm: [64.0, 125.0, 40.0],
                rotation_deg: [0.0, 0.0, 0.0],
                translucency: 0.05,
            },
            WorldPart3d {
                id: "scroll-wheel".into(),
                role: "scroll_wheel".into(),
                center_mm: [32.0, 26.0, 34.0],
                size_mm: [8.0, 22.0, 12.0],
                rotation_deg: [0.0, 0.0, 0.0],
                translucency: 0.75,
            },
            WorldPart3d {
                id: "palm-logo".into(),
                role: "logo_diffuser".into(),
                center_mm: [32.0, 88.0, 36.0],
                size_mm: [18.0, 18.0, 2.0],
                rotation_deg: [-15.0, 0.0, 0.0],
                translucency: 0.85,
            },
        ],
        emitters: vec![
            WorldLedEmitter3d {
                emitter_id: "wheel-led".into(),
                position_mm: [32.0, 26.0, 30.0],
                normal_vec: [0.0, 0.0, 1.0],
                beam_half_angle_deg: 65.0,
                diffusion_radius_mm: 15.0,
            },
            WorldLedEmitter3d {
                emitter_id: "logo-led".into(),
                position_mm: [32.0, 88.0, 33.0],
                normal_vec: [0.0, 0.25, 0.97],
                beam_half_angle_deg: 70.0,
                diffusion_radius_mm: 18.0,
            },
            WorldLedEmitter3d {
                emitter_id: "underglow-led".into(),
                position_mm: [32.0, 118.0, 3.0],
                normal_vec: [0.0, 0.5, -0.86],
                beam_half_angle_deg: 80.0,
                diffusion_radius_mm: 24.0,
            },
        ],
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorldFrameKind {
    World,
    Room,
    Pod,
    Workstation,
    Desk,
    Rack,
    Object,
    Custom,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorldRelationship {
    // Ozma PhysicalLocation / RelativeLocation relationships (docs/routing/graph-primitives.md)
    #[default]
    On,
    Under,
    MountedOn,
    Inside,
    Beside,
    Above,
    Behind,
    InFrontOf,
    Attached,
    // Cross-system World Graph edges (power, control, optical, sync, calibration)
    PoweredBy,
    DrivenBy,
    Illuminates,
    OccludedBy,
    SyncedWith,
    Mirrors,
    AnchoredTo,
    ObservedBy,
}

/// Directed edge between frames of reference / entities in the World Model,
/// aligned with `RelativeLocation` (`parent_id`, `parent_type`, `relationship`,
/// `slot`, `offset`) and extended with power, optical, sync, and anchor edges.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct WorldFrameEdge {
    pub id: String,
    pub parent_frame_id: String,
    #[serde(default = "default_parent_type")]
    pub parent_type: String,
    pub child_frame_id: String,
    pub child_kind: WorldFrameKind,
    #[serde(default)]
    pub relationship: WorldRelationship,
    #[serde(default)]
    pub slot: Option<String>,
    #[serde(default)]
    pub translation_mm: [f64; 3],
    #[serde(default)]
    pub rotation_deg: [f64; 3],
}

fn default_parent_type() -> String {
    "space".to_string()
}

/// Resolve the world-space origin `[x, y, z]` of `target_frame_id` by walking
/// `WorldFrameEdge`s up the reference-frame hierarchy (with cycle guard).
pub fn resolve_frame_origin_mm(frame_edges: &[WorldFrameEdge], target_frame_id: &str) -> [f64; 3] {
    try_resolve_frame_origin_mm(frame_edges, target_frame_id).expect("invalid world frame graph")
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum WorldFrameGraphError {
    #[error("frame {0:?} has more than one parent edge")]
    DuplicateParent(String),
    #[error("duplicate frame edge id {0:?}")]
    DuplicateEdgeId(String),
    #[error("cycle in frame graph at {0:?}")]
    Cycle(String),
    #[error("frame graph exceeds maximum depth of {0}")]
    DepthExceeded(usize),
    #[error("frame edge {edge:?} contains non-finite transform values")]
    NonFiniteTransform { edge: String },
}

pub const WORLD_FRAME_MAX_DEPTH: usize = 32;

/// Resolve an origin while reporting malformed graphs instead of silently
/// selecting one parent or truncating a cycle/deep chain.
pub fn try_resolve_frame_origin_mm(
    frame_edges: &[WorldFrameEdge],
    target_frame_id: &str,
) -> Result<[f64; 3], WorldFrameGraphError> {
    let mut by_child = BTreeMap::new();
    let mut ids = std::collections::BTreeSet::new();
    for edge in frame_edges {
        if !ids.insert(&edge.id) {
            return Err(WorldFrameGraphError::DuplicateEdgeId(edge.id.clone()));
        }
        if by_child
            .insert(edge.child_frame_id.as_str(), edge)
            .is_some()
        {
            return Err(WorldFrameGraphError::DuplicateParent(
                edge.child_frame_id.clone(),
            ));
        }
        if !edge
            .translation_mm
            .iter()
            .chain(edge.rotation_deg.iter())
            .all(|v| v.is_finite())
        {
            return Err(WorldFrameGraphError::NonFiniteTransform {
                edge: edge.id.clone(),
            });
        }
    }
    let mut chain = Vec::new();
    let mut cur = target_frame_id;
    let mut visited = std::collections::BTreeSet::new();
    for depth in 0..=WORLD_FRAME_MAX_DEPTH {
        if !visited.insert(cur) {
            return Err(WorldFrameGraphError::Cycle(cur.to_string()));
        }
        let Some(edge) = by_child.get(cur).copied() else {
            break;
        };
        if depth == WORLD_FRAME_MAX_DEPTH {
            return Err(WorldFrameGraphError::DepthExceeded(WORLD_FRAME_MAX_DEPTH));
        }
        chain.push(edge);
        cur = &edge.parent_frame_id;
    }
    let mut pos = [0.0_f64; 3];
    let mut orientation = rotation_matrix([0.0; 3]);
    for edge in chain.into_iter().rev() {
        let translated = apply_rotation(orientation, edge.translation_mm);
        pos = [
            pos[0] + translated[0],
            pos[1] + translated[1],
            pos[2] + translated[2],
        ];
        orientation = multiply_rotation(orientation, rotation_matrix(edge.rotation_deg));
    }
    Ok(pos)
}

#[derive(Serialize)]
struct WorldFrameEdgesResponse {
    frame_edges: Vec<WorldFrameEdge>,
}

async fn list_world_frame_edges(
    State(state): State<DisplayDriverRegistryState>,
) -> Json<WorldFrameEdgesResponse> {
    let guard = state.frame_edges.lock().unwrap_or_else(|e| e.into_inner());
    Json(WorldFrameEdgesResponse {
        frame_edges: guard.clone(),
    })
}

async fn upsert_world_frame_edge(
    State(state): State<DisplayDriverRegistryState>,
    Json(edge): Json<WorldFrameEdge>,
) -> Result<(StatusCode, Json<WorldFrameEdge>), (StatusCode, Json<serde_json::Value>)> {
    let mut guard = state.frame_edges.lock().unwrap_or_else(|e| e.into_inner());
    let mut candidate = guard.clone();
    if let Some(existing) = candidate.iter_mut().find(|e| e.id == edge.id) {
        *existing = edge.clone();
    } else {
        candidate.push(edge.clone());
    }
    if let Err(error) = validate_world_frame_graph(&candidate) {
        return Err((
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"error": error.to_string()})),
        ));
    }
    if let Some(path) = &state.frame_edges_path {
        save_frame_edges(path, &candidate).map_err(|_| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({"error": "failed to persist frame edges"})),
            )
        })?;
    }
    *guard = candidate;
    Ok((StatusCode::OK, Json(edge)))
}

/// Validate graph-wide invariants independent of which frame will be resolved.
fn validate_world_frame_graph(edges: &[WorldFrameEdge]) -> Result<(), WorldFrameGraphError> {
    let mut ids = std::collections::BTreeSet::new();
    let mut children = BTreeMap::new();
    for edge in edges {
        if !ids.insert(&edge.id) {
            return Err(WorldFrameGraphError::DuplicateEdgeId(edge.id.clone()));
        }
        if children
            .insert(edge.child_frame_id.as_str(), edge)
            .is_some()
        {
            return Err(WorldFrameGraphError::DuplicateParent(
                edge.child_frame_id.clone(),
            ));
        }
        if !edge
            .translation_mm
            .iter()
            .chain(edge.rotation_deg.iter())
            .all(|v| v.is_finite())
        {
            return Err(WorldFrameGraphError::NonFiniteTransform {
                edge: edge.id.clone(),
            });
        }
    }
    for edge in edges {
        let mut current = edge.child_frame_id.as_str();
        let mut visited = std::collections::BTreeSet::new();
        for depth in 0..=WORLD_FRAME_MAX_DEPTH {
            if !visited.insert(current) {
                return Err(WorldFrameGraphError::Cycle(current.to_owned()));
            }
            let Some(parent_edge) = children.get(current).copied() else {
                break;
            };
            if depth == WORLD_FRAME_MAX_DEPTH {
                return Err(WorldFrameGraphError::DepthExceeded(WORLD_FRAME_MAX_DEPTH));
            }
            current = &parent_edge.parent_frame_id;
        }
    }
    Ok(())
}

async fn get_world_object3d(
    AxumPath(id): AxumPath<String>,
) -> Result<Json<WorldObject3d>, StatusCode> {
    if id == "world-mouse-3d" {
        Ok(Json(build_generic_mouse_world_object()))
    } else {
        Err(StatusCode::NOT_FOUND)
    }
}

pub fn display_driver_ir_router() -> Router {
    let state = DisplayDriverRegistryState::default();
    Router::new()
        .route("/api/v1/node/display-drivers", get(list_drivers))
        .route(
            "/api/v1/node/display-drivers/register",
            post(register_driver),
        )
        .route("/api/v1/node/display-drivers/{id}", delete(delete_driver))
        .route("/api/v1/node/world/objects/{id}", get(get_world_object3d))
        .route(
            "/api/v1/node/world/frames/edges",
            get(list_world_frame_edges).post(upsert_world_frame_edge),
        )
        .route(
            "/api/v1/node/display-drivers/edges",
            get(list_edges).post(upsert_edge),
        )
        .route(
            "/api/v1/node/display-drivers/render",
            post(render_driver_preview),
        )
        .with_state(state)
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::http::Request;
    use tower::ServiceExt;

    #[test]
    fn rotations_apply_to_emitters_and_nested_frame_translations() {
        let rotated = rotate_xyz([1.0, 0.0, 0.0], [0.0, 0.0, 90.0]);
        assert!(rotated[0].abs() < 1e-9 && (rotated[1] - 1.0).abs() < 1e-9);
        let edges = vec![
            WorldFrameEdge {
                id: "a".into(),
                parent_frame_id: "world".into(),
                parent_type: "world".into(),
                child_frame_id: "parent".into(),
                child_kind: WorldFrameKind::Object,
                relationship: WorldRelationship::On,
                slot: None,
                translation_mm: [10.0, 0.0, 0.0],
                rotation_deg: [0.0, 0.0, 90.0],
            },
            WorldFrameEdge {
                id: "b".into(),
                parent_frame_id: "parent".into(),
                parent_type: "object".into(),
                child_frame_id: "child".into(),
                child_kind: WorldFrameKind::Object,
                relationship: WorldRelationship::On,
                slot: None,
                translation_mm: [5.0, 0.0, 0.0],
                rotation_deg: [0.0, 0.0, 0.0],
            },
        ];
        let p = resolve_frame_origin_mm(&edges, "child");
        assert!(
            (p[0] - 10.0).abs() < 1e-9 && (p[1] - 5.0).abs() < 1e-9,
            "resolved origin was {p:?}"
        );
    }

    #[test]
    fn frame_resolver_reports_duplicate_parent_cycle_and_depth() {
        let edge = |id: &str, parent: &str, child: &str| WorldFrameEdge {
            id: id.into(),
            parent_frame_id: parent.into(),
            parent_type: "world".into(),
            child_frame_id: child.into(),
            child_kind: WorldFrameKind::Object,
            relationship: WorldRelationship::On,
            slot: None,
            translation_mm: [1.0, 0.0, 0.0],
            rotation_deg: [0.0; 3],
        };
        assert!(matches!(
            try_resolve_frame_origin_mm(&[edge("a", "root", "x"), edge("b", "root2", "x")], "x"),
            Err(WorldFrameGraphError::DuplicateParent(_))
        ));
        assert!(matches!(
            try_resolve_frame_origin_mm(&[edge("a", "b", "a"), edge("b", "a", "b")], "a"),
            Err(WorldFrameGraphError::Cycle(_))
        ));
        let deep: Vec<_> = (0..=WORLD_FRAME_MAX_DEPTH)
            .map(|i| edge(&format!("e{i}"), &format!("f{i}"), &format!("f{}", i + 1)))
            .collect();
        assert_eq!(
            try_resolve_frame_origin_mm(&deep, &format!("f{WORLD_FRAME_MAX_DEPTH}")),
            Ok([WORLD_FRAME_MAX_DEPTH as f64, 0.0, 0.0])
        );
        assert_eq!(
            try_resolve_frame_origin_mm(&deep, &format!("f{}", WORLD_FRAME_MAX_DEPTH + 1)),
            Err(WorldFrameGraphError::DepthExceeded(WORLD_FRAME_MAX_DEPTH))
        );
    }

    #[test]
    fn evidence_keeps_unknown_uncertainty_and_validates_ranges() {
        let evidence = WorldValueEvidence {
            provenance: "user_observation".into(),
            confidence: 0.7,
            uncertainty: None,
        };
        assert!(evidence.validate().is_ok());
        assert!(serde_json::from_str::<WorldValueEvidence>(
            &serde_json::to_string(&evidence).unwrap()
        )
        .unwrap()
        .uncertainty
        .is_none());
        assert!(WorldValueEvidence {
            confidence: 1.1,
            ..evidence
        }
        .validate()
        .is_err());
    }

    #[test]
    fn optical_beam_rejects_behind_emitter_and_handles_zero_distance() {
        let mut object = build_generic_mouse_world_object();
        object.emitters.truncate(1);
        object.emitters[0].normal_vec = [0.0, 0.0, 1.0];
        let edges = [WorldDeviceEdge {
            id: "e".into(),
            world_object_id: object.world_object_id.clone(),
            emitter_id: "wheel-led".into(),
            device_id: "d".into(),
            led_index: 0,
        }];
        let frames = BTreeMap::from([("d".into(), vec![[255, 0, 0]])]);
        assert_eq!(
            simulate_world_diffusion_field(&object, &edges, &frames, [32.0, 26.0, -100.0]),
            [0.0; 3]
        );
        assert!(
            simulate_world_diffusion_field(
                &object,
                &edges,
                &frames,
                object.emitters[0].position_mm
            )[0] > 0.0
        );
    }

    #[test]
    fn optical_emitter_pose_rotation_changes_world_position() {
        let mut object = build_generic_mouse_world_object();
        object.emitters.truncate(1);
        object.emitters[0].normal_vec = [0.0, 0.0, 1.0];
        object.rotation_deg = [0.0, 0.0, 90.0];
        let edges = [WorldDeviceEdge {
            id: "e".into(),
            world_object_id: object.world_object_id.clone(),
            emitter_id: "wheel-led".into(),
            device_id: "d".into(),
            led_index: 0,
        }];
        let frames = BTreeMap::from([("d".into(), vec![[255, 0, 0]])]);
        let at_rotated_emitter = [-26.0, 32.0, 30.0];
        assert!(
            simulate_world_diffusion_field(&object, &edges, &frames, at_rotated_emitter)[0] > 250.0
        );
        assert_eq!(
            simulate_world_diffusion_field(&object, &edges, &frames, [32.0, 26.0, 30.0]),
            [0.0; 3]
        );
    }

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

        let mouse = build_generic_mouse_world_object();
        assert_eq!(mouse.kind, "mouse");
        assert_eq!(mouse.emitters.len(), 3);
        let edges = vec![WorldDeviceEdge {
            id: "we-1".into(),
            world_object_id: mouse.world_object_id.clone(),
            emitter_id: "wheel-led".into(),
            device_id: "my-mouse".into(),
            led_index: 0,
        }];
        let mut frames = BTreeMap::new();
        frames.insert("my-mouse".into(), vec![[0, 200, 255]]);
        let at_wheel =
            simulate_world_diffusion_field(&mouse, &edges, &frames, mouse.emitters[0].position_mm);
        assert!(at_wheel[2] > 250.0);

        let frame_edges = vec![
            WorldFrameEdge {
                id: "f1".into(),
                parent_frame_id: "world".into(),
                parent_type: "world".into(),
                child_frame_id: "room:studio".into(),
                child_kind: WorldFrameKind::Room,
                relationship: WorldRelationship::Inside,
                slot: None,
                translation_mm: [1000.0, 2000.0, 0.0],
                rotation_deg: [0.0, 0.0, 0.0],
            },
            WorldFrameEdge {
                id: "f2".into(),
                parent_frame_id: "room:studio".into(),
                parent_type: "space".into(),
                child_frame_id: "pod:alpha".into(),
                child_kind: WorldFrameKind::Pod,
                relationship: WorldRelationship::Inside,
                slot: Some("north_bay".into()),
                translation_mm: [500.0, 100.0, 0.0],
                rotation_deg: [0.0, 0.0, 0.0],
            },
            WorldFrameEdge {
                id: "f3".into(),
                parent_frame_id: "pod:alpha".into(),
                parent_type: "pod".into(),
                child_frame_id: "workstation:main".into(),
                child_kind: WorldFrameKind::Workstation,
                relationship: WorldRelationship::On,
                slot: Some("surface".into()),
                translation_mm: [100.0, 50.0, 750.0],
                rotation_deg: [0.0, 0.0, 0.0],
            },
        ];
        let origin = resolve_frame_origin_mm(&frame_edges, "workstation:main");
        assert_eq!(origin, [1600.0, 2150.0, 750.0]);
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
                        serde_json::json!({"driver_id": "wled-drgbw", "pixels": [[10, 20, 30]]})
                            .to_string(),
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

    #[tokio::test]
    async fn world_frame_edges_persist_and_reload() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("frames.json");
        let state = DisplayDriverRegistryState::with_frame_edges_path(Some(path.clone()));
        let app = Router::new()
            .route(
                "/edges",
                get(list_world_frame_edges).post(upsert_world_frame_edge),
            )
            .with_state(state);
        let payload = serde_json::json!({
            "id":"desk-edge", "parent_frame_id":"room", "parent_type":"room",
            "child_frame_id":"desk", "child_kind":"desk", "relationship":"inside",
            "translation_mm":[1.0,2.0,3.0], "rotation_deg":[0.0,0.0,0.0]
        });
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/edges")
                    .header("content-type", "application/json")
                    .body(Body::from(payload.to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let saved: Vec<WorldFrameEdge> = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        assert_eq!(saved.len(), 1);
        let restarted = DisplayDriverRegistryState::with_frame_edges_path(Some(path));
        assert_eq!(
            restarted.frame_edges.lock().unwrap().as_slice(),
            saved.as_slice()
        );
    }

    #[test]
    fn frame_edge_save_failure_does_not_replace_candidate_state() {
        let dir = tempfile::tempdir().unwrap();
        let parent_file = dir.path().join("not-a-directory");
        fs::write(&parent_file, b"x").unwrap();
        let state =
            DisplayDriverRegistryState::with_frame_edges_path(Some(parent_file.join("edges.json")));
        assert!(save_frame_edges(state.frame_edges_path.as_ref().unwrap(), &[]).is_err());
        assert!(state.frame_edges.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn frame_edge_upsert_rejects_invalid_candidate_atomically() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("frames.json");
        let state = DisplayDriverRegistryState::with_frame_edges_path(Some(path.clone()));
        let app = Router::new()
            .route(
                "/edges",
                get(list_world_frame_edges).post(upsert_world_frame_edge),
            )
            .with_state(state);
        let payload = |id: &str, parent: &str, child: &str| {
            serde_json::json!({
                "id": id,
                "parent_frame_id": parent,
                "parent_type": "world",
                "child_frame_id": child,
                "child_kind": "object",
                "relationship": "on",
                "translation_mm": [0.0, 0.0, 0.0],
                "rotation_deg": [0.0, 0.0, 0.0]
            })
        };
        for (id, parent, child, expected) in [
            ("a", "b", "a", StatusCode::OK),
            ("b", "a", "b", StatusCode::BAD_REQUEST),
        ] {
            let response = app
                .clone()
                .oneshot(
                    Request::builder()
                        .method("POST")
                        .uri("/edges")
                        .header("content-type", "application/json")
                        .body(Body::from(payload(id, parent, child).to_string()))
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(response.status(), expected);
        }
        let response = app
            .oneshot(
                Request::builder()
                    .uri("/edges")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        let edges: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(edges["frame_edges"].as_array().unwrap().len(), 1);
        let saved: Vec<WorldFrameEdge> = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        assert_eq!(saved.len(), 1);
        assert_eq!(saved[0].id, "a");
    }
}
