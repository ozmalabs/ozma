// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Canonical Rust node capabilities for Pillars 1-4 inside `ozma-node`:
//! - Pillar 1: Unified Trigger -> Condition -> Action fabric
//! - Pillar 2: Spatial window snap, DDC brightness, WLED/Adalight Ambilight, and cooling curves
//! - Pillar 3: N x N audio matrix cross-points and multi-room speaker group sync
//! - Pillar 4: Synergy edge-transition pointer routing, clipboard ring, and USB/IP locks

use std::collections::{BTreeMap, HashMap};
use std::net::UdpSocket;
use std::path::Path;
use std::process::Command;
use std::sync::{Arc, Mutex};

use axum::extract::{Query, State};
use axum::http::StatusCode;
use axum::routing::{get, post};
use axum::{Json, Router};
use ozma_display_ir::{compute_cvt_rb_timing, DetailedTimingSpec, ZoneLayoutSpec, ZoneRect};
use ozma_mesh::{
    evaluate_fleet_compliance, evaluate_ztna_access, summarize_network_health, DevicePosture,
    FleetComplianceReport, FleetPolicySpec, LinkQualitySample, NetworkHealthSummary, ZtnaDecision,
    ZtnaRule,
};
use ozma_sync::{
    BackupChunkStore, SnapshotFileEntry, SnapshotManifest, StorageIndex, StorageVisualizationKind,
    SystemIndexKind,
};
use serde::{Deserialize, Serialize};

