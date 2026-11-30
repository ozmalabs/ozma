// SPDX-License-Identifier: AGPL-3.0-only
//! Content-aware region-of-interest (ROI) planning from
//! [`ozma_display_ir::scene::RegionHint`].
//!
//! Converts physical-scene [`RegionHint`]s into an [`EncodingRegionPlan`] with
//! frame-clamped pixel rectangles, normalized coordinates, quality offsets
//! (`qoffset`), a dirty-region union bounding box, and FFmpeg `addroi`
//! filter-graph expressions.

use ozma_display_ir::scene::{Rect, RegionHint, RegionKind};
use serde::{Deserialize, Serialize};

/// Default FFmpeg `qoffset` for [`RegionKind::Text`] (sharpest quality).
pub const DEFAULT_TEXT_QOFFSET: f32 = -0.40;
/// Default FFmpeg `qoffset` for [`RegionKind::Ui`] (medium-sharp quality).
pub const DEFAULT_UI_QOFFSET: f32 = -0.20;
/// Default FFmpeg `qoffset` for [`RegionKind::Media`] (neutral / standard bitrate).
pub const DEFAULT_MEDIA_QOFFSET: f32 = 0.0;
/// Default maximum number of ROIs emitted in an [`EncodingRegionPlan`].
pub const DEFAULT_MAX_ROIS: usize = 32;

const QOFFSET_EPSILON: f32 = 1e-4;

/// Policy mapping [`RegionKind`] values to FFmpeg `qoffset` biases and ROI caps.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RegionPolicy {
    /// Quality offset for [`RegionKind::Text`] in `[-1.0, 1.0]` (negative = sharper).
    pub text_qoffset: f32,
    /// Quality offset for [`RegionKind::Ui`] in `[-1.0, 1.0]`.
    pub ui_qoffset: f32,
    /// Quality offset for [`RegionKind::Media`] in `[-1.0, 1.0]`.
    pub media_qoffset: f32,
    /// Maximum number of ROIs to retain in [`EncodingRegionPlan::rois`].
    pub max_rois: usize,
}

impl Default for RegionPolicy {
    fn default() -> Self {
        Self {
            text_qoffset: DEFAULT_TEXT_QOFFSET,
            ui_qoffset: DEFAULT_UI_QOFFSET,
            media_qoffset: DEFAULT_MEDIA_QOFFSET,
            max_rois: DEFAULT_MAX_ROIS,
        }
    }
}

impl RegionPolicy {
    /// Returns the clamped `qoffset` in `[-1.0, 1.0]` for `kind`.
    pub fn qoffset_for(&self, kind: RegionKind) -> f32 {
        let raw = match kind {
            RegionKind::Text => self.text_qoffset,
            RegionKind::Ui => self.ui_qoffset,
            RegionKind::Media => self.media_qoffset,
        };
        if raw.is_nan() {
            0.0
        } else {
            raw.clamp(-1.0, 1.0)
        }
    }
}

/// Normalized `[0.0, 1.0]` rectangle relative to the encoded frame dimensions.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct NormalizedRect {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

/// A single frame-clamped region of interest with quality bias.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RegionRoi {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
    pub normalized: NormalizedRect,
    pub kind: RegionKind,
    pub z_order: i32,
    pub qoffset: f32,
}

impl RegionRoi {
    /// Returns the pixel rectangle as an [`ozma_display_ir::scene::Rect`].
    pub fn to_rect(&self) -> Rect {
        Rect::new(self.x as i32, self.y as i32, self.width, self.height)
    }

    /// Formats this ROI as an FFmpeg `addroi` filter expression.
    pub fn to_ffmpeg_addroi(&self) -> String {
        format!(
            "addroi=x={}:y={}:w={}:h={}:qoffset={:.3}",
            self.x, self.y, self.width, self.height, self.qoffset
        )
    }
}

/// Encoder region plan derived from [`RegionHint`]s for a specific frame size.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct EncodingRegionPlan {
    pub frame_width: u32,
    pub frame_height: u32,
    pub rois: Vec<RegionRoi>,
    pub dirty_bounds: Option<Rect>,
}

impl EncodingRegionPlan {
    /// Builds an [`EncodingRegionPlan`] using [`RegionPolicy::default()`].
    pub fn from_hints(hints: &[RegionHint], frame_width: u32, frame_height: u32) -> Self {
        Self::from_hints_with_policy(hints, frame_width, frame_height, &RegionPolicy::default())
    }

