// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Generic 60 Hz Display Transport Engine, OpenRGB TCP Client framing,
//! live screen-capture grid binding, and safe uniform shader evaluation.

use std::collections::BTreeMap;
use std::net::UdpSocket;
use std::sync::{Arc, Mutex};

use axum::extract::State;
use axum::routing::post;
use axum::{Json, Router};
use serde::{Deserialize, Serialize};

use crate::display_driver_ir::{
    render_driver_packets, DeviceDisplayEdge, DisplayDriverIR, DisplayTargetRegion, DriverTransport,
};
use crate::rgb_graph::{
    apply_color_order_and_gamma, encode_openrgb_set_client_name, encode_openrgb_update_leds,
    sample_canvas_frame, RgbCanvasEffect, RgbCanvasLayout,
};

pub const NOMINAL_REFRESH_HZ: f64 = 60.0;

/// Resolve the effective refresh rate in Hz for a driver/surface.
/// `NOMINAL_REFRESH_HZ` (60.0) is only a nominal default; any positive rate
/// (e.g., 1 Hz, 120 Hz, 240 Hz, 1000 Hz) is allowed with no hard upper limit.
pub fn resolve_refresh_hz(driver: &DisplayDriverIR, override_hz: Option<f64>) -> f64 {
    let candidate = override_hz
        .or(driver.target_refresh_hz)
        .unwrap_or(NOMINAL_REFRESH_HZ);
    if candidate.is_finite() && candidate > 0.0 {
        candidate
    } else {
        NOMINAL_REFRESH_HZ
    }
}

pub trait TransportSink: Send + Sync {
    fn send_packet(
        &self,
        driver: &DisplayDriverIR,
        endpoint: Option<&str>,
        packet: &[u8],
    ) -> Result<(), String>;
}

#[derive(Default)]
pub struct MemoryTransportSink {
    pub sent: Mutex<Vec<(String, Vec<u8>)>>,
}

impl TransportSink for MemoryTransportSink {
    fn send_packet(
        &self,
        driver: &DisplayDriverIR,
        _endpoint: Option<&str>,
        packet: &[u8],
    ) -> Result<(), String> {
        let mut guard = self.sent.lock().map_err(|_| "lock poisoned".to_string())?;
        guard.push((driver.id.clone(), packet.to_vec()));
        Ok(())
    }
}

#[derive(Default)]
pub struct UdpTransportSink;

impl TransportSink for UdpTransportSink {
    fn send_packet(
        &self,
        driver: &DisplayDriverIR,
        endpoint: Option<&str>,
        packet: &[u8],
    ) -> Result<(), String> {
        if driver.transport != DriverTransport::Udp {
            return Ok(());
        }
        let target = endpoint
            .or(driver.default_endpoint.as_deref())
            .ok_or_else(|| "missing UDP endpoint".to_string())?;
        let sock = UdpSocket::bind("0.0.0.0:0").map_err(|e| e.to_string())?;
        sock.send_to(packet, target).map_err(|e| e.to_string())?;
        Ok(())
    }
}

/// Safe uniform shader evaluator for imported SignalRGB/WGSL-subset presets
/// (evaluates pure math expressions without executing untrusted JS).
pub fn evaluate_uniform_shader(
    preset: &str,
    nx: f64,
    ny: f64,
    nz: f64,
    phase: f64,
    capture_grid: Option<&Vec<Vec<[u8; 3]>>>,
) -> Option<[u8; 3]> {
    if preset == "ambilight" {
        if let Some(grid) = capture_grid {
            if !grid.is_empty() && !grid[0].is_empty() {
                let row = ((ny.clamp(0.0, 0.999)) * grid.len() as f64) as usize;
                let col = ((nx.clamp(0.0, 0.999)) * grid[row].len() as f64) as usize;
                return Some(grid[row][col]);
            }
        }
    }
    if preset == "plasma_3d" {
        let v = ((nx * 6.0 + phase).sin() + (ny * 6.0 - phase).cos() + (nz * 4.0).sin()) / 3.0;
        let r = ((v * 0.5 + 0.5) * 255.0).round() as u8;
        let g = (((1.0 - v.abs()) * 255.0).clamp(0.0, 255.0)).round() as u8;
        let b = (((0.5 - v * 0.5) * 255.0).clamp(0.0, 255.0)).round() as u8;
        return Some([r, g, b]);
    }
    None
}

