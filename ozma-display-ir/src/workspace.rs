// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Workspace, zone-snapping, multi-monitor, and overlay-region parity contracts
//! covering PowerToys FancyZones, DisplayFusion, and MagicMirror².

use serde::{Deserialize, Serialize};

use crate::{IrError, IrResult};

/// FancyZones / MagicMirror² / DisplayFusion zone layout family.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ZoneLayoutKind {
    Focus,
    Columns,
    Rows,
    Grid,
    PriorityGrid,
    CustomCanvas,
    MagicMirrorRegions,
}

/// MagicMirror² 9-zone + bar + fullscreen overlay region names.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MagicMirrorRegion {
    TopBar,
    TopLeft,
    TopCenter,
    TopRight,
    UpperThird,
    MiddleCenter,
    LowerThird,
    BottomLeft,
    BottomCenter,
    BottomRight,
    BottomBar,
    FullscreenAbove,
    FullscreenBelow,
}

impl MagicMirrorRegion {
    /// All 13 canonical MagicMirror² regions.
    pub const ALL: &'static [Self] = &[
        Self::TopBar,
        Self::TopLeft,
        Self::TopCenter,
        Self::TopRight,
        Self::UpperThird,
        Self::MiddleCenter,
        Self::LowerThird,
        Self::BottomLeft,
        Self::BottomCenter,
        Self::BottomRight,
        Self::BottomBar,
        Self::FullscreenAbove,
        Self::FullscreenBelow,
    ];

    /// Resolve a region into a concrete rectangle inside `(width, height)`.
    #[must_use]
    pub fn resolve_rect(self, width: f64, height: f64) -> ZoneRect {
        let w = width.max(1.0);
        let h = height.max(1.0);
        let (x, y, rw, rh) = match self {
            Self::TopBar => (0.0, 0.0, w, h * 0.12),
            Self::TopLeft => (0.0, h * 0.12, w / 3.0, h * 0.25),
            Self::TopCenter => (w / 3.0, h * 0.12, w / 3.0, h * 0.25),
            Self::TopRight => (2.0 * w / 3.0, h * 0.12, w / 3.0, h * 0.25),
            Self::UpperThird => (0.0, h * 0.37, w, h * 0.14),
            Self::MiddleCenter => (w * 0.15, h * 0.40, w * 0.70, h * 0.20),
            Self::LowerThird => (0.0, h * 0.51, w, h * 0.12),
            Self::BottomLeft => (0.0, h * 0.63, w / 3.0, h * 0.25),
            Self::BottomCenter => (w / 3.0, h * 0.63, w / 3.0, h * 0.25),
            Self::BottomRight => (2.0 * w / 3.0, h * 0.63, w / 3.0, h * 0.25),
            Self::BottomBar => (0.0, h * 0.88, w, h * 0.12),
            Self::FullscreenAbove | Self::FullscreenBelow => (0.0, 0.0, w, h),
        };
        let label = format!("{self:?}");
        ZoneRect {
            id: format!("mm-{}", label.to_ascii_lowercase()),
            index: 0,
            x,
            y,
            width: rw,
            height: rh,
            label: Some(label),
            region: Some(self),
        }
    }
}

/// Concrete resolved zone rectangle in viewport pixel coordinates.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ZoneRect {
    pub id: String,
    pub index: usize,
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub region: Option<MagicMirrorRegion>,
}

impl ZoneRect {
    /// Return `true` if `(px, py)` lies within this zone (expanded by `radius`).
    #[must_use]
    pub fn contains_with_radius(&self, px: f64, py: f64, radius: f64) -> bool {
        let r = radius.max(0.0);
        px >= self.x - r
            && px <= self.x + self.width + r
            && py >= self.y - r
            && py <= self.y + self.height + r
    }

    /// Squared distance from `(px, py)` to the center of this zone.
    #[must_use]
    pub fn center_distance_sq(&self, px: f64, py: f64) -> f64 {
        let cx = self.x + self.width * 0.5;
        let cy = self.y + self.height * 0.5;
        (px - cx).powi(2) + (py - cy).powi(2)
    }
}

