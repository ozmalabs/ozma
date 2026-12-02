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
    pub fn snap_point(&self, px: f64, py: f64, viewport_w: f64, viewport_h: f64) -> Option<ZoneRect> {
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