/// Build an OpenRGB TCP handshake + frame packet sequence for controller `device_idx`.
pub fn build_openrgb_frame_sequence(
    client_name: &str,
    device_idx: u32,
    pixels: &[[u8; 3]],
) -> Vec<Vec<u8>> {
    vec![
        encode_openrgb_set_client_name(client_name),
        encode_openrgb_update_leds(device_idx, pixels),
    ]
}

/// Execute one compositor tick across all devices, apply `DeviceDisplayEdge`
/// color overrides, render packets via `DisplayDriverIR`, and send to `sink`.
pub fn tick_display_frame(
    layout: &RgbCanvasLayout,
    effect: &RgbCanvasEffect,
    drivers: &BTreeMap<String, DisplayDriverIR>,
    edges: &[DeviceDisplayEdge],
    edge_overrides: &BTreeMap<String, [u8; 3]>,
    capture_grid: Option<&Vec<Vec<[u8; 3]>>>,
    sink: &dyn TransportSink,
) -> Result<BTreeMap<String, usize>, String> {
    let mut frames = sample_canvas_frame(layout, effect);

    // Apply safe uniform shader / capture-grid overrides if applicable
    for dev in &layout.devices {
        if let Some(pixels) = frames.get_mut(&dev.id) {
            for (idx, led) in dev.leds.iter().enumerate() {
                let nx = (led.x / layout.canvas_w.max(1.0)).clamp(0.0, 1.0);
                let ny = (led.y / layout.canvas_h.max(1.0)).clamp(0.0, 1.0);
                let nz = (led.z / layout.canvas_d.max(1.0)).clamp(0.0, 1.0);
                if let Some(raw) =
                    evaluate_uniform_shader(&effect.preset, nx, ny, nz, effect.phase, capture_grid)
                {
                    pixels[idx] = apply_color_order_and_gamma(
                        raw,
                        dev.brightness,
                        dev.gamma,
                        dev.color_order,
                    );
                }
            }
        }
    }

    // Apply arbitrary DeviceDisplayEdge reactive overrides (keys, Stream Deck tiles, etc.)
    for edge in edges {
        let Some(&color) = edge_overrides.get(&edge.source_node_id) else {
            continue;
        };
        let Some(pixels) = frames.get_mut(&edge.target_display_id) else {
            continue;
        };
        match edge.target_region {
            DisplayTargetRegion::Pixel { index } => {
                if index < pixels.len() {
                    pixels[index] = color;
                }
            }
            DisplayTargetRegion::Range { start, count } => {
                let end = start.saturating_add(count).min(pixels.len());
                for px in &mut pixels[start.min(end)..end] {
                    *px = color;
                }
            }
            DisplayTargetRegion::Surface => {
                for px in pixels.iter_mut() {
                    *px = color;
                }
            }
            _ => {}
        }
    }

    let mut packet_counts = BTreeMap::new();
    for dev in &layout.devices {
        let Some(pixels) = frames.get(&dev.id) else {
            continue;
        };
        let driver = drivers.get(&dev.id).or_else(|| drivers.get("wled-drgb"));
        if let Some(drv) = driver {
            let pkts = render_driver_packets(drv, pixels);
            let count = pkts.len();
            for pkt in pkts {
                sink.send_packet(drv, dev.endpoint.as_deref(), &pkt)?;
            }
            packet_counts.insert(dev.id.clone(), count);
        }
    }
    Ok(packet_counts)
}

type CaptureGrid = Vec<Vec<[u8; 3]>>;

#[derive(Clone, Default)]
pub struct TransportEngineState {
    pub capture_grid: Arc<Mutex<Option<CaptureGrid>>>,
}

#[derive(Deserialize)]
struct CaptureGridPayload {
    grid: CaptureGrid,
}

#[derive(Serialize)]
struct CaptureGridAck {
    rows: usize,
    cols: usize,
}