/// Declarative FancyZones-compatible layout specification.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ZoneLayoutSpec {
    pub id: String,
    pub name: String,
    pub kind: ZoneLayoutKind,
    #[serde(default = "default_zone_count")]
    pub zone_count: usize,
    #[serde(default = "default_spacing_px")]
    pub spacing_px: f64,
    #[serde(default = "default_sensitivity_px")]
    pub sensitivity_radius_px: f64,
    #[serde(default)]
    pub custom_zones: Vec<ZoneRect>,
}

const fn default_zone_count() -> usize {
    3
}
const fn default_spacing_px() -> f64 {
    16.0
}
const fn default_sensitivity_px() -> f64 {
    20.0
}

impl ZoneLayoutSpec {
    /// Validate layout bounds and finite geometry.
    pub fn validate(&self) -> IrResult<()> {
        if self.id.trim().is_empty() {
            return Err(IrError::EmptyField("zone_layout.id"));
        }
        if !self.spacing_px.is_finite() || self.spacing_px < 0.0 {
            return Err(IrError::InvalidValue {
                field: "zone_layout.spacing_px",
                message: "spacing_px must be finite and >= 0".to_owned(),
            });
        }
        if !self.sensitivity_radius_px.is_finite() || self.sensitivity_radius_px < 0.0 {
            return Err(IrError::InvalidValue {
                field: "zone_layout.sensitivity_radius_px",
                message: "sensitivity_radius_px must be finite and >= 0".to_owned(),
            });
        }
        if self.kind != ZoneLayoutKind::MagicMirrorRegions && self.zone_count == 0 {
            return Err(IrError::InvalidValue {
                field: "zone_layout.zone_count",
                message: "zone_count must be >= 1".to_owned(),
            });
        }
        Ok(())
    }

