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
use std::path::Path;
use std::sync::{Arc, Mutex};

use axum::extract::State;
use axum::http::StatusCode;
use axum::routing::{get, post};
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

/// OpenRGB SDK TCP 16-byte header (`"ORGB"` + `device_idx` + `packet_id` + `payload_len`).
pub fn encode_openrgb_header(device_idx: u32, packet_id: u32, payload_len: u32) -> [u8; 16] {
    let mut hdr = [0u8; 16];
    hdr[0..4].copy_from_slice(b"ORGB");
    hdr[4..8].copy_from_slice(&device_idx.to_le_bytes());
    hdr[8..12].copy_from_slice(&packet_id.to_le_bytes());
    hdr[12..16].copy_from_slice(&payload_len.to_le_bytes());
    hdr
}

/// Encode an OpenRGB `NET_PACKET_ID_SET_CLIENT_NAME` (`50`) packet.
pub fn encode_openrgb_set_client_name(name: &str) -> Vec<u8> {
    let mut payload = name.as_bytes().to_vec();
    payload.push(0);
    let hdr = encode_openrgb_header(0, 50, payload.len() as u32);
    let mut out = Vec::with_capacity(16 + payload.len());
    out.extend_from_slice(&hdr);
    out.extend_from_slice(&payload);
    out
}

/// Encode an OpenRGB `NET_PACKET_ID_RGBCONTROLLER_UPDATELEDS` (`1050`) packet.
pub fn encode_openrgb_update_leds(device_idx: u32, pixels: &[[u8; 3]]) -> Vec<u8> {
    let count = pixels.len().min(u16::MAX as usize) as u16;
    let data_size = (4 + 2 + (count as usize) * 4) as u32;
    let hdr = encode_openrgb_header(device_idx, 1050, data_size);
    let mut out = Vec::with_capacity(16 + data_size as usize);
    out.extend_from_slice(&hdr);
    out.extend_from_slice(&data_size.to_le_bytes());
    out.extend_from_slice(&count.to_le_bytes());
    for p in pixels.iter().take(count as usize) {
        out.extend_from_slice(&[p[0], p[1], p[2], 0x00]);
    }
    out
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiscoveredHardwareDriver {
    pub kind: RgbDriverKind,
    pub id: String,
    pub path: String,
    pub label: String,
}

/// Discover Linux sysfs multicolor/RGB LED entries under `base_dir` (normally `/sys/class/leds`).
pub fn discover_sysfs_multicolor_leds(base_dir: &Path) -> Vec<DiscoveredHardwareDriver> {
    let Ok(entries) = std::fs::read_dir(base_dir) else {
        return Vec::new();
    };
    let mut found = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().to_string();
        if path.join("multi_intensity").exists() || name.contains("rgb") || name.contains("kbd_backlight") {
            found.push(DiscoveredHardwareDriver {
                kind: RgbDriverKind::SysfsLed,
                id: format!("sysfs:{name}"),
                path: path.to_string_lossy().to_string(),
                label: name,
            });
        }
    }
    found.sort_by(|a, b| a.id.cmp(&b.id));
    found
}

/// Discover Linux `hidraw` device nodes under `base_dir` (normally `/dev`).
pub fn discover_hidraw_devices(base_dir: &Path) -> Vec<DiscoveredHardwareDriver> {
    let Ok(entries) = std::fs::read_dir(base_dir) else {
        return Vec::new();
    };
    let mut found = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        if name.starts_with("hidraw") {
            found.push(DiscoveredHardwareDriver {
                kind: RgbDriverKind::UsbHid,
                id: format!("hidraw:{name}"),
                path: entry.path().to_string_lossy().to_string(),
                label: name,
            });
        }
    }
    found.sort_by(|a, b| a.id.cmp(&b.id));
    found
}