async fn set_capture_grid(
    State(state): State<TransportEngineState>,
    Json(payload): Json<CaptureGridPayload>,
) -> Json<CaptureGridAck> {
    let rows = payload.grid.len();
    let cols = payload.grid.first().map(|r| r.len()).unwrap_or(0);
    let mut guard = state.capture_grid.lock().unwrap_or_else(|e| e.into_inner());
    *guard = Some(payload.grid);
    Json(CaptureGridAck { rows, cols })
}

pub fn display_transport_engine_router() -> Router {
    let state = TransportEngineState::default();
    Router::new()
        .route(
            "/api/v1/node/display-drivers/capture",
            post(set_capture_grid),
        )
        .with_state(state)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::display_driver_ir::builtin_display_driver_catalog;
    use crate::rgb_graph::{ColorOrder, LedPoint, RgbCanvasDevice, RgbDriverKind};

    #[test]
    fn engine_tick_with_capture_grid_and_edge_override() {
        let mut drivers = BTreeMap::new();
        for d in builtin_display_driver_catalog() {
            drivers.insert(d.id.clone(), d);
        }
        let layout = RgbCanvasLayout {
            canvas_w: 100.0,
            canvas_h: 100.0,
            canvas_d: 100.0,
            devices: vec![RgbCanvasDevice {
                id: "wled-drgb".into(),
                name: "Strip".into(),
                vid: None,
                pid: None,
                room_id: None,
                location_id: None,
                zone_id: None,
                x: 0.0,
                y: 0.0,
                z: 0.0,
                width: 100.0,
                height: 10.0,
                depth: 10.0,
                rotation_deg: 0.0,
                rotation_x_deg: 0.0,
                rotation_y_deg: 0.0,
                scale: 1.0,
                brightness: 1.0,
                gamma: 1.0,
                color_order: ColorOrder::Rgb,
                driver: RgbDriverKind::WledUdp,
                endpoint: None,
                leds: vec![
                    LedPoint {
                        x: 10.0,
                        y: 10.0,
                        z: 0.0,
                        name: None,
                    },
                    LedPoint {
                        x: 90.0,
                        y: 10.0,
                        z: 0.0,
                        name: None,
                    },
                ],
            }],
            ..Default::default()
        };
        let effect = RgbCanvasEffect {
            preset: "ambilight".into(),
            ..Default::default()
        };
        let capture = vec![vec![[11, 22, 33], [44, 55, 66]]];
        let edges = vec![DeviceDisplayEdge {
            id: "e1".into(),
            source_device_id: "kb".into(),
            source_node_id: "KeyA".into(),
            target_display_id: "wled-drgb".into(),
            target_region: DisplayTargetRegion::Pixel { index: 1 },
            role: Some("key_highlight".into()),
        }];
        let mut overrides = BTreeMap::new();
        overrides.insert("KeyA".into(), [255, 0, 128]);

        let sink = MemoryTransportSink::default();
        let counts = tick_display_frame(
            &layout,
            &effect,
            &drivers,
            &edges,
            &overrides,
            Some(&capture),
            &sink,
        )
        .unwrap();
        assert_eq!(counts.get("wled-drgb"), Some(&1));
        let sent = sink.sent.lock().unwrap();
        // Header [2, 2] + pixel 0 [11, 22, 33] + overridden pixel 1 [255, 0, 128]
        assert_eq!(sent[0].1, vec![2, 2, 11, 22, 33, 255, 0, 128]);

        let openrgb_seq = build_openrgb_frame_sequence("Ozma", 0, &[[1, 2, 3]]);
        assert_eq!(openrgb_seq.len(), 2);

        let mut custom_drv = drivers.get("wled-drgb").unwrap().clone();
        assert_eq!(resolve_refresh_hz(&custom_drv, None), NOMINAL_REFRESH_HZ);
        custom_drv.target_refresh_hz = Some(1000.0);
        assert_eq!(resolve_refresh_hz(&custom_drv, None), 1000.0);
        assert_eq!(resolve_refresh_hz(&custom_drv, Some(240.0)), 240.0);
    }
}