    /// Resolve concrete [`ZoneRect`]s for a `(viewport_w, viewport_h)` surface.
    #[must_use]
    pub fn resolve_zones(&self, viewport_w: f64, viewport_h: f64) -> Vec<ZoneRect> {
        let w = viewport_w.max(1.0);
        let h = viewport_h.max(1.0);
        let gap = self.spacing_px.max(0.0);
        let n = self.zone_count.max(1);

        match self.kind {
            ZoneLayoutKind::CustomCanvas => {
                if self.custom_zones.is_empty() {
                    return vec![ZoneRect {
                        id: "zone-0".to_owned(),
                        index: 0,
                        x: gap,
                        y: gap,
                        width: (w - 2.0 * gap).max(1.0),
                        height: (h - 2.0 * gap).max(1.0),
                        label: Some("Zone 1".to_owned()),
                        region: None,
                    }];
                }
                self.custom_zones.clone()
            }
            ZoneLayoutKind::MagicMirrorRegions => MagicMirrorRegion::ALL
                .iter()
                .enumerate()
                .map(|(i, region)| {
                    let mut rect = region.resolve_rect(w, h);
                    rect.index = i;
                    rect
                })
                .collect(),
            ZoneLayoutKind::Columns => {
                let total_gap = gap * (n as f64 + 1.0);
                let col_w = ((w - total_gap) / n as f64).max(1.0);
                let zone_h = (h - 2.0 * gap).max(1.0);
                (0..n)
                    .map(|i| ZoneRect {
                        id: format!("zone-{i}"),
                        index: i,
                        x: gap + i as f64 * (col_w + gap),
                        y: gap,
                        width: col_w,
                        height: zone_h,
                        label: Some(format!("Column {}", i + 1)),
                        region: None,
                    })
                    .collect()
            }
            ZoneLayoutKind::Rows => {
                let total_gap = gap * (n as f64 + 1.0);
                let row_h = ((h - total_gap) / n as f64).max(1.0);
                let zone_w = (w - 2.0 * gap).max(1.0);
                (0..n)
                    .map(|i| ZoneRect {
                        id: format!("zone-{i}"),
                        index: i,
                        x: gap,
                        y: gap + i as f64 * (row_h + gap),
                        width: zone_w,
                        height: row_h,
                        label: Some(format!("Row {}", i + 1)),
                        region: None,
                    })
                    .collect()
            }
            ZoneLayoutKind::Grid => {
                let cols = (n as f64).sqrt().ceil() as usize;
                let rows = n.div_ceil(cols);
                let cell_w = ((w - gap * (cols as f64 + 1.0)) / cols as f64).max(1.0);
                let cell_h = ((h - gap * (rows as f64 + 1.0)) / rows as f64).max(1.0);
                (0..n)
                    .map(|i| {
                        let r = i / cols;
                        let c = i % cols;
                        ZoneRect {
                            id: format!("zone-{i}"),
                            index: i,
                            x: gap + c as f64 * (cell_w + gap),
                            y: gap + r as f64 * (cell_h + gap),
                            width: cell_w,
                            height: cell_h,
                            label: Some(format!("Grid {}", i + 1)),
                            region: None,
                        }
                    })
                    .collect()
            }
            ZoneLayoutKind::PriorityGrid => {
                if n <= 1 {
                    return ZoneLayoutSpec {
                        kind: ZoneLayoutKind::Columns,
                        zone_count: 1,
                        ..self.clone()
                    }
                    .resolve_zones(w, h);
                }
                if n == 2 {
                    let left_w = (w - 3.0 * gap) * 0.65;
                    let right_w = (w - 3.0 * gap) * 0.35;
                    let zone_h = (h - 2.0 * gap).max(1.0);
                    return vec![
                        ZoneRect {
                            id: "zone-0".to_owned(),
                            index: 0,
                            x: gap,
                            y: gap,
                            width: left_w.max(1.0),
                            height: zone_h,
                            label: Some("Primary".to_owned()),
                            region: None,
                        },
                        ZoneRect {
                            id: "zone-1".to_owned(),
                            index: 1,
                            x: gap * 2.0 + left_w,
                            y: gap,
                            width: right_w.max(1.0),
                            height: zone_h,
                            label: Some("Secondary".to_owned()),
                            region: None,
                        },
                    ];
                }
                // Classic 3-column priority grid: 25% | 50% (center) | 25%
                let usable_w = (w - 4.0 * gap).max(3.0);
                let side_w = usable_w * 0.25;
                let center_w = usable_w * 0.50;
                let zone_h = (h - 2.0 * gap).max(1.0);
                vec![
                    ZoneRect {
                        id: "zone-0".to_owned(),
                        index: 0,
                        x: gap,
                        y: gap,
                        width: side_w,
                        height: zone_h,
                        label: Some("Left".to_owned()),
                        region: None,
                    },
                    ZoneRect {
                        id: "zone-1".to_owned(),
                        index: 1,
                        x: gap * 2.0 + side_w,
                        y: gap,
                        width: center_w,
                        height: zone_h,
                        label: Some("Center Priority".to_owned()),
                        region: None,
                    },
                    ZoneRect {
                        id: "zone-2".to_owned(),
                        index: 2,
                        x: gap * 3.0 + side_w + center_w,
                        y: gap,
                        width: side_w,
                        height: zone_h,
                        label: Some("Right".to_owned()),
                        region: None,
                    },
                ]
            }
            ZoneLayoutKind::Focus => {
                let inset = (w.min(h) * 0.06).max(gap);
                (0..n)
                    .map(|i| {
                        let step = i as f64 * (inset * 0.35);
                        ZoneRect {
                            id: format!("zone-{i}"),
                            index: i,
                            x: inset + step,
                            y: inset + step,
                            width: (w - 2.0 * inset - step).max(1.0),
                            height: (h - 2.0 * inset - step).max(1.0),
                            label: Some(format!("Focus {}", i + 1)),
                            region: None,
                        }
                    })
                    .collect()
            }
        }
    }