    /// Builds an [`EncodingRegionPlan`] using an explicit [`RegionPolicy`].
    pub fn from_hints_with_policy(
        hints: &[RegionHint],
        frame_width: u32,
        frame_height: u32,
        policy: &RegionPolicy,
    ) -> Self {
        if frame_width == 0 || frame_height == 0 || hints.is_empty() {
            return Self {
                frame_width,
                frame_height,
                rois: Vec::new(),
                dirty_bounds: None,
            };
        }

        let mut rois = Vec::with_capacity(hints.len());
        let mut dirty_bounds: Option<Rect> = None;

        for hint in hints {
            let Some((x, y, width, height)) =
                clamp_rect_to_frame(hint.bounds, frame_width, frame_height)
            else {
                continue;
            };

            let clamped_rect = Rect::new(x as i32, y as i32, width, height);
            dirty_bounds = Some(match dirty_bounds {
                Some(acc) => acc.union(&clamped_rect),
                None => clamped_rect,
            });

            let normalized = NormalizedRect {
                x: x as f32 / frame_width as f32,
                y: y as f32 / frame_height as f32,
                width: width as f32 / frame_width as f32,
                height: height as f32 / frame_height as f32,
            };

            rois.push(RegionRoi {
                x,
                y,
                width,
                height,
                normalized,
                kind: hint.kind,
                z_order: hint.z_order,
                qoffset: policy.qoffset_for(hint.kind),
            });
        }

        if rois.len() > policy.max_rois {
            rois.sort_by(|a, b| {
                kind_priority(a.kind)
                    .cmp(&kind_priority(b.kind))
                    .then_with(|| b.z_order.cmp(&a.z_order))
                    .then_with(|| {
                        (b.width as u64 * b.height as u64).cmp(&(a.width as u64 * a.height as u64))
                    })
            });
            rois.truncate(policy.max_rois);
        }

        Self {
            frame_width,
            frame_height,
            rois,
            dirty_bounds,
        }
    }

    /// Returns `true` when no valid ROIs are present.
    pub fn is_empty(&self) -> bool {
        self.rois.is_empty()
    }

    /// Returns the planned ROIs.
    pub fn rois(&self) -> &[RegionRoi] {
        &self.rois
    }

    /// Returns the union bounding box of all clamped regions, if any.
    pub fn dirty_bounds(&self) -> Option<Rect> {
        self.dirty_bounds
    }

    /// Generates a chained FFmpeg `addroi` filter-graph string for all ROIs with
    /// non-neutral `qoffset`, or `None` if no non-neutral ROIs exist.
    pub fn ffmpeg_addroi_filter(&self) -> Option<String> {
        let filters: Vec<String> = self
            .rois
            .iter()
            .filter(|roi| roi.qoffset.abs() >= QOFFSET_EPSILON)
            .map(RegionRoi::to_ffmpeg_addroi)
            .collect();

        if filters.is_empty() {
            None
        } else {
            Some(filters.join(","))
        }
    }

    /// Prepends any `addroi` filter chain ahead of `base_vf` (for example,
    /// `"format=nv12,hwupload"`), returning `base_vf` unchanged when no
    /// non-neutral ROIs exist.
    pub fn prepend_to_ffmpeg_vf(&self, base_vf: &str) -> String {
        match self.ffmpeg_addroi_filter() {
            Some(roi_chain) if !base_vf.is_empty() => format!("{roi_chain},{base_vf}"),
            Some(roi_chain) => roi_chain,
            None => base_vf.to_owned(),
        }
    }
}

fn kind_priority(kind: RegionKind) -> u8 {
    match kind {
        RegionKind::Text => 0,
        RegionKind::Ui => 1,
        RegionKind::Media => 2,
    }
}

