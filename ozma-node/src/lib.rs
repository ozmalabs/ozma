// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! `ozma-node` library crate — the supervisor, platform detection, discovery,
//! registration, API, and audio bridge used by the binary and tests.

#![allow(clippy::result_large_err)]

pub mod activity_apps;
pub mod agent_metrics;
pub mod aida64;
// Portable protocol plus an optional Windows-only shared-memory/Registry
// backend. The backend is `#[cfg(windows)]` inside the module; the rest is
// compiled and tested on every platform.
pub mod aida64_windows;
pub mod api;
pub mod app_control;
pub mod audio_runtime;
pub mod backend;
pub mod backup;
pub mod bluetooth;
pub mod browser_scene;
pub mod buses;
pub mod calibration_observation;
pub mod calibration_sim;
pub mod calibration_wizard;
pub mod client_capture;
pub mod clipboard_sync;
pub mod component_runtime;
pub mod component_store;
pub mod component_update;
pub mod config;
pub mod connect_relay;
pub mod controller_compat;
pub mod current_sensor;
pub mod desktop_audio_provision;
pub mod desktop_compat;
pub mod device_ir_catalog;
pub mod device_ir_control;
pub mod device_ir_distribution;
pub mod device_ir_lifecycle;
pub mod device_ir_power;
pub mod device_ir_runtime;
pub mod device_ir_sensor;
pub mod device_registry;
pub mod display_broker;
pub mod display_compat;
pub mod display_control;
pub mod display_driver_ir;
pub mod display_outputs;
pub mod display_transport_engine;
pub mod esp32_rom;
pub mod expansion_sensors;
pub mod firmware_ota;
pub mod hardware;
pub mod hls;
pub mod host_surfaces;
pub mod input_select;
pub mod keyboard_firmware;
pub mod keyboard_layout;
pub mod kvm_bridge;
pub mod mdns;
pub mod mesh_enrollment;
pub mod mesh_service;
pub mod multi_hls;
pub mod multi_webrtc;
pub mod offline_admission;
#[cfg(target_os = "linux")]
mod pair_selection;
mod required_pair;
pub mod parity_capabilities;
pub mod platform;
pub mod registration;
pub mod rgb;
pub mod rgb_graph;
pub mod rpa;
pub mod rtsp_runtime;
pub mod scene_replay;
pub mod seats;
pub mod serial;
pub mod serial_programmer;
pub mod shutdown;
pub mod software;
pub mod thermal;
pub mod transport;
pub mod typec_sysfs;
pub mod ui_a11y;
pub mod ui_cdp;
pub mod ui_scene;
pub mod ui_vision;
#[cfg(target_os = "linux")]
pub mod usb_audio;
#[cfg(target_os = "linux")]
pub mod usb_uac2;
#[cfg(not(target_os = "linux"))]
#[path = "usb_uac2_stub.rs"]
pub mod usb_uac2;
pub mod video;
pub mod vnc_server;
pub mod webrtc;
#[cfg(windows)]
pub mod windows_audio;
#[cfg(windows)]
pub mod windows_audio_render;
#[cfg(windows)]
pub mod windows_channel_test;
#[cfg(windows)]
pub mod windows_endpoint_loopback;
#[cfg(windows)]
pub mod windows_media;
#[cfg(windows)]
pub mod windows_process_loopback;
#[cfg(windows)]
pub mod windows_process_mute_lease;
#[cfg(windows)]
pub mod windows_process_session_targets;
pub mod wled_compat;

#[cfg(windows)]
pub mod windows_process_relay;
pub use backend::SessionBackend;
pub use client_capture::{ClientCaptureHub, ClientCaptureSource};
pub use config::NodeConfig;