/// Compute overall RMS level `[0.0, 1.0]` and `num_bands` normalized energy bands from PCM audio.
pub fn compute_audio_spectrum_bands(samples: &[f32], num_bands: usize) -> (f64, Vec<f64>) {
    let bands = num_bands.max(1);
    if samples.is_empty() {
        return (0.0, vec![0.0; bands]);
    }
    let rms = (samples
        .iter()
        .map(|&s| (s as f64) * (s as f64))
        .sum::<f64>()
        / samples.len() as f64)
        .sqrt()
        .clamp(0.0, 1.0);

    let chunk_size = (samples.len() / bands).max(1);
    let mut band_levels = Vec::with_capacity(bands);
    for b in 0..bands {
        let start = b * chunk_size;
        if start >= samples.len() {
            band_levels.push(0.0);
            continue;
        }
        let end = ((b + 1) * chunk_size).min(samples.len());
        let slice = &samples[start..end];
        let band_rms = (slice
            .iter()
            .map(|&s| (s as f64) * (s as f64))
            .sum::<f64>()
            / slice.len() as f64)
            .sqrt()
            .clamp(0.0, 1.0);
        band_levels.push(band_rms);
    }
    (rms, band_levels)
}

impl RgbCanvasEffect {
    pub fn apply_audio_samples(&mut self, samples: &[f32], num_bands: usize) {
        let (rms, bands) = compute_audio_spectrum_bands(samples, num_bands);
        self.audio_level = rms;
        self.params.insert(
            "spectrum_bands".to_string(),
            serde_json::json!(bands),
        );
    }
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

#[derive(Deserialize)]
struct AudioSamplesRequest {
    samples: Vec<f32>,
    #[serde(default = "default_audio_bands")]
    bands: usize,
}

fn default_audio_bands() -> usize {
    8
}

#[derive(Serialize)]
struct DiscoverDriversResponse {
    sysfs: Vec<DiscoveredHardwareDriver>,
    hidraw: Vec<DiscoveredHardwareDriver>,
}

async fn discover_local_drivers() -> Json<DiscoverDriversResponse> {
    Json(DiscoverDriversResponse {
        sysfs: discover_sysfs_multicolor_leds(Path::new("/sys/class/leds")),
        hidraw: discover_hidraw_devices(Path::new("/dev")),
    })
}

async fn post_audio_samples(
    State(state): State<RgbGraphState>,
    Json(req): Json<AudioSamplesRequest>,
) -> Json<RgbCanvasEffect> {
    let mut guard = state.effect.lock().unwrap_or_else(|e| e.into_inner());
    guard.apply_audio_samples(&req.samples, req.bands);
    Json(guard.clone())
}

pub fn rgb_graph_router() -> Router {
    let state = RgbGraphState::default();
    Router::new()
        .route("/api/v1/node/rgb/graph/drivers", get(get_drivers))
        .route("/api/v1/node/rgb/graph/discover", get(discover_local_drivers))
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
        .route("/api/v1/node/rgb/graph/audio", post(post_audio_samples))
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

    #[test]
    fn continuous_spatial_effect_samples_heterogeneous_layouts_not_device_ids() {
        let device = |id: &str, x, y, z, width, height, depth, leds| RgbCanvasDevice {
            id: id.into(),
            name: id.into(),
            x,
            y,
            z,
            width,
            height,
            depth,
            gamma: 1.0,
            leds,
            ..serde_json::from_value(serde_json::json!({"id": id, "name": id})).unwrap()
        };
        let line = device("line", 0.0, 0.0, 0.0, 40.0, 2.0, 2.0, vec![
            LedPoint { x: 0.0, y: 1.0, z: 1.0, name: None },
            LedPoint { x: 40.0, y: 1.0, z: 1.0, name: None },
        ]);
        let irregular = device("irregular", 0.0, 0.0, 0.0, 2.0, 2.0, 2.0, vec![
            LedPoint { x: 10.0, y: 20.0, z: 5.0, name: None },
            LedPoint { x: 70.0, y: 30.0, z: 25.0, name: None },
        ]);
        let placed_3d = device("placed-3d", 0.0, 0.0, 35.0, 2.0, 2.0, 2.0, vec![
            LedPoint { x: 1.0, y: 1.0, z: 1.0, name: None },
        ]);
        let layout = RgbCanvasLayout {
            canvas_w: 100.0, canvas_h: 100.0, canvas_d: 100.0,
            devices: vec![line.clone(), irregular.clone(), placed_3d.clone()],
            ..Default::default()
        };
        let effect = RgbCanvasEffect { preset: "rainbow_wave".into(), phase: 0.0, ..Default::default() };
        let frame = sample_canvas_frame(&layout, &effect);
        assert_ne!(frame["line"][0], frame["line"][1]);
        assert_ne!(frame["irregular"][0], frame["irregular"][1]);
        assert_ne!(frame["placed-3d"][0], frame["line"][0]);

        // IDs are output keys only; spatial samples remain exactly the same.
        let renamed = RgbCanvasLayout { devices: vec![
            RgbCanvasDevice { id: "a".into(), ..line.clone() },
            RgbCanvasDevice { id: "b".into(), ..irregular.clone() },
            RgbCanvasDevice { id: "c".into(), ..placed_3d.clone() },
        ], ..layout.clone() };
        let renamed_frame = sample_canvas_frame(&renamed, &effect);
        assert_eq!(frame["line"], renamed_frame["a"]);
        assert_eq!(frame["irregular"], renamed_frame["b"]);
        assert_eq!(frame["placed-3d"], renamed_frame["c"]);

        // Moving the placed device across the canvas changes its sampled color,
        // while the effect value is unchanged.
        let moved = RgbCanvasLayout { devices: vec![
            line, irregular,
            RgbCanvasDevice { z: 75.0, ..placed_3d },
        ], ..layout };
        let moved_frame = sample_canvas_frame(&moved, &effect);
        assert_ne!(frame["placed-3d"], moved_frame["placed-3d"]);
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

    #[test]
    fn rgb_graph_openrgb_sysfs_hidraw_and_audio_spectrum() {
        let name_pkt = encode_openrgb_set_client_name("Ozma");
        assert_eq!(&name_pkt[0..4], b"ORGB");
        assert_eq!(u32::from_le_bytes(name_pkt[8..12].try_into().unwrap()), 50);

        let upd_pkt = encode_openrgb_update_leds(1, &[[255, 10, 20], [0, 128, 255]]);
        assert_eq!(&upd_pkt[0..4], b"ORGB");
        assert_eq!(u32::from_le_bytes(upd_pkt[4..8].try_into().unwrap()), 1);
        assert_eq!(u32::from_le_bytes(upd_pkt[8..12].try_into().unwrap()), 1050);
        assert_eq!(upd_pkt.len(), 16 + 14);

        let base = std::env::temp_dir().join(format!("ozma_rgb_disc_{}", std::process::id()));
        let sysfs_dir = base.join("leds");
        let dev_dir = base.join("dev");
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(sysfs_dir.join("rgb:kbd_backlight")).unwrap();
        std::fs::write(sysfs_dir.join("rgb:kbd_backlight/multi_intensity"), b"255 0 0").unwrap();
        std::fs::create_dir_all(&dev_dir).unwrap();
        std::fs::write(dev_dir.join("hidraw2"), b"").unwrap();

        let sysfs = discover_sysfs_multicolor_leds(&sysfs_dir);
        assert_eq!(sysfs.len(), 1);
        assert_eq!(sysfs[0].kind, RgbDriverKind::SysfsLed);

        let hid = discover_hidraw_devices(&dev_dir);
        assert_eq!(hid.len(), 1);
        assert_eq!(hid[0].kind, RgbDriverKind::UsbHid);
        let _ = std::fs::remove_dir_all(&base);

        let mut effect = RgbCanvasEffect::default();
        effect.apply_audio_samples(&[0.5, -0.5, 0.25, -0.25], 2);
        assert!(effect.audio_level > 0.3);
        let bands = effect.params.get("spectrum_bands").unwrap().as_array().unwrap();
        assert_eq!(bands.len(), 2);
    }
}