fn clamp_rect_to_frame(
    rect: Rect,
    frame_width: u32,
    frame_height: u32,
) -> Option<(u32, u32, u32, u32)> {
    if rect.is_empty() {
        return None;
    }
    let fw = frame_width as i64;
    let fh = frame_height as i64;
    let x1 = (rect.x as i64).clamp(0, fw);
    let y1 = (rect.y as i64).clamp(0, fh);
    let x2 = (rect.x as i64 + rect.width as i64).clamp(0, fw);
    let y2 = (rect.y as i64 + rect.height as i64).clamp(0, fh);

    if x2 <= x1 || y2 <= y1 {
        return None;
    }

    Some((x1 as u32, y1 as u32, (x2 - x1) as u32, (y2 - y1) as u32))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hint(x: i32, y: i32, w: u32, h: u32, kind: RegionKind, z_order: i32) -> RegionHint {
        RegionHint {
            bounds: Rect::new(x, y, w, h),
            kind,
            z_order,
        }
    }

    #[test]
    fn from_hints_assigns_quality_tiers_and_normalized_coords() {
        let hints = vec![
            hint(100, 200, 400, 100, RegionKind::Text, 2),
            hint(50, 50, 200, 100, RegionKind::Ui, 1),
            hint(600, 300, 320, 180, RegionKind::Media, 0),
        ];

        let plan = EncodingRegionPlan::from_hints(&hints, 1000, 1000);
        assert_eq!(plan.rois.len(), 3);
        assert!(!plan.is_empty());

        let text = &plan.rois[0];
        let ui = &plan.rois[1];
        let media = &plan.rois[2];

        assert!(text.qoffset < ui.qoffset);
        assert!(ui.qoffset < media.qoffset);
        assert_eq!(text.qoffset, DEFAULT_TEXT_QOFFSET);
        assert_eq!(ui.qoffset, DEFAULT_UI_QOFFSET);
        assert_eq!(media.qoffset, DEFAULT_MEDIA_QOFFSET);

        assert!((text.normalized.x - 0.1).abs() < 1e-6);
        assert!((text.normalized.y - 0.2).abs() < 1e-6);
        assert!((text.normalized.width - 0.4).abs() < 1e-6);
        assert!((text.normalized.height - 0.1).abs() < 1e-6);

        assert_eq!(plan.dirty_bounds(), Some(Rect::new(50, 50, 870, 430)));
    }

    #[test]
    fn ffmpeg_addroi_filter_formats_and_skips_neutral_media() {
        let hints = vec![
            hint(10, 20, 300, 40, RegionKind::Text, 2),
            hint(500, 100, 400, 300, RegionKind::Media, 0),
            hint(20, 80, 120, 36, RegionKind::Ui, 1),
        ];

        let plan = EncodingRegionPlan::from_hints(&hints, 1920, 1080);
        let filter = plan.ffmpeg_addroi_filter().expect("expected addroi filter");
        assert_eq!(
            filter,
            "addroi=x=10:y=20:w=300:h=40:qoffset=-0.400,addroi=x=20:y=80:w=120:h=36:qoffset=-0.200"
        );
        assert_eq!(
            plan.prepend_to_ffmpeg_vf("format=nv12,hwupload"),
            "addroi=x=10:y=20:w=300:h=40:qoffset=-0.400,addroi=x=20:y=80:w=120:h=36:qoffset=-0.200,format=nv12,hwupload"
        );
    }

    #[test]
    fn ffmpeg_addroi_filter_is_none_when_only_neutral_media_or_empty() {
        let media_only = vec![hint(0, 0, 640, 480, RegionKind::Media, 0)];
        let plan = EncodingRegionPlan::from_hints(&media_only, 1920, 1080);
        assert_eq!(plan.rois.len(), 1);
        assert_eq!(plan.dirty_bounds(), Some(Rect::new(0, 0, 640, 480)));
        assert_eq!(plan.ffmpeg_addroi_filter(), None);
        assert_eq!(
            plan.prepend_to_ffmpeg_vf("format=nv12,hwupload"),
            "format=nv12,hwupload"
        );

        let empty_plan = EncodingRegionPlan::from_hints(&[], 1920, 1080);
        assert!(empty_plan.is_empty());
        assert_eq!(empty_plan.dirty_bounds(), None);
        assert_eq!(empty_plan.ffmpeg_addroi_filter(), None);
    }

    #[test]
    fn clamping_and_offscreen_edge_cases() {
        let hints = vec![
            // Completely off-screen left/top
            hint(-100, -50, 100, 50, RegionKind::Text, 1),
            // Completely off-screen right/bottom
            hint(1920, 1080, 50, 50, RegionKind::Text, 1),
            // Zero-sized rect
            hint(100, 100, 0, 50, RegionKind::Ui, 1),
            hint(100, 100, 50, 0, RegionKind::Ui, 1),
            // Partially off-screen top-left
            hint(-20, -10, 100, 50, RegionKind::Text, 2),
            // Partially off-screen bottom-right with large width/height
            hint(1800, 1000, u32::MAX, u32::MAX, RegionKind::Ui, 1),
        ];

        let plan = EncodingRegionPlan::from_hints(&hints, 1920, 1080);
        assert_eq!(plan.rois.len(), 2);

        assert_eq!(plan.rois[0].to_rect(), Rect::new(0, 0, 80, 40));
        assert_eq!(plan.rois[1].to_rect(), Rect::new(1800, 1000, 120, 80));
        assert_eq!(plan.dirty_bounds(), Some(Rect::new(0, 0, 1920, 1080)));
    }

    #[test]
    fn zero_frame_dimensions_produce_empty_plan() {
        let hints = vec![hint(10, 10, 100, 100, RegionKind::Text, 1)];
        let plan_w0 = EncodingRegionPlan::from_hints(&hints, 0, 1080);
        let plan_h0 = EncodingRegionPlan::from_hints(&hints, 1920, 0);

        assert!(plan_w0.is_empty());
        assert_eq!(plan_w0.dirty_bounds(), None);
        assert_eq!(plan_w0.ffmpeg_addroi_filter(), None);

        assert!(plan_h0.is_empty());
        assert_eq!(plan_h0.dirty_bounds(), None);
        assert_eq!(plan_h0.ffmpeg_addroi_filter(), None);
    }

    #[test]
    fn policy_caps_rois_by_priority_while_preserving_dirty_bounds() {
        let hints = vec![
            hint(0, 0, 100, 100, RegionKind::Media, 10),
            hint(100, 100, 50, 50, RegionKind::Ui, 1),
            hint(500, 500, 40, 20, RegionKind::Text, 0),
        ];
        let policy = RegionPolicy {
            text_qoffset: -0.5,
            ui_qoffset: -0.25,
            media_qoffset: 0.0,
            max_rois: 2,
        };

        let plan = EncodingRegionPlan::from_hints_with_policy(&hints, 1920, 1080, &policy);
        assert_eq!(plan.rois.len(), 2);
        assert_eq!(plan.rois[0].kind, RegionKind::Text);
        assert_eq!(plan.rois[1].kind, RegionKind::Ui);
        assert_eq!(plan.dirty_bounds(), Some(Rect::new(0, 0, 540, 520)));
    }
}
