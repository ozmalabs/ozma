// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Programmable keyboard firmware integration, hardware limit validation in
//! `DeviceIR`, key-to-pixel `DeviceDisplayEdge` generation, and the Native Ozma
//! Keyboard Firmware protocol stub.

use std::f64::consts::PI;

use axum::extract::Path as AxumPath;
use axum::http::StatusCode;
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::{Deserialize, Serialize};

use crate::display_driver_ir::{DeviceDisplayEdge, DisplayTargetRegion};

pub const OZMA_KEYBOARD_FIRMWARE_PROTOCOL_VERSION: u16 = 1;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum KeyboardFirmwareKind {
    QmkVia,
    Vial,
    Zmk,
    Wooting,
    OpenRgbHid,
    OzmaNativeStub,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeyboardFirmwareLimits {
    pub matrix_rows: usize,
    pub matrix_cols: usize,
    pub max_layers: usize,
    pub max_macros: usize,
    pub macro_buffer_bytes: usize,
    pub per_key_rgb_count: usize,
    pub underglow_rgb_count: usize,
    pub polling_rate_hz: u16,
    pub hid_packet_bytes: usize,
    pub supports_live_layer_events: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeyboardFirmwareProfile {
    pub id: String,
    pub name: String,
    pub firmware: KeyboardFirmwareKind,
    pub vid: u16,
    pub pid: u16,
    pub limits: KeyboardFirmwareLimits,
}

pub fn builtin_keyboard_firmware_catalog() -> Vec<KeyboardFirmwareProfile> {
    vec![
        KeyboardFirmwareProfile {
            id: "keychron-q3-max".into(),
            name: "Keychron Q3 Max (TKL Tri-Mode Mesh Node)".into(),
            firmware: KeyboardFirmwareKind::QmkVia,
            vid: 0x3434,
            pid: 0x0930,
            limits: KeyboardFirmwareLimits {
                matrix_rows: 6,
                matrix_cols: 17,
                max_layers: 4,
                max_macros: 16,
                macro_buffer_bytes: 512,
                per_key_rgb_count: 87,
                underglow_rgb_count: 0,
                polling_rate_hz: 1000,
                hid_packet_bytes: 32,
                supports_live_layer_events: true,
            },
        },
        KeyboardFirmwareProfile {
            id: "qmk-via-tkl".into(),
            name: "QMK/VIA Standard TKL".into(),
            firmware: KeyboardFirmwareKind::QmkVia,
            vid: 0x3434,
            pid: 0x0120,
            limits: KeyboardFirmwareLimits {
                matrix_rows: 6,
                matrix_cols: 17,
                max_layers: 4,
                max_macros: 16,
                macro_buffer_bytes: 512,
                per_key_rgb_count: 87,
                underglow_rgb_count: 16,
                polling_rate_hz: 1000,
                hid_packet_bytes: 32,
                supports_live_layer_events: true,
            },
        },
        KeyboardFirmwareProfile {
            id: "zmk-split-ble".into(),
            name: "ZMK Split Wireless".into(),
            firmware: KeyboardFirmwareKind::Zmk,
            vid: 0x1d50,
            pid: 0x615e,
            limits: KeyboardFirmwareLimits {
                matrix_rows: 5,
                matrix_cols: 12,
                max_layers: 8,
                max_macros: 32,
                macro_buffer_bytes: 2048,
                per_key_rgb_count: 42,
                underglow_rgb_count: 12,
                polling_rate_hz: 250,
                hid_packet_bytes: 64,
                supports_live_layer_events: true,
            },
        },
        KeyboardFirmwareProfile {
            id: "ozma-native-kb-stub".into(),
            name: "Ozma Native Keyboard Firmware (Stub)".into(),
            firmware: KeyboardFirmwareKind::OzmaNativeStub,
            vid: 0x1209,
            pid: 0x4f5a,
            limits: KeyboardFirmwareLimits {
                matrix_rows: 6,
                matrix_cols: 18,
                max_layers: 16,
                max_macros: 64,
                macro_buffer_bytes: 8192,
                per_key_rgb_count: 104,
                underglow_rgb_count: 32,
                polling_rate_hz: 1000,
                hid_packet_bytes: 64,
                supports_live_layer_events: true,
            },
        },
    ]
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeymapValidationRequest {
    pub profile_id: String,
    pub requested_layers: usize,
    pub requested_macros: usize,
    pub requested_macro_bytes: usize,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeymapValidationResult {
    pub valid: bool,
    pub errors: Vec<String>,
}

pub fn validate_keymap_against_limits(
    profile: &KeyboardFirmwareProfile,
    req: &KeymapValidationRequest,
) -> KeymapValidationResult {
    let mut errors = Vec::new();
    if req.requested_layers > profile.limits.max_layers {
        errors.push(format!(
            "requested_layers {} exceeds max_layers {}",
            req.requested_layers, profile.limits.max_layers
        ));
    }
    if req.requested_macros > profile.limits.max_macros {
        errors.push(format!(
            "requested_macros {} exceeds max_macros {}",
            req.requested_macros, profile.limits.max_macros
        ));
    }
    if req.requested_macro_bytes > profile.limits.macro_buffer_bytes {
        errors.push(format!(
            "requested_macro_bytes {} exceeds macro_buffer_bytes {}",
            req.requested_macro_bytes, profile.limits.macro_buffer_bytes
        ));
    }
    KeymapValidationResult {
        valid: errors.is_empty(),
        errors,
    }
}

/// Auto-generate `DeviceDisplayEdge`s binding each key code to its LED pixel index.
pub fn generate_keyboard_pixel_edges(
    keyboard_id: &str,
    display_id: &str,
    key_to_pixel: &[(String, usize)],
) -> Vec<DeviceDisplayEdge> {
    key_to_pixel
        .iter()
        .map(|(key_code, pixel_idx)| DeviceDisplayEdge {
            id: format!("{keyboard_id}:{key_code}"),
            source_device_id: keyboard_id.to_string(),
            source_node_id: key_code.clone(),
            target_display_id: display_id.to_string(),
            target_region: DisplayTargetRegion::Pixel { index: *pixel_idx },
            role: Some("per_key_rgb".to_string()),
        })
        .collect()
}

/// Stubbed Native Ozma Keyboard Firmware protocol messages for future MCU targets.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum OzmaNativeKeyboardStubMessage {
    AdvertiseDeviceIr {
        protocol_version: u16,
        profile_id: String,
    },
    KeyLayerEvent {
        layer: u8,
        row: u8,
        col: u8,
        pressed: bool,
    },
    PushPixelFrame {
        start_index: u16,
        rgb_bytes: Vec<u8>,
    },
    UpdateKeymapStub {
        layer: u8,
        supported: bool,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeyboardMeshNodeDescriptor {
    pub mesh_node_id: String,
    pub device_ir_id: String,
    pub display_driver_ir_id: String,
    pub profile: KeyboardFirmwareProfile,
}

pub fn keyboard_as_mesh_node(profile: &KeyboardFirmwareProfile) -> KeyboardMeshNodeDescriptor {
    KeyboardMeshNodeDescriptor {
        mesh_node_id: format!("mesh-kb-{}", profile.id),
        device_ir_id: profile.id.clone(),
        display_driver_ir_id: format!("{}-rgb", profile.id),
        profile: profile.clone(),
    }
}

#[derive(Serialize)]
struct CatalogResponse {
    profiles: Vec<KeyboardFirmwareProfile>,
    mesh_nodes: Vec<KeyboardMeshNodeDescriptor>,
}

#[derive(Serialize)]
struct StubSpecResponse {
    protocol_version: u16,
    stubbed: bool,
    sample_messages: Vec<OzmaNativeKeyboardStubMessage>,
}

async fn get_keyboard_catalog() -> Json<CatalogResponse> {
    let profiles = builtin_keyboard_firmware_catalog();
    let mesh_nodes = profiles.iter().map(keyboard_as_mesh_node).collect();
    Json(CatalogResponse {
        profiles,
        mesh_nodes,
    })
}

async fn validate_keymap(Json(req): Json<KeymapValidationRequest>) -> Json<KeymapValidationResult> {
    let catalog = builtin_keyboard_firmware_catalog();
    if let Some(profile) = catalog.iter().find(|p| p.id == req.profile_id) {
        Json(validate_keymap_against_limits(profile, &req))
    } else {
        Json(KeymapValidationResult {
            valid: false,
            errors: vec![format!("unknown profile_id `{}`", req.profile_id)],
        })
    }
}

async fn get_ozma_firmware_stub() -> Json<StubSpecResponse> {
    Json(StubSpecResponse {
        protocol_version: OZMA_KEYBOARD_FIRMWARE_PROTOCOL_VERSION,
        stubbed: true,
        sample_messages: vec![
            OzmaNativeKeyboardStubMessage::AdvertiseDeviceIr {
                protocol_version: OZMA_KEYBOARD_FIRMWARE_PROTOCOL_VERSION,
                profile_id: "ozma-native-kb-stub".into(),
            },
            OzmaNativeKeyboardStubMessage::KeyLayerEvent {
                layer: 1,
                row: 2,
                col: 1,
                pressed: true,
            },
            OzmaNativeKeyboardStubMessage::PushPixelFrame {
                start_index: 0,
                rgb_bytes: vec![255, 0, 128],
            },
            OzmaNativeKeyboardStubMessage::UpdateKeymapStub {
                layer: 0,
                supported: false,
            },
        ],
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LedFacing {
    SouthFacing,
    NorthFacing,
    Center,
    Underglow,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct LedDiffusionModel {
    pub beam_half_angle_deg: f64,
    pub diffusion_radius_mm: f64,
    pub scatter_falloff: f64,
    pub keycap_shine_through: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Key3dSpec {
    pub key_code: String,
    pub row: usize,
    pub col: usize,
    pub led_index: usize,
    /// Keycap center in keyboard-local 3D mm `(x, y, z)` including typing tilt.
    pub center_mm: [f64; 3],
    /// Keycap footprint in standard 1U (`19.05 mm`) units `[width_u, height_u]`.
    pub keycap_size_u: [f64; 2],
    /// Physical SMD LED emitter location in keyboard-local 3D mm `(x, y, z)`.
    pub led_position_mm: [f64; 3],
    pub facing: LedFacing,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Keyboard3dModel {
    pub profile_id: String,
    /// Chassis outer dimensions `[width_mm, depth_mm, height_mm]`.
    pub chassis_mm: [f64; 3],
    pub typing_angle_deg: f64,
    pub keycap_profile: String,
    pub diffusion: LedDiffusionModel,
    pub keys: Vec<Key3dSpec>,
}

/// Build the composable 3D chassis, keycap, south-facing LED, and optical
/// diffusion model for the Keychron Q3 Max TKL (`365.1 x 137.0 x 32.6 mm`, `5.2°`).
pub fn build_keychron_q3_max_3d_model() -> Keyboard3dModel {
    const UNIT_MM: f64 = 19.05;
    let tilt_rad = 5.2 * PI / 180.0;
    let row_names = ["Fn", "Num", "Top", "Home", "Bottom", "Space"];
    let mut keys = Vec::new();
    let mut led_idx = 0usize;

    for (row, row_name) in row_names.into_iter().enumerate() {
        let cols_in_row = if row == 5 { 9 } else { 15 };
        for col in 0..cols_in_row {
            let width_u = if row == 5 && col == 3 { 6.25 } else { 1.0 };
            let x = 14.0 + (col as f64 + width_u * 0.5) * UNIT_MM;
            let y_flat = 14.0 + (row as f64 + 0.5) * UNIT_MM;
            let y = y_flat * tilt_rad.cos();
            let z = 18.0 + (137.0 - y_flat) * tilt_rad.sin();
            // South-facing SMD LED sits +4.2mm toward user (+Y) and 3.5mm below keycap top.
            let led_pos = [x, y + 4.2, z - 3.5];
            let key_code = if row == 0 && col == 0 {
                "Escape".to_string()
            } else if row == 5 && col == 3 {
                "Space".to_string()
            } else {
                format!("{row_name}_C{col}")
            };
            keys.push(Key3dSpec {
                key_code,
                row,
                col,
                led_index: led_idx,
                center_mm: [x, y, z],
                keycap_size_u: [width_u, 1.0],
                led_position_mm: led_pos,
                facing: LedFacing::SouthFacing,
            });
            led_idx += 1;
            if led_idx >= 87 {
                break;
            }
        }
        if led_idx >= 87 {
            break;
        }
    }

    Keyboard3dModel {
        profile_id: "keychron-q3-max".to_string(),
        chassis_mm: [365.1, 137.0, 32.6],
        typing_angle_deg: 5.2,
        keycap_profile: "OSA".to_string(),
        diffusion: LedDiffusionModel {
            beam_half_angle_deg: 60.0,
            diffusion_radius_mm: 14.0,
            scatter_falloff: 2.0,
            keycap_shine_through: false,
        },
        keys,
    }
}

/// Evaluate physical diffused RGB radiance `[r, g, b]` at any 3D point `sample_mm`
/// on or above a `Keyboard3dModel` for 3D emulation, testing, and shaders.
pub fn simulate_led_diffusion_field(
    model: &Keyboard3dModel,
    led_colors: &[[u8; 3]],
    sample_mm: [f64; 3],
) -> [f64; 3] {
    let r_max = model.diffusion.diffusion_radius_mm.max(1.0);
    let mut accum = [0.0_f64; 3];
    for key in &model.keys {
        let Some(&rgb) = led_colors.get(key.led_index) else {
            continue;
        };
        let dx = sample_mm[0] - key.led_position_mm[0];
        let dy = sample_mm[1] - key.led_position_mm[1];
        let dz = sample_mm[2] - key.led_position_mm[2];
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

async fn get_keyboard_model3d(
    AxumPath(id): AxumPath<String>,
) -> Result<Json<Keyboard3dModel>, StatusCode> {
    if id == "keychron-q3-max" {
        Ok(Json(build_keychron_q3_max_3d_model()))
    } else {
        Err(StatusCode::NOT_FOUND)
    }
}

pub fn keyboard_firmware_router() -> Router {
    Router::new()
        .route("/api/v1/node/keyboards/catalog", get(get_keyboard_catalog))
        .route("/api/v1/node/keyboards/validate", post(validate_keymap))
        .route(
            "/api/v1/node/keyboards/ozma-firmware/stub",
            get(get_ozma_firmware_stub),
        )
        .route(
            "/api/v1/node/keyboards/{id}/model3d",
            get(get_keyboard_model3d),
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keyboard_limits_validation_and_edges() {
        let catalog = builtin_keyboard_firmware_catalog();
        let qmk = catalog.iter().find(|p| p.id == "qmk-via-tkl").unwrap();
        let ok = validate_keymap_against_limits(
            qmk,
            &KeymapValidationRequest {
                profile_id: qmk.id.clone(),
                requested_layers: 4,
                requested_macros: 8,
                requested_macro_bytes: 256,
            },
        );
        assert!(ok.valid);

        let too_many = validate_keymap_against_limits(
            qmk,
            &KeymapValidationRequest {
                profile_id: qmk.id.clone(),
                requested_layers: 8,
                requested_macros: 32,
                requested_macro_bytes: 512,
            },
        );
        assert!(!too_many.valid);
        assert_eq!(too_many.errors.len(), 2);

        let edges = generate_keyboard_pixel_edges("kb-1", "kb-rgb", &[("KeyA".into(), 17)]);
        assert_eq!(edges.len(), 1);
        assert_eq!(
            edges[0].target_region,
            DisplayTargetRegion::Pixel { index: 17 }
        );

        let q3 = catalog.iter().find(|p| p.id == "keychron-q3-max").unwrap();
        let node = keyboard_as_mesh_node(q3);
        assert_eq!(node.mesh_node_id, "mesh-kb-keychron-q3-max");
        assert_eq!(node.display_driver_ir_id, "keychron-q3-max-rgb");
        assert_eq!(q3.vid, 0x3434);
        assert_eq!(q3.limits.per_key_rgb_count, 87);

        let model3d = build_keychron_q3_max_3d_model();
        assert_eq!(model3d.keys.len(), 84);
        assert_eq!(model3d.keys[0].facing, LedFacing::SouthFacing);
        assert!(model3d.keys[0].led_position_mm[1] > model3d.keys[0].center_mm[1]);
        let mut colors = vec![[0, 0, 0]; 87];
        colors[0] = [255, 100, 0];
        let at_led =
            simulate_led_diffusion_field(&model3d, &colors, model3d.keys[0].led_position_mm);
        assert!(at_led[0] > 250.0);
        let far = simulate_led_diffusion_field(&model3d, &colors, [300.0, 120.0, 20.0]);
        assert!(far[0] < 1.0);
    }
}
