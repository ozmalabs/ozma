// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Native 3D Spatial RGB Canvas Graph & Driver Engine for `ozma-node`.
//!
//! The underlying spatial canvas is three-dimensional (`canvas_w x canvas_h x
//! canvas_d`) and can always be projected/presented as a 2D plane (`TwoD`
//! orthographic view or `ThreeD` volumetric view). Supports affine 3D LED
//! coordinate sampling, per-device color-order swizzle and gamma correction,
//! declarative protocol packet framing (WLED DRGB, DDP, Art-Net DMX, Adalight,
//! USB HID chunked reports), and Axum control/inspection endpoints.

use std::collections::BTreeMap;
use std::f64::consts::PI;
use std::sync::{Arc, Mutex};

use axum::extract::State;
use axum::http::StatusCode;
use axum::routing::get;
use axum::{Json, Router};
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ColorOrder {
    #[default]
    Rgb,
    Grb,
    Bgr,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CanvasPresentationMode {
    #[default]
    #[serde(rename = "2d")]
    TwoD,
    #[serde(rename = "3d")]
    ThreeD,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RgbDriverKind {
    #[default]
    WledUdp,
    DdpUdp,
    ArtNetUdp,
    AdalightSerial,
    UsbHid,
    DeviceIr,
    SysfsLed,
    OpenRgbTcp,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct LedPoint {
    pub x: f64,
    pub y: f64,
    #[serde(default)]
    pub z: f64,
    #[serde(default)]
    pub name: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RgbCanvasDevice {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub vid: Option<u16>,
    #[serde(default)]
    pub pid: Option<u16>,
    #[serde(default)]
    pub room_id: Option<String>,
    #[serde(default)]
    pub location_id: Option<String>,
    #[serde(default)]
    pub zone_id: Option<String>,
    #[serde(default)]
    pub x: f64,
    #[serde(default)]
    pub y: f64,
    #[serde(default)]
    pub z: f64,
    #[serde(default = "default_device_dim")]
    pub width: f64,
    #[serde(default = "default_device_dim")]
    pub height: f64,
    #[serde(default = "default_device_dim")]
    pub depth: f64,
    /// Z-axis rotation in degrees (matches 2D canvas rotation).
    #[serde(default)]
    pub rotation_deg: f64,
    /// X-axis pitch in degrees for 3D placement.
    #[serde(default)]
    pub rotation_x_deg: f64,
    /// Y-axis yaw in degrees for 3D placement.
    #[serde(default)]
    pub rotation_y_deg: f64,
    #[serde(default = "default_scale")]
    pub scale: f64,
    #[serde(default = "default_brightness")]
    pub brightness: f64,
    #[serde(default = "default_gamma")]
    pub gamma: f64,
    #[serde(default)]
    pub color_order: ColorOrder,
    #[serde(default)]
    pub driver: RgbDriverKind,
    #[serde(default)]
    pub endpoint: Option<String>,
    #[serde(default)]
    pub leds: Vec<LedPoint>,
}

fn default_device_dim() -> f64 {
    10.0
}

fn default_scale() -> f64 {
    1.0
}

fn default_brightness() -> f64 {
    1.0
}

fn default_gamma() -> f64 {
    2.2
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RgbCanvasLayout {
    #[serde(default)]
    pub room_id: Option<String>,
    #[serde(default)]
    pub location_id: Option<String>,
    #[serde(default)]
    pub coordinate_frame: Option<String>,
    #[serde(default = "default_canvas_w")]
    pub canvas_w: f64,
    #[serde(default = "default_canvas_h")]
    pub canvas_h: f64,
    #[serde(default = "default_canvas_d")]
    pub canvas_d: f64,
    #[serde(default)]
    pub presentation_mode: CanvasPresentationMode,
    #[serde(default)]
    pub devices: Vec<RgbCanvasDevice>,
}

fn default_canvas_w() -> f64 {
    320.0
}

fn default_canvas_h() -> f64 {
    200.0
}

fn default_canvas_d() -> f64 {
    100.0
}

impl Default for RgbCanvasLayout {
    fn default() -> Self {
        Self {
            room_id: None,
            location_id: None,
            coordinate_frame: Some("room_3d".to_string()),
            canvas_w: default_canvas_w(),
            canvas_h: default_canvas_h(),
            canvas_d: default_canvas_d(),
            presentation_mode: CanvasPresentationMode::TwoD,
            devices: Vec::new(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RgbCanvasEffect {
    #[serde(default = "default_preset")]
    pub preset: String,
    #[serde(default = "default_color")]
    pub color: [u8; 3],
    #[serde(default)]
    pub phase: f64,
    #[serde(default)]
    pub audio_level: f64,
    #[serde(default)]
    pub speed: f64,
    #[serde(default)]
    pub params: BTreeMap<String, serde_json::Value>,
}

fn default_preset() -> String {
    "rainbow_wave".to_string()
}

fn default_color() -> [u8; 3] {
    [0, 180, 255]
}

impl Default for RgbCanvasEffect {
    fn default() -> Self {
        Self {
            preset: default_preset(),
            color: default_color(),
            phase: 0.0,
            audio_level: 0.0,
            speed: 1.0,
            params: BTreeMap::new(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RgbDriverDescriptor {
    pub kind: RgbDriverKind,
    pub name: String,
    pub transport: String,
    pub default_port_or_path: String,
    pub max_leds_per_packet: usize,
    pub supports_hotplug: bool,
}

pub fn builtin_driver_descriptors() -> Vec<RgbDriverDescriptor> {
    vec![
        RgbDriverDescriptor {
            kind: RgbDriverKind::WledUdp,
            name: "WLED DRGB UDP".to_string(),
            transport: "udp".to_string(),
            default_port_or_path: "21324".to_string(),
            max_leds_per_packet: 490,
            supports_hotplug: false,
        },
        RgbDriverDescriptor {
            kind: RgbDriverKind::DdpUdp,
            name: "Distributed Display Protocol (DDP)".to_string(),
            transport: "udp".to_string(),
            default_port_or_path: "4048".to_string(),
            max_leds_per_packet: 480,
            supports_hotplug: false,
        },
        RgbDriverDescriptor {
            kind: RgbDriverKind::ArtNetUdp,
            name: "Art-Net DMX512 UDP".to_string(),
            transport: "udp".to_string(),
            default_port_or_path: "6454".to_string(),
            max_leds_per_packet: 170,
            supports_hotplug: false,
        },
        RgbDriverDescriptor {
            kind: RgbDriverKind::AdalightSerial,
            name: "Adalight Serial".to_string(),
            transport: "serial".to_string(),
            default_port_or_path: "/dev/ttyUSB0".to_string(),
            max_leds_per_packet: 512,
            supports_hotplug: true,
        },
        RgbDriverDescriptor {
            kind: RgbDriverKind::UsbHid,
            name: "Declarative USB HID RGB".to_string(),
            transport: "hidraw".to_string(),
            default_port_or_path: "/dev/hidraw0".to_string(),
            max_leds_per_packet: 64,
            supports_hotplug: true,
        },
        RgbDriverDescriptor {
            kind: RgbDriverKind::DeviceIr,
            name: "Ozma Device-IR Peripheral".to_string(),
            transport: "device_ir".to_string(),
            default_port_or_path: "ozma-device-ir".to_string(),
            max_leds_per_packet: 512,
            supports_hotplug: true,
        },
        RgbDriverDescriptor {
            kind: RgbDriverKind::SysfsLed,
            name: "Linux sysfs Multicolor LED".to_string(),
            transport: "sysfs".to_string(),
            default_port_or_path: "/sys/class/leds".to_string(),
            max_leds_per_packet: 64,
            supports_hotplug: true,
        },
        RgbDriverDescriptor {
            kind: RgbDriverKind::OpenRgbTcp,
            name: "OpenRGB SDK TCP".to_string(),
            transport: "tcp".to_string(),
            default_port_or_path: "6742".to_string(),
            max_leds_per_packet: 1024,
            supports_hotplug: false,
        },
    ]
}

/// Transform a local device LED coordinate into global 3D canvas coordinates `(x, y, z)`.
///
/// Applies uniform `device.scale`, rotates around the device's local center
/// `(width / 2, height / 2, depth / 2)` by `(rotation_x_deg, rotation_y_deg,
/// rotation_deg)` in degrees (intrinsic Z-then-Y-then-X), and translates by
/// `(device.x, device.y, device.z)`.
pub fn transform_led_to_canvas_3d(device: &RgbCanvasDevice, led: &LedPoint) -> (f64, f64, f64) {
    let cx = device.width * 0.5;
    let cy = device.height * 0.5;
    let cz = device.depth * 0.5;
    let mut x = (led.x - cx) * device.scale;
    let mut y = (led.y - cy) * device.scale;
    let mut z = (led.z - cz) * device.scale;

    // Roll/yaw in 2D plane (Z axis)
    let rz = device.rotation_deg * PI / 180.0;
    if rz.abs() > 1e-12 {
        let (sin_z, cos_z) = rz.sin_cos();
        let nx = x * cos_z - y * sin_z;
        let ny = x * sin_z + y * cos_z;
        x = nx;
        y = ny;
    }

    // Yaw around Y axis
    let ry = device.rotation_y_deg * PI / 180.0;
    if ry.abs() > 1e-12 {
        let (sin_y, cos_y) = ry.sin_cos();
        let nx = x * cos_y + z * sin_y;
        let nz = -x * sin_y + z * cos_y;
        x = nx;
        z = nz;
    }

    // Pitch around X axis
    let rx = device.rotation_x_deg * PI / 180.0;
    if rx.abs() > 1e-12 {
        let (sin_x, cos_x) = rx.sin_cos();
        let ny = y * cos_x - z * sin_x;
        let nz = y * sin_x + z * cos_x;
        y = ny;
        z = nz;
    }

    (
        device.x + x + cx * device.scale,
        device.y + y + cy * device.scale,
        device.z + z + cz * device.scale,
    )
}

/// Orthographic 2D projection of a device LED onto the `(x, y)` presentation plane.
pub fn transform_led_to_canvas(device: &RgbCanvasDevice, led: &LedPoint) -> (f64, f64) {
    let (gx, gy, _gz) = transform_led_to_canvas_3d(device, led);
    (gx, gy)
}

fn hsv_to_rgb(h: f64, s: f64, v: f64) -> [u8; 3] {
    let h = ((h % 1.0) + 1.0) % 1.0;
    let i = (h * 6.0).floor() as i32;
    let f = h * 6.0 - i as f64;
    let p = v * (1.0 - s);
    let q = v * (1.0 - f * s);
    let t = v * (1.0 - (1.0 - f) * s);
    let (r, g, b) = match i.rem_euclid(6) {
        0 => (v, t, p),
        1 => (q, v, p),
        2 => (p, v, t),
        3 => (p, q, v),
        4 => (t, p, v),
        _ => (v, p, q),
    };
    [
        (r.clamp(0.0, 1.0) * 255.0).round() as u8,
        (g.clamp(0.0, 1.0) * 255.0).round() as u8,
        (b.clamp(0.0, 1.0) * 255.0).round() as u8,
    ]
}

/// Apply brightness scaling, gamma correction, and color-order swizzle.
pub fn apply_color_order_and_gamma(
    rgb: [u8; 3],
    brightness: f64,
    gamma: f64,
    order: ColorOrder,
) -> [u8; 3] {
    let b = brightness.clamp(0.0, 1.0);
    let g = if gamma <= 0.05 { 1.0 } else { gamma };
    let correct = |c: u8| -> u8 {
        let lin = (c as f64 / 255.0) * b;
        (lin.clamp(0.0, 1.0).powf(g) * 255.0).round() as u8
    };
    let r = correct(rgb[0]);
    let gr = correct(rgb[1]);
    let bl = correct(rgb[2]);
    match order {
        ColorOrder::Rgb => [r, gr, bl],
        ColorOrder::Grb => [gr, r, bl],
        ColorOrder::Bgr => [bl, gr, r],
    }
}

fn evaluate_effect_at_3d(nx: f64, ny: f64, nz: f64, effect: &RgbCanvasEffect) -> [u8; 3] {
    let phase = effect.phase;
    match effect.preset.as_str() {
        "solid" => effect.color,
        "aurora" => {
            let wave = ((nx * 2.5 + nz * 1.5 + phase).sin()
                + (ny * 3.0 - phase * 0.7).cos())
                * 0.25
                + 0.5;
            hsv_to_rgb(0.35 + wave * 0.35, 0.85, 0.95)
        }
        "audio_spectrum_ring" => {
            let dx = nx - 0.5;
            let dy = ny - 0.5;
            let dz = nz - 0.5;
            let dist = (dx * dx + dy * dy + dz * dz).sqrt() * 2.0;
            let level = effect.audio_level.clamp(0.0, 1.0);
            let intensity = if dist <= level.max(0.15) { 1.0 } else { 0.12 };
            let hue = (dy.atan2(dx) / (2.0 * PI) + nz * 0.15 + phase * 0.1).rem_euclid(1.0);
            hsv_to_rgb(hue, 0.9, intensity)
        }
        "ambilight" => {
            let edge = ((nx - 0.5).abs().max((ny - 0.5).abs()).max((nz - 0.5).abs()) * 2.0)
                .clamp(0.25, 1.0);
            [
                ((effect.color[0] as f64) * edge).round() as u8,
                ((effect.color[1] as f64) * edge).round() as u8,
                ((effect.color[2] as f64) * edge).round() as u8,
            ]
        }
        _ => {
            // Default: volumetric 3D rainbow_wave (reduces to 2D wave when nz is constant).
            let hue = (nx * 0.7 + ny * 0.2 + nz * 0.1 + phase).rem_euclid(1.0);
            hsv_to_rgb(hue, 1.0, 1.0)
        }
    }
}

/// Sample the current 3D canvas effect for every device and LED in the layout.
pub fn sample_canvas_frame(
    layout: &RgbCanvasLayout,
    effect: &RgbCanvasEffect,
) -> BTreeMap<String, Vec<[u8; 3]>> {
    let w = layout.canvas_w.max(1.0);
    let h = layout.canvas_h.max(1.0);
    let d = layout.canvas_d.max(1.0);
    let mut out = BTreeMap::new();
    for dev in &layout.devices {
        let mut pixels = Vec::with_capacity(dev.leds.len());
        for led in &dev.leds {
            let (gx, gy, gz) = transform_led_to_canvas_3d(dev, led);
            let nx = (gx / w).clamp(0.0, 1.0);
            let ny = (gy / h).clamp(0.0, 1.0);
            let nz = (gz / d).clamp(0.0, 1.0);
            let raw = evaluate_effect_at_3d(nx, ny, nz, effect);
            pixels.push(apply_color_order_and_gamma(
                raw,
                dev.brightness,
                dev.gamma,
                dev.color_order,
            ));
        }
        out.insert(dev.id.clone(), pixels);
    }
    out
}

/// Encode a WLED DRGB UDP packet (`[0x02, timeout_s, R, G, B, ...]`).
pub fn encode_wled_drgb(pixels: &[[u8; 3]], timeout_s: u8) -> Vec<u8> {
    let mut buf = Vec::with_capacity(2 + pixels.len() * 3);
    buf.push(0x02);
    buf.push(timeout_s.max(1));
    for p in pixels {
        buf.extend_from_slice(p);
    }
    buf
}

/// Encode a DDP (Distributed Display Protocol) v1 UDP packet.
pub fn encode_ddp_packet(pixels: &[[u8; 3]], offset_bytes: u32, push: bool) -> Vec<u8> {
    let data_len = (pixels.len() * 3).min(u16::MAX as usize) as u16;
    let flags1 = 0x40 | if push { 0x01 } else { 0x00 }; // VER1 | PUSH
    let mut buf = Vec::with_capacity(10 + data_len as usize);
    buf.push(flags1);
    buf.push(0x00); // sequence / flags2
    buf.push(0x01); // RGB 8-bit
    buf.push(0x01); // destination ID 1
    buf.extend_from_slice(&offset_bytes.to_be_bytes());
    buf.extend_from_slice(&data_len.to_be_bytes());
    for p in pixels.iter().take((data_len / 3) as usize) {
        buf.extend_from_slice(p);
    }
    buf
}

/// Encode an Art-Net DMX512 UDP packet (OpDmx `0x5000`, up to 170 RGB LEDs).
pub fn encode_artnet_dmx(universe: u16, sequence: u8, pixels: &[[u8; 3]]) -> Vec<u8> {
    let max_leds = pixels.len().min(170);
    let dmx_len = (max_leds * 3) as u16;
    let mut buf = Vec::with_capacity(18 + dmx_len as usize);
    buf.extend_from_slice(b"Art-Net\0");
    buf.extend_from_slice(&0x5000u16.to_le_bytes()); // OpDmx
    buf.extend_from_slice(&14u16.to_be_bytes()); // ProtVer 14
    buf.push(sequence);
    buf.push(0x00); // physical
    buf.extend_from_slice(&universe.to_le_bytes());
    buf.extend_from_slice(&dmx_len.to_be_bytes());
    for p in pixels.iter().take(max_leds) {
        buf.extend_from_slice(p);
    }
    buf
}

/// Encode an Adalight serial frame (`"Ada" + hi + lo + chk + RGB...`).
pub fn encode_adalight(pixels: &[[u8; 3]]) -> Vec<u8> {
    let count = pixels.len().saturating_sub(1) as u16;
    let hi = (count >> 8) as u8;
    let lo = (count & 0xff) as u8;
    let chk = hi ^ lo ^ 0x55;
    let mut buf = Vec::with_capacity(6 + pixels.len() * 3);
    buf.extend_from_slice(b"Ada");
    buf.push(hi);
    buf.push(lo);
    buf.push(chk);
    for p in pixels {
        buf.extend_from_slice(p);
    }
    buf
}

/// Frame pixels into fixed-size declarative USB HID reports:
/// `[report_id, chunk_index, led_count, R, G, B, ..., 0x00 padding]`.
pub fn encode_hid_rgb_chunks(
    report_id: u8,
    packet_len: usize,
    chunk_leds: usize,
    pixels: &[[u8; 3]],
) -> Vec<Vec<u8>> {
    let per_chunk = chunk_leds.max(1);
    let total_len = packet_len.max(3 + per_chunk * 3);
    pixels
        .chunks(per_chunk)
        .enumerate()
        .map(|(idx, chunk)| {
            let mut pkt = vec![0u8; total_len];
            pkt[0] = report_id;
            pkt[1] = (idx & 0xff) as u8;
            pkt[2] = (chunk.len() & 0xff) as u8;
            for (i, p) in chunk.iter().enumerate() {
                let off = 3 + i * 3;
                pkt[off] = p[0];
                pkt[off + 1] = p[1];
                pkt[off + 2] = p[2];
            }
            pkt
        })
        .collect()
}

pub trait RgbDriver: Send + Sync {
    fn kind(&self) -> RgbDriverKind;
    fn push_frame(&self, device_id: &str, pixels: &[[u8; 3]]) -> Result<(), String>;
}

#[derive(Default)]
pub struct MemoryRgbDriver {
    pub frames: Mutex<BTreeMap<String, Vec<[u8; 3]>>>,
}

impl RgbDriver for MemoryRgbDriver {
    fn kind(&self) -> RgbDriverKind {
        RgbDriverKind::DeviceIr
    }

    fn push_frame(&self, device_id: &str, pixels: &[[u8; 3]]) -> Result<(), String> {
        let mut guard = self.frames.lock().map_err(|_| "lock poisoned".to_string())?;
        guard.insert(device_id.to_string(), pixels.to_vec());
        Ok(())
    }
}

#[derive(Clone, Default)]
pub struct RgbGraphState {
    pub layout: Arc<Mutex<RgbCanvasLayout>>,
    pub effect: Arc<Mutex<RgbCanvasEffect>>,
}

#[derive(Serialize)]
struct DriversResponse {
    drivers: Vec<RgbDriverDescriptor>,
}

#[derive(Serialize)]
struct DevicesResponse {
    devices: Vec<RgbCanvasDevice>,
}

#[derive(Serialize)]
struct FramePreviewResponse {
    preset: String,
    presentation_mode: CanvasPresentationMode,
    canvas_w: f64,
    canvas_h: f64,
    canvas_d: f64,
    frames: BTreeMap<String, Vec<[u8; 3]>>,
}

async fn get_drivers() -> Json<DriversResponse> {
    Json(DriversResponse {
        drivers: builtin_driver_descriptors(),
    })
}

async fn get_devices(State(state): State<RgbGraphState>) -> Json<DevicesResponse> {
    let guard = state.layout.lock().unwrap_or_else(|e| e.into_inner());
    Json(DevicesResponse {
        devices: guard.devices.clone(),
    })
}

async fn upsert_device(
    State(state): State<RgbGraphState>,
    Json(device): Json<RgbCanvasDevice>,
) -> (StatusCode, Json<RgbCanvasDevice>) {
    let mut guard = state.layout.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(existing) = guard.devices.iter_mut().find(|d| d.id == device.id) {
        *existing = device.clone();
    } else {
        guard.devices.push(device.clone());
    }
    (StatusCode::OK, Json(device))
}

async fn get_layout(State(state): State<RgbGraphState>) -> Json<RgbCanvasLayout> {
    let guard = state.layout.lock().unwrap_or_else(|e| e.into_inner());
    Json(guard.clone())
}

async fn set_layout(
    State(state): State<RgbGraphState>,
    Json(layout): Json<RgbCanvasLayout>,
) -> Json<RgbCanvasLayout> {
    let mut guard = state.layout.lock().unwrap_or_else(|e| e.into_inner());
    *guard = layout.clone();
    Json(layout)
}

async fn get_effect(State(state): State<RgbGraphState>) -> Json<RgbCanvasEffect> {
    let guard = state.effect.lock().unwrap_or_else(|e| e.into_inner());
    Json(guard.clone())
}

async fn set_effect(
    State(state): State<RgbGraphState>,
    Json(effect): Json<RgbCanvasEffect>,
) -> Json<RgbCanvasEffect> {
    let mut guard = state.effect.lock().unwrap_or_else(|e| e.into_inner());
    *guard = effect.clone();
    Json(effect)
}

async fn get_frame(State(state): State<RgbGraphState>) -> Json<FramePreviewResponse> {
    let layout = state.layout.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let effect = state.effect.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let frames = sample_canvas_frame(&layout, &effect);
    Json(FramePreviewResponse {
        preset: effect.preset,
        presentation_mode: layout.presentation_mode,
        canvas_w: layout.canvas_w,
        canvas_h: layout.canvas_h,
        canvas_d: layout.canvas_d,
        frames,
    })
}

pub fn rgb_graph_router() -> Router {
    let state = RgbGraphState::default();
    Router::new()
        .route("/api/v1/node/rgb/graph/drivers", get(get_drivers))
        .route(
            "/api/v1/node/rgb/graph/devices",
            get(get_devices).post(upsert_device),
        )
        .route(
            "/api/v1/node/rgb/graph/layout",
            get(get_layout).post(set_layout),
        )
        .route(
            "/api/v1/node/rgb/graph/effect",
            get(get_effect).post(set_effect),
        )
        .route("/api/v1/node/rgb/graph/frame", get(get_frame))
        .with_state(state)
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::http::Request;
    use tower::ServiceExt;

    #[test]
    fn rgb_graph_transforms_swizzle_and_packets() {
        let dev = RgbCanvasDevice {
            id: "kb-1".into(),
            name: "Keyboard".into(),
            vid: Some(0x1b1c),
            pid: Some(0x1b4f),
            room_id: Some("studio".into()),
            location_id: Some("desk-main".into()),
            zone_id: Some("front".into()),
            x: 100.0,
            y: 50.0,
            z: 20.0,
            width: 20.0,
            height: 10.0,
            depth: 10.0,
            rotation_deg: 90.0,
            rotation_x_deg: 0.0,
            rotation_y_deg: 0.0,
            scale: 1.0,
            brightness: 1.0,
            gamma: 1.0,
            color_order: ColorOrder::Grb,
            driver: RgbDriverKind::WledUdp,
            endpoint: Some("127.0.0.1:21324".into()),
            leds: vec![LedPoint {
                x: 20.0,
                y: 5.0,
                z: 5.0,
                name: Some("right-mid".into()),
            }],
        };
        let (gx, gy, gz) = transform_led_to_canvas_3d(&dev, &dev.leds[0]);
        assert!((gx - 110.0).abs() < 1e-6);
        assert!((gy - 65.0).abs() < 1e-6);
        assert!((gz - 25.0).abs() < 1e-6);

        let (px, py) = transform_led_to_canvas(&dev, &dev.leds[0]);
        assert!((px - gx).abs() < 1e-6);
        assert!((py - gy).abs() < 1e-6);

        let swizzled = apply_color_order_and_gamma([10, 20, 30], 1.0, 1.0, ColorOrder::Grb);
        assert_eq!(swizzled, [20, 10, 30]);

        let layout = RgbCanvasLayout {
            room_id: Some("studio".into()),
            location_id: Some("desk-main".into()),
            coordinate_frame: Some("room_3d".into()),
            canvas_w: 320.0,
            canvas_h: 200.0,
            canvas_d: 100.0,
            presentation_mode: CanvasPresentationMode::TwoD,
            devices: vec![dev],
        };
        let effect = RgbCanvasEffect {
            preset: "solid".into(),
            color: [100, 150, 200],
            ..Default::default()
        };
        let frames = sample_canvas_frame(&layout, &effect);
        assert_eq!(frames.get("kb-1").unwrap(), &vec![[150, 100, 200]]);

        let wled = encode_wled_drgb(&[[1, 2, 3]], 2);
        assert_eq!(wled, vec![0x02, 2, 1, 2, 3]);

        let ddp = encode_ddp_packet(&[[10, 20, 30]], 0, true);
        assert_eq!(ddp.len(), 13);
        assert_eq!(ddp[0], 0x41);

        let artnet = encode_artnet_dmx(1, 7, &[[4, 5, 6]]);
        assert_eq!(&artnet[0..8], b"Art-Net\0");
        assert_eq!(artnet.len(), 21);

        let ada = encode_adalight(&[[1, 2, 3], [4, 5, 6]]);
        assert_eq!(&ada[0..3], b"Ada");
        assert_eq!(ada.len(), 12);

        let hid = encode_hid_rgb_chunks(
            0x07,
            16,
            3,
            &[[1, 2, 3], [4, 5, 6], [7, 8, 9], [10, 11, 12]],
        );
        assert_eq!(hid.len(), 2);
        assert_eq!(hid[0][0], 0x07);
        assert_eq!(hid[0][2], 3);
        assert_eq!(hid[1][2], 1);
    }

    #[tokio::test]
    async fn rgb_graph_axum_router_works() {
        let app = rgb_graph_router();

        let drivers_res = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/v1/node/rgb/graph/drivers")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(drivers_res.status(), StatusCode::OK);

        let layout_payload = serde_json::json!({
            "canvas_w": 320.0,
            "canvas_h": 200.0,
            "canvas_d": 100.0,
            "presentation_mode": "2d",
            "devices": [{
                "id": "strip-1",
                "name": "Desk Strip",
                "x": 10.0,
                "y": 10.0,
                "z": 5.0,
                "width": 100.0,
                "height": 10.0,
                "depth": 10.0,
                "gamma": 1.0,
                "leds": [{"x": 0.0, "y": 5.0, "z": 5.0}, {"x": 50.0, "y": 5.0, "z": 5.0}]
            }]
        });
        let post_layout = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/v1/node/rgb/graph/layout")
                    .header("content-type", "application/json")
                    .body(Body::from(layout_payload.to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(post_layout.status(), StatusCode::OK);

        let frame_res = app
            .oneshot(
                Request::builder()
                    .uri("/api/v1/node/rgb/graph/frame")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(frame_res.status(), StatusCode::OK);
        let body_bytes = axum::body::to_bytes(frame_res.into_body(), 1024 * 64)
            .await
            .unwrap();
        let parsed: serde_json::Value = serde_json::from_slice(&body_bytes).unwrap();
        assert_eq!(parsed["presentation_mode"], "2d");
        assert_eq!(parsed["frames"]["strip-1"].as_array().unwrap().len(), 2);
    }
}