    /// Snap a pointer coordinate `(px, py)` to the nearest matching zone.
    #[must_use]
    pub fn snap_point(
        &self,
        px: f64,
        py: f64,
        viewport_w: f64,
        viewport_h: f64,
    ) -> Option<ZoneRect> {
        let zones = self.resolve_zones(viewport_w, viewport_h);
        zones
            .into_iter()
            .filter(|z| z.contains_with_radius(px, py, self.sensitivity_radius_px))
            .min_by(|a, b| {
                a.center_distance_sq(px, py)
                    .total_cmp(&b.center_distance_sq(px, py))
            })
    }
}

/// DisplayFusion-compatible multi-monitor wallpaper spanning modes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WallpaperSpanMode {
    PerMonitor,
    SpanAll,
    SpanFill,
    SpanFit,
    Tile,
    Center,
}

/// Physical or virtual monitor definition for DisplayFusion monitor-splitting & profiles.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct MonitorGeometry {
    pub id: String,
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
    #[serde(default = "default_scale")]
    pub scale: f64,
    #[serde(default)]
    pub primary: bool,
    #[serde(default)]
    pub taskbar_enabled: bool,
}

const fn default_scale() -> f64 {
    1.0
}

/// Split a physical monitor into `rows * cols` virtual monitors (DisplayFusion Monitor Splitting).
#[must_use]
pub fn split_monitor(monitor: &MonitorGeometry, rows: usize, cols: usize) -> Vec<MonitorGeometry> {
    let r = rows.max(1);
    let c = cols.max(1);
    let cell_w = (monitor.width / c as f64).max(1.0);
    let cell_h = (monitor.height / r as f64).max(1.0);
    let mut out = Vec::with_capacity(r * c);
    for row in 0..r {
        for col in 0..c {
            let idx = row * c + col;
            out.push(MonitorGeometry {
                id: format!("{}-split-{idx}", monitor.id),
                x: monitor.x + col as f64 * cell_w,
                y: monitor.y + row as f64 * cell_h,
                width: cell_w,
                height: cell_h,
                scale: monitor.scale,
                primary: monitor.primary && idx == 0,
                taskbar_enabled: monitor.taskbar_enabled,
            });
        }
    }
    out
}

/// DisplayFusion-compatible window trigger action.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WindowRuleAction {
    SnapToZone,
    MoveToMonitor,
    SpanMonitors,
    CenterWindow,
    ActivateProfile,
    LockCursorToMonitor,
}

/// DisplayFusion-style window rule / trigger.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WindowRule {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub match_app_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub match_title_contains: Option<String>,
    pub action: WindowRuleAction,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_id: Option<String>,
}

impl WindowRule {
    /// Return `true` if this rule matches `(app_id, title)`.
    #[must_use]
    pub fn matches(&self, app_id: &str, title: &str) -> bool {
        let app_ok = self
            .match_app_id
            .as_ref()
            .is_none_or(|m| m.eq_ignore_ascii_case(app_id));
        let title_ok = self
            .match_title_contains
            .as_ref()
            .is_none_or(|m| title.to_ascii_lowercase().contains(&m.to_ascii_lowercase()));
        app_ok && title_ok
    }
}

/// MagicMirror² `MMM-Pages` parity page-group state.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PageGroupSpec {
    pub id: String,
    pub pages: Vec<String>,
    #[serde(default)]
    pub active_index: usize,
    #[serde(default)]
    pub rotate_interval_sec: u32,
}

impl PageGroupSpec {
    /// Advance to the next page (wrapping around).
    pub fn next_page(&mut self) -> Option<&str> {
        if self.pages.is_empty() {
            return None;
        }
        self.active_index = (self.active_index + 1) % self.pages.len();
        self.pages.get(self.active_index).map(String::as_str)
    }