// ── Pillar 1: Unified Trigger -> Condition -> Action Fabric ──────────────────

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TriggerKind {
    Hotkey,
    Hotstring,
    SurfaceButton,
    SurfaceFader,
    SensorThreshold,
    Webhook,
    Schedule,
    WindowFocus,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TriggerEvent {
    pub kind: TriggerKind,
    #[serde(default)]
    pub key: Option<String>,
    #[serde(default)]
    pub app_id: Option<String>,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub scenario_id: Option<String>,
    #[serde(default)]
    pub sensor_id: Option<String>,
    #[serde(default)]
    pub value: Option<f64>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TriggerCondition {
    #[serde(default)]
    pub app_id: Option<String>,
    #[serde(default)]
    pub title_contains: Option<String>,
    #[serde(default)]
    pub scenario_id: Option<String>,
    #[serde(default)]
    pub min_value: Option<f64>,
}

impl TriggerCondition {
    #[must_use]
    pub fn matches(&self, event: &TriggerEvent) -> bool {
        if let Some(ref expected_app) = self.app_id {
            if !event
                .app_id
                .as_ref()
                .is_some_and(|a| a.eq_ignore_ascii_case(expected_app))
            {
                return false;
            }
        }
        if let Some(ref substr) = self.title_contains {
            if !event.title.as_ref().is_some_and(|t| {
                t.to_ascii_lowercase()
                    .contains(&substr.to_ascii_lowercase())
            }) {
                return false;
            }
        }
        if let Some(ref scen) = self.scenario_id {
            if event.scenario_id.as_deref() != Some(scen.as_str()) {
                return false;
            }
        }
        if let Some(min_v) = self.min_value {
            if !event.value.is_some_and(|v| v > min_v) {
                return false;
            }
        }
        true
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TriggerAction {
    pub kind: String,
    pub target: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TriggerFlow {
    pub id: String,
    pub kind: TriggerKind,
    #[serde(default)]
    pub key: Option<String>,
    #[serde(default)]
    pub sensor_id: Option<String>,
    #[serde(default)]
    pub condition: Option<TriggerCondition>,
    pub actions: Vec<TriggerAction>,
    pub enabled: bool,
}

#[derive(Default)]
pub struct TriggerFabricEngine {
    flows: Vec<TriggerFlow>,
}

impl TriggerFabricEngine {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    pub fn add_flow(&mut self, flow: TriggerFlow) {
        self.flows.retain(|f| f.id != flow.id);
        self.flows.push(flow);
    }

    #[must_use]
    pub fn dispatch(&self, event: &TriggerEvent) -> Vec<String> {
        let mut executed_flow_ids = Vec::new();
        for flow in &self.flows {
            if !flow.enabled || flow.kind != event.kind {
                continue;
            }
            if let Some(ref k) = flow.key {
                if !event
                    .key
                    .as_ref()
                    .is_some_and(|ek| ek.eq_ignore_ascii_case(k))
                {
                    continue;
                }
            }
            if let Some(ref sid) = flow.sensor_id {
                if event.sensor_id.as_deref() != Some(sid.as_str()) {
                    continue;
                }
            }
            if let Some(ref cond) = flow.condition {
                if !cond.matches(event) {
                    continue;
                }
            }
            executed_flow_ids.push(flow.id.clone());
        }
        executed_flow_ids
    }
}

// ── Pillar 2: Spatial, DDC, Ambilight & Cooling ──────────────────────────────

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WindowSnapBackend {
    LinuxX11,
    LinuxSway,
    LinuxHyprland,
    MacOs,
}

#[must_use]
pub fn build_window_snap_argv(
    backend: WindowSnapBackend,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    target: &str,
) -> Vec<String> {
    match backend {
        WindowSnapBackend::LinuxX11 => vec![
            "xdotool".into(),
            "windowmove".into(),
            target.into(),
            x.to_string(),
            y.to_string(),
            "windowsize".into(),
            target.into(),
            w.max(1).to_string(),
            h.max(1).to_string(),
        ],
        WindowSnapBackend::LinuxSway => vec![
            "swaymsg".into(),
            format!(
                "[app_id=\"{target}\"] floating enable, move position {x} px {y} px, resize set {} px {} px",
                w.max(1),
                h.max(1)
            ),
        ],
        WindowSnapBackend::LinuxHyprland => vec![
            "hyprctl".into(),
            "dispatch".into(),
            "movewindowpixel".into(),
            format!("exact {x} {y}"),
        ],
        WindowSnapBackend::MacOs => vec![
            "osascript".into(),
            "-e".into(),
            format!(
                "tell application \"System Events\" to tell process \"{target}\" to set {{position, size}} of front window to {{{{{x}, {y}}}, {{{}, {}}}}}",
                w.max(1),
                h.max(1)
            ),
        ],
    }
}

#[must_use]
pub fn encode_wled_drgb_packet(leds: &[[u8; 3]], timeout_sec: u8) -> Vec<u8> {
    let mut pkt = Vec::with_capacity(2 + leds.len() * 3);
    pkt.push(2);
    pkt.push(timeout_sec.max(1));
    for rgb in leds {
        pkt.extend_from_slice(rgb);
    }
    pkt
}

#[must_use]
pub fn encode_adalight_packet(leds: &[[u8; 3]]) -> Vec<u8> {
    let n = leds.len().max(1);
    let hi = (((n - 1) >> 8) & 0xFF) as u8;
    let lo = ((n - 1) & 0xFF) as u8;
    let chk = hi ^ lo ^ 0x55;
    let mut pkt = Vec::with_capacity(6 + leds.len() * 3);
    pkt.extend_from_slice(b"Ada");
    pkt.push(hi);
    pkt.push(lo);
    pkt.push(chk);
    for rgb in leds {
        pkt.extend_from_slice(rgb);
    }
    pkt
}

#[must_use]
pub fn evaluate_fan_curve(
    points: &[(f64, f64)],
    temps_c: &[f64],
    prev_temp_c: Option<f64>,
    hysteresis_c: f64,
    zero_rpm_below_c: Option<f64>,
) -> f64 {
    if points.is_empty() || temps_c.is_empty() {
        return 0.0;
    }
    let raw_temp = temps_c.iter().copied().fold(f64::NEG_INFINITY, f64::max);
    let eff_temp = match prev_temp_c {
        Some(prev) if raw_temp < prev && (prev - raw_temp) < hysteresis_c.max(0.0) => prev,
        _ => raw_temp,
    };
    if zero_rpm_below_c.is_some_and(|thresh| eff_temp < thresh) {
        return 0.0;
    }
    let mut sorted = points.to_vec();
    sorted.sort_by(|a, b| a.0.total_cmp(&b.0));
    if eff_temp <= sorted[0].0 {
        return sorted[0].1.clamp(0.0, 100.0);
    }
    if eff_temp >= sorted[sorted.len() - 1].0 {
        return sorted[sorted.len() - 1].1.clamp(0.0, 100.0);
    }
    for win in sorted.windows(2) {
        let (t0, d0) = win[0];
        let (t1, d1) = win[1];
        if eff_temp >= t0 && eff_temp <= t1 {
            let frac = (eff_temp - t0) / (t1 - t0).max(1e-6);
            return (d0 + frac * (d1 - d0)).clamp(0.0, 100.0);
        }
    }
    0.0
}

// ── Pillar 3: Audio Matrix & Multi-Room Sync ─────────────────────────────────

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AudioCrosspoint {
    pub source_id: String,
    pub sink_id: String,
    pub gain_db: f64,
    pub linear_gain: f64,
    pub muted: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RoomMemberSync {
    pub node_id: String,
    pub effective_volume: f64,
    pub clock_offset_ms: f64,
}

#[derive(Default)]
pub struct AudioMatrixState {
    crosspoints: HashMap<(String, String), AudioCrosspoint>,
    room_groups: HashMap<String, Vec<RoomMemberSync>>,
}

impl AudioMatrixState {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    pub fn set_crosspoint(
        &mut self,
        source_id: &str,
        sink_id: &str,
        gain_db: f64,
        muted: bool,
    ) -> AudioCrosspoint {
        let linear = if muted || gain_db <= -96.0 {
            0.0
        } else {
            10.0_f64.powf(gain_db / 20.0)
        };
        let cp = AudioCrosspoint {
            source_id: source_id.to_owned(),
            sink_id: sink_id.to_owned(),
            gain_db,
            linear_gain: linear,
            muted,
        };
        self.crosspoints
            .insert((source_id.to_owned(), sink_id.to_owned()), cp.clone());
        cp
    }

    pub fn set_room_group(&mut self, group_id: &str, members: Vec<RoomMemberSync>) {
        self.room_groups.insert(group_id.to_owned(), members);
    }
}

// ── Pillar 4: Synergy Edge-HID, Clipboard Ring & USB/IP Locks ────────────────

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EdgeDirection {
    Left,
    Right,
    Top,
    Bottom,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PointerStepResult {
    pub transitioned: bool,
    pub active_node: String,
    pub x: f64,
    pub y: f64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ClipboardEntry {
    pub source_node: String,
    pub format: String,
    pub content: String,
    pub pinned: bool,
}

#[derive(Default)]
pub struct PeripheralMeshState {
    screens: HashMap<String, (f64, f64)>,
    edges: HashMap<(String, EdgeDirection), String>,
    usb_locks: HashMap<String, Option<String>>,
    clipboard: Vec<ClipboardEntry>,
}

impl PeripheralMeshState {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    pub fn register_screen(&mut self, node_id: &str, width: f64, height: f64) {
        self.screens
            .insert(node_id.to_owned(), (width.max(1.0), height.max(1.0)));
    }

    pub fn link_edge(&mut self, from_node: &str, edge: EdgeDirection, to_node: &str) {
        self.edges
            .insert((from_node.to_owned(), edge), to_node.to_owned());
    }

    #[must_use]
    pub fn step_pointer(&self, node_id: &str, x: f64, y: f64) -> PointerStepResult {
        let Some(&(w, h)) = self.screens.get(node_id) else {
            return PointerStepResult {
                transitioned: false,
                active_node: node_id.to_owned(),
                x,
                y,
            };
        };
        let crossed = if x < 0.0 {
            Some(EdgeDirection::Left)
        } else if x >= w {
            Some(EdgeDirection::Right)
        } else if y < 0.0 {
            Some(EdgeDirection::Top)
        } else if y >= h {
            Some(EdgeDirection::Bottom)
        } else {
            None
        };

        if let Some(dir) = crossed {
            if let Some(target_id) = self.edges.get(&(node_id.to_owned(), dir)) {
                if let Some(&(dw, dh)) = self.screens.get(target_id) {
                    let nx = match dir {
                        EdgeDirection::Left => dw - 1.0,
                        EdgeDirection::Right => 0.0,
                        _ => ((x / w) * dw).clamp(0.0, dw - 1.0),
                    };
                    let ny = match dir {
                        EdgeDirection::Top => dh - 1.0,
                        EdgeDirection::Bottom => 0.0,
                        _ => ((y / h) * dh).clamp(0.0, dh - 1.0),
                    };
                    return PointerStepResult {
                        transitioned: true,
                        active_node: target_id.clone(),
                        x: nx,
                        y: ny,
                    };
                }
            }
        }

        PointerStepResult {
            transitioned: false,
            active_node: node_id.to_owned(),
            x: x.clamp(0.0, w - 1.0),
            y: y.clamp(0.0, h - 1.0),
        }
    }

    pub fn publish_usb(&mut self, bus_id: &str) {
        self.usb_locks.entry(bus_id.to_owned()).or_insert(None);
    }

    pub fn attach_usb(&mut self, bus_id: &str, client_node: &str) -> Result<(), String> {
        let slot = self
            .usb_locks
            .get_mut(bus_id)
            .ok_or_else(|| format!("unknown usb device `{bus_id}`"))?;
        if let Some(ref owner) = slot {
            if owner != client_node {
                return Err(format!(
                    "usb device `{bus_id}` already attached to `{owner}`"
                ));
            }
        }
        *slot = Some(client_node.to_owned());
        Ok(())
    }

    pub fn push_clipboard(&mut self, entry: ClipboardEntry) {
        self.clipboard
            .retain(|c| !(c.format == entry.format && c.content == entry.content));
        self.clipboard.insert(0, entry);
        self.clipboard.truncate(100);
    }

    #[must_use]
    pub fn query_clipboard(&self, query: &str, pinned_only: bool) -> Vec<ClipboardEntry> {
        let q = query.trim().to_ascii_lowercase();
        self.clipboard
            .iter()
            .filter(|c| {
                (!pinned_only || c.pinned)
                    && (q.is_empty() || c.content.to_ascii_lowercase().contains(&q))
            })
            .cloned()
            .collect()
    }
}

// ── Axum HTTP Router on `ozma-node` ──────────────────────────────────────────

#[derive(Clone, Default)]
pub struct NodeParityState {
    pub fabric: Arc<Mutex<TriggerFabricEngine>>,
    pub audio: Arc<Mutex<AudioMatrixState>>,
    pub mesh: Arc<Mutex<PeripheralMeshState>>,
    pub backup: Arc<Mutex<BackupChunkStore>>,
}

#[derive(Deserialize)]
pub struct WindowSnapExecReq {
    pub backend: WindowSnapBackend,
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
    #[serde(default)]
    pub target: String,
    #[serde(default = "default_dry_run")]
    pub dry_run: bool,
}

#[derive(Deserialize)]
pub struct AmbilightExecReq {
    pub leds: Vec<[u8; 3]>,
    #[serde(default = "default_wled_host")]
    pub host: String,
    #[serde(default = "default_wled_port")]
    pub port: u16,
    #[serde(default = "default_timeout_sec")]
    pub timeout_sec: u8,
    #[serde(default = "default_dry_run")]
    pub dry_run: bool,
}

#[derive(Deserialize)]
pub struct BrightnessExecReq {
    pub display_id: String,
    pub brightness: u8,
    #[serde(default = "default_ddc_backend")]
    pub backend: String,
    #[serde(default = "default_dry_run")]
    pub dry_run: bool,
}

#[derive(Deserialize)]
pub struct BackupSnapshotReq {
    pub id: String,
    #[serde(default)]
    pub parent_id: Option<String>,
    pub root_path: String,
    pub created_unix_ms: u64,
    pub files: BTreeMap<String, Vec<u8>>,
}

#[derive(Deserialize)]
pub struct BackupRestoreReq {
    pub entry: SnapshotFileEntry,
}

const fn default_dry_run() -> bool {
    true
}
fn default_wled_host() -> String {
    "127.0.0.1".to_owned()
}
const fn default_wled_port() -> u16 {
    21324
}
const fn default_timeout_sec() -> u8 {
    2
}
fn default_ddc_backend() -> String {
    "linux_ddc".to_owned()
}

#[derive(Deserialize)]
pub struct CoolingEvalReq {
    pub points: Vec<(f64, f64)>,
    pub temps_c: Vec<f64>,
    #[serde(default)]
    pub prev_temp_c: Option<f64>,
    #[serde(default = "default_hysteresis")]
    pub hysteresis_c: f64,
    #[serde(default)]
    pub zero_rpm_below_c: Option<f64>,
}

const fn default_hysteresis() -> f64 {
    2.0
}

#[derive(Deserialize)]
pub struct CrosspointReq {
    pub source_id: String,
    pub sink_id: String,
    #[serde(default)]
    pub gain_db: f64,
    #[serde(default)]
    pub muted: bool,
}

#[derive(Deserialize)]
pub struct ScreenReq {
    pub node_id: String,
    pub width: f64,
    pub height: f64,
}

#[derive(Deserialize)]
pub struct EdgeReq {
    pub from_node: String,
    pub edge: EdgeDirection,
    pub to_node: String,
}

#[derive(Deserialize)]
pub struct PointerReq {
    pub node_id: String,
    pub x: f64,
    pub y: f64,
}

#[derive(Deserialize)]
pub struct UsbReq {
    pub bus_id: String,
    #[serde(default)]
    pub client_node: Option<String>,
}

#[derive(Deserialize)]
pub struct ZtnaEvalReq {
    pub rules: Vec<ZtnaRule>,
    pub identity_group: String,
    pub posture: DevicePosture,
    pub service: String,
    pub port: u16,
}

#[derive(Deserialize)]
pub struct FleetComplianceReq {
    pub policy: FleetPolicySpec,
    pub posture: DevicePosture,
}

#[derive(Deserialize)]
pub struct ClipboardQuery {
    #[serde(default)]
    pub query: String,
    #[serde(default)]
    pub pinned_only: bool,
}

#[derive(Deserialize)]
pub struct StorageAnalyzeReq {
    pub root_path: String,
    #[serde(default)]
    pub visualization: Option<StorageVisualizationKind>,
}

#[derive(Deserialize)]
pub struct ZonesResolveReq {
    pub layout: ZoneLayoutSpec,
    pub viewport_w: f64,
    pub viewport_h: f64,
    #[serde(default)]
    pub snap_x: Option<f64>,
    #[serde(default)]
    pub snap_y: Option<f64>,
}

#[derive(Deserialize)]
pub struct CruTimingReq {
    pub h_active: u32,
    pub v_active: u32,
    #[serde(default = "default_refresh_hz")]
    pub refresh_hz: f64,
}

const fn default_refresh_hz() -> f64 {
    60.0
}

/// Build the `/api/v1/node/parity/*` Axum router for `ozma-node`.
pub fn parity_router() -> Router {
    let state = NodeParityState::default();
    Router::new()
        .route("/api/v1/node/parity/capabilities", get(api_capabilities))
        .route("/api/v1/node/parity/triggers/flows", post(api_add_flow))
        .route("/api/v1/node/parity/triggers/dispatch", post(api_dispatch))
        .route("/api/v1/node/parity/spatial/cooling", post(api_cooling))
        .route("/api/v1/node/parity/spatial/zones", post(api_spatial_zones))
        .route(
            "/api/v1/node/parity/spatial/cru_timing",
            post(api_cru_timing),
        )
        .route("/api/v1/node/parity/spatial/snap", post(api_spatial_snap))
        .route(
            "/api/v1/node/parity/spatial/ambilight",
            post(api_spatial_ambilight),
        )
        .route(
            "/api/v1/node/parity/spatial/brightness",
            post(api_spatial_brightness),
        )
        .route("/api/v1/node/parity/audio/crosspoint", post(api_crosspoint))
        .route("/api/v1/node/parity/peripheral/screen", post(api_screen))
        .route("/api/v1/node/parity/peripheral/edge", post(api_edge))
        .route("/api/v1/node/parity/peripheral/pointer", post(api_pointer))
        .route(
            "/api/v1/node/parity/peripheral/usb/publish",
            post(api_usb_publish),
        )
        .route(
            "/api/v1/node/parity/peripheral/usb/attach",
            post(api_usb_attach),
        )
        .route("/api/v1/node/parity/ztna/evaluate", post(api_ztna_eval))
        .route(
            "/api/v1/node/parity/fleet/compliance",
            post(api_fleet_compliance),
        )
        .route("/api/v1/node/parity/net/health", post(api_net_health))
        .route(
            "/api/v1/node/parity/backup/snapshot",
            post(api_backup_snapshot),
        )
        .route(
            "/api/v1/node/parity/backup/restore",
            post(api_backup_restore),
        )
        .route(
            "/api/v1/node/parity/peripheral/clipboard",
            post(api_push_clipboard).get(api_query_clipboard),
        )
        .route(
            "/api/v1/node/parity/storage/analyze",
            post(api_storage_analyze),
        )
        .with_state(state)
}

async fn api_capabilities() -> Json<serde_json::Value> {
    Json(serde_json::json!({
        "node_runtime": "rust",
        "pillars": ["triggers", "spatial_cooling", "audio_matrix", "peripheral_mesh", "ztna_fleet"]
    }))
}

async fn api_add_flow(
    State(state): State<NodeParityState>,
    Json(flow): Json<TriggerFlow>,
) -> Json<serde_json::Value> {
    let id = flow.id.clone();
    if let Ok(mut guard) = state.fabric.lock() {
        guard.add_flow(flow);
    }
    Json(serde_json::json!({ "added": id }))
}

async fn api_dispatch(
    State(state): State<NodeParityState>,
    Json(event): Json<TriggerEvent>,
) -> Json<serde_json::Value> {
    let flows_snapshot: Vec<TriggerFlow> = state
        .fabric
        .lock()
        .map(|g| {
            let matched = g.dispatch(&event);
            g.flows
                .iter()
                .filter(|f| matched.contains(&f.id))
                .cloned()
                .collect()
        })
        .unwrap_or_default();

    let mut matched_ids = Vec::with_capacity(flows_snapshot.len());
    let mut executed_actions = Vec::new();
    for flow in flows_snapshot {
        matched_ids.push(flow.id.clone());
        for action in flow.actions {
            let outcome = match action.kind.as_str() {
                "audio.mute" => {
                    let mut audio = state.audio.lock().expect("audio mutex");
                    let cp = audio.set_crosspoint(&action.target, "master", 0.0, true);
                    serde_json::json!({ "kind": action.kind, "muted": cp.muted })
                }
                "audio.volume" => {
                    let level = event.value.unwrap_or(100.0).clamp(0.0, 100.0);
                    let gain_db = if level <= 0.0 {
                        -96.0
                    } else {
                        20.0 * (level / 100.0).log10()
                    };
                    let mut audio = state.audio.lock().expect("audio mutex");
                    let cp = audio.set_crosspoint(&action.target, "master", gain_db, false);
                    serde_json::json!({ "kind": action.kind, "gain_db": cp.gain_db, "linear_gain": cp.linear_gain })
                }
                "peripheral.usb_attach" => {
                    let mut mesh = state.mesh.lock().expect("mesh mutex");
                    let attached = mesh.attach_usb(&action.target, "local-node").is_ok();
                    serde_json::json!({ "kind": action.kind, "bus_id": action.target, "attached": attached })
                }
                "cooling.curve" => {
                    let duty = evaluate_fan_curve(
                        &[(30.0, 20.0), (80.0, 100.0)],
                        &[event.value.unwrap_or(55.0)],
                        None,
                        2.0,
                        None,
                    );
                    serde_json::json!({ "kind": action.kind, "duty_pct": duty })
                }
                _ => {
                    serde_json::json!({ "kind": action.kind, "target": action.target, "dispatched": true })
                }
            };
            executed_actions.push(outcome);
        }
    }
    Json(serde_json::json!({
        "matched_flows": matched_ids,
        "executed_actions": executed_actions,
    }))
}

async fn api_cooling(Json(req): Json<CoolingEvalReq>) -> Json<serde_json::Value> {
    let duty = evaluate_fan_curve(
        &req.points,
        &req.temps_c,
        req.prev_temp_c,
        req.hysteresis_c,
        req.zero_rpm_below_c,
    );
    Json(serde_json::json!({ "duty_pct": duty }))
}

async fn api_crosspoint(
    State(state): State<NodeParityState>,
    Json(req): Json<CrosspointReq>,
) -> Json<AudioCrosspoint> {
    let mut guard = state.audio.lock().expect("audio mutex");
    Json(guard.set_crosspoint(&req.source_id, &req.sink_id, req.gain_db, req.muted))
}

async fn api_screen(
    State(state): State<NodeParityState>,
    Json(req): Json<ScreenReq>,
) -> StatusCode {
    if let Ok(mut guard) = state.mesh.lock() {
        guard.register_screen(&req.node_id, req.width, req.height);
    }
    StatusCode::OK
}

async fn api_edge(State(state): State<NodeParityState>, Json(req): Json<EdgeReq>) -> StatusCode {
    if let Ok(mut guard) = state.mesh.lock() {
        guard.link_edge(&req.from_node, req.edge, &req.to_node);
    }
    StatusCode::OK
}

async fn api_pointer(
    State(state): State<NodeParityState>,
    Json(req): Json<PointerReq>,
) -> Json<PointerStepResult> {
    let guard = state.mesh.lock().expect("mesh mutex");
    Json(guard.step_pointer(&req.node_id, req.x, req.y))
}

async fn api_usb_publish(
    State(state): State<NodeParityState>,
    Json(req): Json<UsbReq>,
) -> StatusCode {
    if let Ok(mut guard) = state.mesh.lock() {
        guard.publish_usb(&req.bus_id);
    }
    StatusCode::OK
}

async fn api_usb_attach(
    State(state): State<NodeParityState>,
    Json(req): Json<UsbReq>,
) -> Result<Json<serde_json::Value>, (StatusCode, Json<serde_json::Value>)> {
    let client = req.client_node.unwrap_or_default();
    let mut guard = state.mesh.lock().expect("mesh mutex");
    match guard.attach_usb(&req.bus_id, &client) {
        Ok(()) => Ok(Json(
            serde_json::json!({ "attached": true, "bus_id": req.bus_id, "client_node": client }),
        )),
        Err(msg) => Err((
            StatusCode::CONFLICT,
            Json(serde_json::json!({ "error": msg })),
        )),
    }
}

async fn api_ztna_eval(Json(req): Json<ZtnaEvalReq>) -> Json<ZtnaDecision> {
    Json(evaluate_ztna_access(
        &req.rules,
        &req.identity_group,
        &req.posture,
        &req.service,
        req.port,
    ))
}

async fn api_fleet_compliance(Json(req): Json<FleetComplianceReq>) -> Json<FleetComplianceReport> {
    Json(evaluate_fleet_compliance(&req.policy, &req.posture))
}

fn run_argv_or_dry_run(argv: &[String], dry_run: bool) -> serde_json::Value {
    if dry_run || argv.is_empty() {
        return serde_json::json!({ "executed": false, "dry_run": true, "argv": argv });
    }
    match Command::new(&argv[0]).args(&argv[1..]).output() {
        Ok(out) => serde_json::json!({
            "executed": true,
            "dry_run": false,
            "argv": argv,
            "status": out.status.code(),
        }),
        Err(err) => serde_json::json!({
            "executed": false,
            "dry_run": false,
            "argv": argv,
            "error": err.to_string(),
        }),
    }
}

async fn api_spatial_snap(Json(req): Json<WindowSnapExecReq>) -> Json<serde_json::Value> {
    let argv = build_window_snap_argv(req.backend, req.x, req.y, req.w, req.h, &req.target);
    Json(run_argv_or_dry_run(&argv, req.dry_run))
}

async fn api_spatial_ambilight(Json(req): Json<AmbilightExecReq>) -> Json<serde_json::Value> {
    let pkt = encode_wled_drgb_packet(&req.leds, req.timeout_sec);
    if req.dry_run {
        return Json(serde_json::json!({
            "sent": false,
            "dry_run": true,
            "host": req.host,
            "port": req.port,
            "bytes": pkt.len(),
        }));
    }
    let addr = format!("{}:{}", req.host, req.port);
    let sent = UdpSocket::bind("0.0.0.0:0")
        .and_then(|sock| sock.send_to(&pkt, addr))
        .map(|n| serde_json::json!({ "sent": true, "dry_run": false, "bytes": n }))
        .unwrap_or_else(|e| serde_json::json!({ "sent": false, "error": e.to_string() }));
    Json(sent)
}

async fn api_spatial_brightness(Json(req): Json<BrightnessExecReq>) -> Json<serde_json::Value> {
    let pct = req.brightness.min(100);
    let argv = match req.backend.as_str() {
        "macos_m1ddc" => vec![
            "m1ddc".into(),
            "display".into(),
            req.display_id,
            "set".into(),
            "luminance".into(),
            pct.to_string(),
        ],
        _ => vec![
            "ddcutil".into(),
            "--display".into(),
            req.display_id,
            "setvcp".into(),
            "10".into(),
            pct.to_string(),
        ],
    };
    Json(run_argv_or_dry_run(&argv, req.dry_run))
}

async fn api_net_health(Json(samples): Json<Vec<LinkQualitySample>>) -> Json<NetworkHealthSummary> {
    Json(summarize_network_health(&samples))
}

async fn api_backup_snapshot(
    State(state): State<NodeParityState>,
    Json(req): Json<BackupSnapshotReq>,
) -> Result<Json<SnapshotManifest>, (StatusCode, Json<serde_json::Value>)> {
    let mut guard = state.backup.lock().expect("backup mutex");
    guard
        .create_snapshot(
            &req.id,
            req.parent_id.as_deref(),
            &req.root_path,
            req.created_unix_ms,
            &req.files,
        )
        .map(Json)
        .map_err(|e| {
            (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({ "error": e.to_string() })),
            )
        })
}

async fn api_backup_restore(
    State(state): State<NodeParityState>,
    Json(req): Json<BackupRestoreReq>,
) -> Result<Json<serde_json::Value>, (StatusCode, Json<serde_json::Value>)> {
    let guard = state.backup.lock().expect("backup mutex");
    guard
        .restore_file(&req.entry)
        .map(|bytes| Json(serde_json::json!({ "bytes": bytes })))
        .map_err(|e| {
            (
                StatusCode::NOT_FOUND,
                Json(serde_json::json!({ "error": e.to_string() })),
            )
        })
}

async fn api_push_clipboard(
    State(state): State<NodeParityState>,
    Json(entry): Json<ClipboardEntry>,
) -> StatusCode {
    if let Ok(mut guard) = state.mesh.lock() {
        guard.push_clipboard(entry);
    }
    StatusCode::OK
}

async fn api_query_clipboard(
    State(state): State<NodeParityState>,
    Query(q): Query<ClipboardQuery>,
) -> Json<Vec<ClipboardEntry>> {
    let guard = state.mesh.lock().expect("mesh mutex");
    Json(guard.query_clipboard(&q.query, q.pinned_only))
}

async fn api_storage_analyze(
    Json(req): Json<StorageAnalyzeReq>,
) -> Result<Json<serde_json::Value>, (StatusCode, Json<serde_json::Value>)> {
    let mut index = StorageIndex::new();
    index
        .scan_dir(Path::new(&req.root_path), &[])
        .map_err(|e| {
            (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({ "error": e.to_string() })),
            )
        })?;
    Ok(Json(index.build_storage_display_ir_with_viz(
        &req.root_path,
        SystemIndexKind::OzmaNative,
        req.visualization.unwrap_or_default(),
    )))
}

async fn api_spatial_zones(
    Json(req): Json<ZonesResolveReq>,
) -> Result<Json<serde_json::Value>, (StatusCode, Json<serde_json::Value>)> {
    req.layout.validate().map_err(|e| {
        (
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(serde_json::json!({ "error": e.to_string() })),
        )
    })?;
    let zones: Vec<ZoneRect> = req.layout.resolve_zones(req.viewport_w, req.viewport_h);
    let snapped = match (req.snap_x, req.snap_y) {
        (Some(px), Some(py)) => req
            .layout
            .snap_point(px, py, req.viewport_w, req.viewport_h),
        _ => None,
    };
    Ok(Json(
        serde_json::json!({ "zones": zones, "snapped_zone": snapped }),
    ))
}

async fn api_cru_timing(Json(req): Json<CruTimingReq>) -> Json<DetailedTimingSpec> {
    Json(compute_cvt_rb_timing(
        req.h_active,
        req.v_active,
        req.refresh_hz,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ozma_node_pillars_1_to_4_work_natively() {
        // Pillar 1
        let mut fabric = TriggerFabricEngine::new();
        fabric.add_flow(TriggerFlow {
            id: "hot-fan".into(),
            kind: TriggerKind::SensorThreshold,
            key: None,
            sensor_id: Some("cpu".into()),
            condition: Some(TriggerCondition {
                app_id: None,
                title_contains: None,
                scenario_id: Some("gaming".into()),
                min_value: Some(75.0),
            }),
            actions: vec![TriggerAction {
                kind: "cooling.curve".into(),
                target: "turbo".into(),
            }],
            enabled: true,
        });
        let hits = fabric.dispatch(&TriggerEvent {
            kind: TriggerKind::SensorThreshold,
            key: None,
            app_id: None,
            title: None,
            scenario_id: Some("gaming".into()),
            sensor_id: Some("cpu".into()),
            value: Some(82.0),
        });
        assert_eq!(hits, vec!["hot-fan"]);

        // Pillar 2
        let sway = build_window_snap_argv(WindowSnapBackend::LinuxSway, 10, 20, 800, 600, "code");
        assert_eq!(sway[0], "swaymsg");
        assert_eq!(encode_wled_drgb_packet(&[[255, 0, 0]], 2).len(), 5);
        assert_eq!(encode_adalight_packet(&[[255, 0, 0]])[..3], *b"Ada");
        let duty = evaluate_fan_curve(&[(30.0, 20.0), (80.0, 100.0)], &[55.0], None, 2.0, None);
        assert!((duty - 60.0).abs() < 0.01);

        // Pillar 3
        let mut audio = AudioMatrixState::new();
        let cp = audio.set_crosspoint("mic", "stream", -6.0, false);
        assert!((cp.linear_gain - 0.501187).abs() < 1e-4);

        // Pillar 4
        let mut mesh = PeripheralMeshState::new();
        mesh.register_screen("desk", 2560.0, 1440.0);
        mesh.register_screen("lap", 1920.0, 1080.0);
        mesh.link_edge("desk", EdgeDirection::Right, "lap");
        let step = mesh.step_pointer("desk", 2565.0, 720.0);
        assert!(step.transitioned);
        assert_eq!(step.active_node, "lap");
        assert_eq!(step.y, 540.0);

        mesh.publish_usb("1-2");
        assert!(mesh.attach_usb("1-2", "desk").is_ok());
        assert!(mesh.attach_usb("1-2", "lap").is_err());
    }

    #[tokio::test]
    async fn ozma_node_parity_axum_router_works() {
        use axum::body::Body;
        use axum::http::Request;
        use tower::ServiceExt;

        let app = parity_router();
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/v1/node/parity/capabilities")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);

        let cool = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/v1/node/parity/spatial/cooling")
                    .header("content-type", "application/json")
                    .body(Body::from(
                        r#"{"points":[[30,20],[80,100]],"temps_c":[55]}"#,
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(cool.status(), StatusCode::OK);

        let snap = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/v1/node/parity/spatial/snap")
                    .header("content-type", "application/json")
                    .body(Body::from(r#"{"backend":"linux_sway","x":0,"y":0,"w":960,"h":1080,"target":"code","dry_run":true}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(snap.status(), StatusCode::OK);

        let backup = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/v1/node/parity/backup/snapshot")
                    .header("content-type", "application/json")
                    .body(Body::from(r#"{"id":"s1","root_path":"/tmp","created_unix_ms":1000,"files":{"a.txt":[104,105]}}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(backup.status(), StatusCode::OK);

        let clip = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/v1/node/parity/peripheral/clipboard")
                    .header("content-type", "application/json")
                    .body(Body::from(r#"{"source_node":"desk","format":"text/plain","content":"hello","pinned":true}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(clip.status(), StatusCode::OK);

        let storage = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/v1/node/parity/storage/analyze")
                    .header("content-type", "application/json")
                    .body(Body::from(
                        r#"{"root_path":".","visualization":"sunburst"}"#,
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(storage.status(), StatusCode::OK);

        let zones = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/v1/node/parity/spatial/zones")
                    .header("content-type", "application/json")
                    .body(Body::from(r#"{"layout":{"id":"p1","name":"Priority","kind":"priority_grid","zone_count":3},"viewport_w":1920,"viewport_h":1080,"snap_x":960,"snap_y":540}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(zones.status(), StatusCode::OK);

        let cru = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/v1/node/parity/spatial/cru_timing")
                    .header("content-type", "application/json")
                    .body(Body::from(
                        r#"{"h_active":2560,"v_active":1440,"refresh_hz":144.0}"#,
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(cru.status(), StatusCode::OK);
    }
}
