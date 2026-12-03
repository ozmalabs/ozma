// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Programmable keyboard firmware integration, hardware limit validation in
//! `DeviceIR`, key-to-pixel `DeviceDisplayEdge` generation, and the Native Ozma
//! Keyboard Firmware protocol stub.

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

pub fn keyboard_firmware_router() -> Router {
    Router::new()
        .route("/api/v1/node/keyboards/catalog", get(get_keyboard_catalog))
        .route("/api/v1/node/keyboards/validate", post(validate_keymap))
        .route(
            "/api/v1/node/keyboards/ozma-firmware/stub",
            get(get_ozma_firmware_stub),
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
        assert_eq!(edges[0].target_region, DisplayTargetRegion::Pixel { index: 17 });

        let q3 = catalog.iter().find(|p| p.id == "keychron-q3-max").unwrap();
        let node = keyboard_as_mesh_node(q3);
        assert_eq!(node.mesh_node_id, "mesh-kb-keychron-q3-max");
        assert_eq!(node.display_driver_ir_id, "keychron-q3-max-rgb");
        assert_eq!(q3.vid, 0x3434);
        assert_eq!(q3.limits.per_key_rgb_count, 87);
    }
}