    /// Move to the previous page (wrapping around).
    pub fn prev_page(&mut self) -> Option<&str> {
        if self.pages.is_empty() {
            return None;
        }
        self.active_index = (self.active_index + self.pages.len() - 1) % self.pages.len();
        self.pages.get(self.active_index).map(String::as_str)
    }
}

/// DisplayFusion per-monitor taskbar edge position.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskbarPosition {
    Top,
    Bottom,
    Left,
    Right,
}

/// DisplayFusion per-monitor taskbar configuration.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskbarSpec {
    pub monitor_id: String,
    pub enabled: bool,
    pub position: TaskbarPosition,
    #[serde(default)]
    pub auto_hide: bool,
    #[serde(default = "default_true")]
    pub show_clock: bool,
    #[serde(default = "default_true")]
    pub show_tray: bool,
    #[serde(default)]
    pub pinned_apps: Vec<String>,
}

const fn default_true() -> bool {
    true
}

/// DisplayFusion native window titlebar button action.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TitlebarButtonKind {
    MoveNextMonitor,
    MovePrevMonitor,
    SpanAllMonitors,
    AlwaysOnTop,
    RollUp,
    OpacityToggle,
    SnapToZone,
}

/// DisplayFusion titlebar button entry.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TitlebarButtonSpec {
    pub kind: TitlebarButtonKind,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hotkey: Option<String>,
}

/// DisplayFusion monitor fading / dimming configuration.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct MonitorFadingSpec {
    pub enabled: bool,
    pub dim_inactive_monitors: bool,
    pub dim_opacity: f64,
    #[serde(default = "default_true")]
    pub exclude_active_window: bool,
}

/// DisplayFusion mouse locking / sticky-edge / wrap configuration.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct MouseManagementSpec {
    #[serde(default)]
    pub lock_cursor_to_monitor: bool,
    #[serde(default)]
    pub sticky_edges_px: f64,
    #[serde(default)]
    pub wrap_edges: bool,
}

/// Global hotkey binding for DisplayFusion / FancyZones actions.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HotkeyBinding {
    pub id: String,
    pub accelerator: String,
    pub action: WindowRuleAction,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_id: Option<String>,
}

/// Saved desktop icon coordinate on a monitor.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DesktopIconSlot {
    pub name: String,
    pub x: f64,
    pub y: f64,
}

/// DisplayFusion desktop icon layout profile.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DesktopIconProfile {
    pub id: String,
    pub name: String,
    pub monitor_id: String,
    #[serde(default)]
    pub icons: Vec<DesktopIconSlot>,
}

/// DisplayFusion per-monitor screensaver configuration.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScreensaverMonitorSpec {
    pub monitor_id: String,
    pub mode: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shader_preset: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub media_url: Option<String>,
}

/// DisplayFusion / OS hardware display mode & bezel configuration.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct MonitorHardwareConfig {
    pub monitor_id: String,
    pub width: u32,
    pub height: u32,
    pub refresh_hz: f64,
    #[serde(default = "default_bit_depth")]
    pub bit_depth: u8,
    #[serde(default)]
    pub rotation_deg: u16,
    #[serde(default = "default_scale_pct")]
    pub scale_percent: u16,
    #[serde(default)]
    pub hdr_enabled: bool,
    #[serde(default)]
    pub vrr_enabled: bool,
    #[serde(default)]
    pub bezel_px: u16,
    #[serde(default)]
    pub primary: bool,
}

const fn default_bit_depth() -> u8 {
    8
}
const fn default_scale_pct() -> u16 {
    100
}

/// CRU (Custom Resolution Utility) timing calculation standard.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TimingStandard {
    Cvt,
    CvtRb,
    CvtRb2,
    Gtf,
    Exact,
    Manual,
}

/// CRU Detailed Timing Descriptor (DTD) parameters.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DetailedTimingSpec {
    pub h_active: u32,
    pub h_front_porch: u32,
    pub h_sync_width: u32,
    pub h_back_porch: u32,
    pub v_active: u32,
    pub v_front_porch: u32,
    pub v_sync_width: u32,
    pub v_back_porch: u32,
    pub pixel_clock_khz: u64,
    pub h_sync_positive: bool,
    pub v_sync_positive: bool,
    #[serde(default)]
    pub interlaced: bool,
    pub timing_standard: TimingStandard,
}

impl DetailedTimingSpec {
    /// Total horizontal pixels (active + blanking).
    #[must_use]
    pub const fn h_total(&self) -> u32 {
        self.h_active + self.h_front_porch + self.h_sync_width + self.h_back_porch
    }

    /// Total vertical lines (active + blanking).
    #[must_use]
    pub const fn v_total(&self) -> u32 {
        self.v_active + self.v_front_porch + self.v_sync_width + self.v_back_porch
    }

    /// Effective vertical refresh rate in Hz.
    #[must_use]
    pub fn refresh_hz(&self) -> f64 {
        let total = u64::from(self.h_total()) * u64::from(self.v_total());
        if total == 0 {
            return 0.0;
        }
        (self.pixel_clock_khz as f64 * 1000.0) / total as f64
    }
}

/// Compute a VESA CVT-RB (Reduced Blanking) detailed timing for `(h_active, v_active, refresh_hz)`.
#[must_use]
pub fn compute_cvt_rb_timing(h_active: u32, v_active: u32, refresh_hz: f64) -> DetailedTimingSpec {
    let ha = h_active.max(64);
    let va = v_active.max(64);
    let hz = refresh_hz.max(1.0);
    let h_front_porch = 48_u32;
    let h_sync_width = 32_u32;
    let h_back_porch = 80_u32; // total H blank = 160 px (CVT-RB)
    let h_total = ha + h_front_porch + h_sync_width + h_back_porch;

    let v_front_porch = 3_u32;
    let v_sync_width = 5_u32;
    // Standard ~460us vertical blanking floor
    let v_blank_lines = ((460.0e-6 * va as f64 * hz).ceil() as u32).max(14);
    let v_back_porch = v_blank_lines.saturating_sub(v_front_porch + v_sync_width);
    let v_total = va + v_front_porch + v_sync_width + v_back_porch;

    let raw_pclk_khz = (f64::from(h_total) * f64::from(v_total) * hz / 1000.0).round() as u64;
    // Align to 250 kHz step per CVT-RB
    let pixel_clock_khz = (raw_pclk_khz / 250) * 250;

    DetailedTimingSpec {
        h_active: ha,
        h_front_porch,
        h_sync_width,
        h_back_porch,
        v_active: va,
        v_front_porch,
        v_sync_width,
        v_back_porch,
        pixel_clock_khz: pixel_clock_khz.max(250),
        h_sync_positive: true,
        v_sync_positive: false,
        interlaced: false,
        timing_standard: TimingStandard::CvtRb,
    }
}

/// CRU FreeSync / VRR range limits.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FreeSyncRangeSpec {
    pub min_hz: u16,
    pub max_hz: u16,
    #[serde(default)]
    pub lfc_supported: bool,
}

/// CRU CTA-861 HDR static metadata block.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct HdrStaticMetadataSpec {
    pub eotf_pq: bool,
    pub max_luminance_nits: f64,
    pub min_luminance_nits: f64,
    pub max_fall_nits: f64,
}

/// Full CRU (Custom Resolution Utility) EDID profile.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CruEdidProfile {
    pub vendor_id: String,
    pub product_code: u16,
    pub monitor_name: String,
    #[serde(default)]
    pub detailed_timings: Vec<DetailedTimingSpec>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub freesync_range: Option<FreeSyncRangeSpec>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hdr_metadata: Option<HdrStaticMetadataSpec>,
    #[serde(default = "default_audio_channels")]
    pub audio_channels: u8,
    #[serde(default)]
    pub max_tmds_clock_mhz: u16,
}

const fn default_audio_channels() -> u8 {
    2
}
