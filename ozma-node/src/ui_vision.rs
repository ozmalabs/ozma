// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Pure-visual UI box detector and [`SceneProvider`] implementation.
//!
//! When OS accessibility trees or browser DOM snapshots are unavailable (e.g.
//! BIOS/UEFI screens, remote VNC/KVM video feeds, or opaque canvas apps),
//! [`HeuristicUiDetector`] locates rectangular UI regions, panels, dialogs,
//! buttons, and text blocks directly from captured RGB/PNG/JPEG frames and
//! emits [`PhysicalNode`]s with [`NodeSource::Vision`].

use std::io::Cursor;
use std::sync::Arc;

use async_trait::async_trait;
use image::RgbImage;
use ozma_display_ir::scene::{NodeRole, NodeSource, PhysicalNode, PhysicalScene, Rect};

use crate::display_compat::SnapshotControl;
use crate::ui_scene::SceneProvider;

const PNG_SIGNATURE: &[u8] = b"\x89PNG\r\n\x1a\n";
const MAX_VISION_PIXELS: usize = 16_777_216;
const MAX_VISION_CANDIDATES: usize = 8_192;

/// Pure-visual detector that extracts UI bounding boxes from a raw RGB, PNG,
/// or JPEG frame.
pub trait VisionDetector: Send + Sync {
    /// Detects UI elements in `jpeg_or_rgb` for a frame of `width x height`.
    fn detect(&self, jpeg_or_rgb: &[u8], width: u32, height: u32) -> Vec<PhysicalNode>;
}

/// Async frame source used by [`VisionSceneProvider`].
#[async_trait]
pub trait FrameSource: Send + Sync {
    /// Captures a single frame as `(encoded_or_rgb_bytes, width, height)`.
    async fn capture_frame(&self) -> Option<(Vec<u8>, u32, u32)>;
}

#[async_trait]
impl FrameSource for SnapshotControl {
    async fn capture_frame(&self) -> Option<(Vec<u8>, u32, u32)> {
        let frame = self.capture().await.ok()?;
        Some((frame.jpeg, frame.format.width, frame.format.height))
    }
}

/// Tuning parameters for [`HeuristicUiDetector`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct HeuristicUiDetectorConfig {
    /// Minimum per-channel pixel difference to treat a pixel as an edge.
    pub edge_threshold: u8,
    /// Minimum detected box width in pixels.
    pub min_width: u32,
    /// Minimum detected box height in pixels.
    pub min_height: u32,
    /// Maximum fraction of viewport area a single box may cover.
    pub max_area_ratio: f32,
    /// IoU threshold above which overlapping boxes are deduplicated.
    pub nms_iou_threshold: f32,
    /// Maximum number of nodes emitted per frame.
    pub max_nodes: usize,
}

impl Default for HeuristicUiDetectorConfig {
    fn default() -> Self {
        Self {
            edge_threshold: 28,
            min_width: 12,
            min_height: 10,
            max_area_ratio: 0.96,
            nms_iou_threshold: 0.85,
            max_nodes: 128,
        }
    }
}

/// Pure-Rust edge/contrast connected-component UI box detector.
#[derive(Clone, Debug, Default)]
pub struct HeuristicUiDetector {
    config: HeuristicUiDetectorConfig,
}

impl HeuristicUiDetector {
    /// Creates a detector with default heuristics.
    pub fn new() -> Self {
        Self::default()
    }

    /// Creates a detector with custom [`HeuristicUiDetectorConfig`].
    pub fn with_config(config: HeuristicUiDetectorConfig) -> Self {
        Self { config }
    }
}

impl VisionDetector for HeuristicUiDetector {
    fn detect(&self, jpeg_or_rgb: &[u8], width: u32, height: u32) -> Vec<PhysicalNode> {
        let Some(pixel_count) = (width as usize).checked_mul(height as usize) else {
            return Vec::new();
        };
        if pixel_count > MAX_VISION_PIXELS {
            return Vec::new();
        }
        let Some(img) = decode_to_rgb(jpeg_or_rgb, width, height) else {
            return Vec::new();
        };
        let Some(decoded_pixels) = (img.width() as usize).checked_mul(img.height() as usize) else {
            return Vec::new();
        };
        if decoded_pixels > MAX_VISION_PIXELS {
            return Vec::new();
        }
        detect_boxes_in_rgb(&img, &self.config)
    }
}

/// [`SceneProvider`] backed by a [`FrameSource`] (such as [`SnapshotControl`])
/// and a [`VisionDetector`].
pub struct VisionSceneProvider {
    source: Arc<dyn FrameSource>,
    detector: Arc<dyn VisionDetector>,
}

impl VisionSceneProvider {
    /// Creates a provider that captures frames from `snapshot` and runs
    /// `detector` on each frame.
    pub fn new(snapshot: SnapshotControl, detector: Arc<dyn VisionDetector>) -> Self {
        Self {
            source: Arc::new(snapshot),
            detector,
        }
    }

    /// Creates a provider from an arbitrary [`FrameSource`] and [`VisionDetector`].
    pub fn with_frame_source(
        source: Arc<dyn FrameSource>,
        detector: Arc<dyn VisionDetector>,
    ) -> Self {
        Self { source, detector }
    }
}

#[async_trait]
impl SceneProvider for VisionSceneProvider {
    async fn capture_scene(&self, _console: Option<&str>) -> Option<PhysicalScene> {
        let (bytes, width, height) = self.source.capture_frame().await?;
        if width == 0 || height == 0 {
            return None;
        }
        let detector = Arc::clone(&self.detector);
        let nodes = tokio::task::spawn_blocking(move || detector.detect(&bytes, width, height))
            .await
            .ok()?;

        let mut scene = PhysicalScene::new(Rect::new(0, 0, width, height), nodes);
        scene.clip_to_viewport();
        scene.mark_occluded();
        scene.prune_occluded();
        scene.group_spatially();
        Some(scene)
    }
}

/// Decodes JPEG, PNG, or raw RGB/RGBA bytes into an [`RgbImage`].
fn decode_to_rgb(bytes: &[u8], width: u32, height: u32) -> Option<RgbImage> {
    if bytes.is_empty() {
        return None;
    }

    if bytes.starts_with(&[0xFF, 0xD8]) {
        return decode_jpeg_to_rgb(bytes);
    }

    if bytes.starts_with(PNG_SIGNATURE) {
        // Keep decoder allocations bounded by the same pixel budget enforced
        // for raw frames. The PNG header can advertise dimensions that differ
        // from the caller-provided viewport, so checking `width`/`height`
        // above alone is insufficient.
        let mut reader =
            image::ImageReader::with_format(Cursor::new(bytes), image::ImageFormat::Png);
        let mut limits = image::Limits::default();
        limits.max_alloc = Some((MAX_VISION_PIXELS * 3) as u64);
        reader.limits(limits);
        let dyn_img = reader.decode().ok()?;
        return Some(dyn_img.to_rgb8());
    }

    if width == 0 || height == 0 {
        return None;
    }

    let pixel_count = (width as usize).checked_mul(height as usize)?;
    if bytes.len() == pixel_count.checked_mul(3)? {
        return RgbImage::from_raw(width, height, bytes.to_vec());
    }
    if bytes.len() == pixel_count.checked_mul(4)? {
        let mut rgb = Vec::with_capacity(pixel_count.checked_mul(3)?);
        for idx in 0..(bytes.len() / 4) {
            let rgba = &bytes[idx * 4..(idx + 1) * 4];
            rgb.extend_from_slice(&rgba[..3]);
        }
        return RgbImage::from_raw(width, height, rgb);
    }

    None
}

fn decode_jpeg_to_rgb(bytes: &[u8]) -> Option<RgbImage> {
    let mut decoder = jpeg_decoder::Decoder::new(Cursor::new(bytes));
    decoder.read_info().ok()?;
    let info = decoder.info()?;
    let pixel_count = (info.width as usize).checked_mul(info.height as usize)?;
    if pixel_count > MAX_VISION_PIXELS {
        return None;
    }
    let pixels = decoder.decode().ok()?;
    let w = info.width as u32;
    let h = info.height as u32;

    match info.pixel_format {
        jpeg_decoder::PixelFormat::RGB24 => RgbImage::from_raw(w, h, pixels),
        jpeg_decoder::PixelFormat::L8 => {
            let mut rgb = Vec::with_capacity(pixels.len() * 3);
            for &l in &pixels {
                rgb.extend_from_slice(&[l, l, l]);
            }
            RgbImage::from_raw(w, h, rgb)
        }
        jpeg_decoder::PixelFormat::L16 => {
            let mut rgb = Vec::with_capacity((pixels.len() / 2) * 3);
            for idx in 0..(pixels.len() / 2) {
                let l = pixels[idx * 2];
                rgb.extend_from_slice(&[l, l, l]);
            }
            RgbImage::from_raw(w, h, rgb)
        }
        jpeg_decoder::PixelFormat::CMYK32 => {
            let mut rgb = Vec::with_capacity((pixels.len() / 4) * 3);
            for idx in 0..(pixels.len() / 4) {
                let cmyk = &pixels[idx * 4..(idx + 1) * 4];
                let c = cmyk[0] as u16;
                let m = cmyk[1] as u16;
                let y = cmyk[2] as u16;
                let k = cmyk[3] as u16;
                let r = (255 - ((c * (255 - k)) / 255 + k).min(255)) as u8;
                let g = (255 - ((m * (255 - k)) / 255 + k).min(255)) as u8;
                let b = (255 - ((y * (255 - k)) / 255 + k).min(255)) as u8;
                rgb.extend_from_slice(&[r, g, b]);
            }
            RgbImage::from_raw(w, h, rgb)
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct CandidateBox {
    rect: Rect,
    confidence: f32,
}

fn detect_boxes_in_rgb(img: &RgbImage, config: &HeuristicUiDetectorConfig) -> Vec<PhysicalNode> {
    let w = img.width() as usize;
    let h = img.height() as usize;
    if w < 2 || h < 2 {
        return Vec::new();
    }
    if w.checked_mul(h)
        .is_none_or(|pixels| pixels > MAX_VISION_PIXELS)
        || config.max_nodes == 0
    {
        return Vec::new();
    }

    let raw = img.as_raw();
    let total = w * h;
    let mut edge_strength = vec![0u8; total];
    let threshold = config.edge_threshold;

    for y in 0..h {
        let row_off = y * w;
        for x in 0..w {
            let idx = (row_off + x) * 3;
            let p = [raw[idx], raw[idx + 1], raw[idx + 2]];
            let mut max_diff = 0u8;
            if x + 1 < w {
                let r = idx + 3;
                max_diff = max_diff.max(max_channel_diff(p, [raw[r], raw[r + 1], raw[r + 2]]));
            }
            if y + 1 < h {
                let d = idx + w * 3;
                max_diff = max_diff.max(max_channel_diff(p, [raw[d], raw[d + 1], raw[d + 2]]));
            }
            if max_diff >= threshold {
                edge_strength[row_off + x] = max_diff;
            }
        }
    }

    let mut visited = vec![false; total];
    let mut stack = Vec::new();
    let mut candidates = Vec::new();
    let viewport_area = (w * h) as f32;

    'scan: for start_y in 0..h {
        for start_x in 0..w {
            let start = start_y * w + start_x;
            if edge_strength[start] == 0 || visited[start] {
                continue;
            }

            visited[start] = true;
            stack.push(start);

            let mut min_x = start_x;
            let mut max_x = start_x;
            let mut min_y = start_y;
            let mut max_y = start_y;
            let mut count = 0usize;
            let mut strength_sum = 0u64;

            while let Some(cur) = stack.pop() {
                let cx = cur % w;
                let cy = cur / w;
                min_x = min_x.min(cx);
                max_x = max_x.max(cx);
                min_y = min_y.min(cy);
                max_y = max_y.max(cy);
                count += 1;
                strength_sum += edge_strength[cur] as u64;

                let y0 = cy.saturating_sub(1);
                let y1 = (cy + 1).min(h - 1);
                let x0 = cx.saturating_sub(1);
                let x1 = (cx + 1).min(w - 1);

                for ny in y0..=y1 {
                    let row = ny * w;
                    for nx in x0..=x1 {
                        let nidx = row + nx;
                        if !visited[nidx] && edge_strength[nidx] > 0 {
                            visited[nidx] = true;
                            stack.push(nidx);
                        }
                    }
                }
            }

            let bw = (max_x - min_x + 1) as u32;
            let bh = (max_y - min_y + 1) as u32;
            if bw < config.min_width || bh < config.min_height {
                continue;
            }

            let rect = Rect::new(min_x as i32, min_y as i32, bw, bh);
            if (rect.area() as f32) / viewport_area > config.max_area_ratio {
                continue;
            }

            // Require enough edge pixels to resemble a box boundary rather than
            // a sparse diagonal streak.
            let half_perim = (bw + bh) as usize;
            if count < half_perim / 2 {
                continue;
            }

            let perimeter = (2 * (bw + bh)) as f32;
            let coverage = (count as f32 / perimeter).min(1.0);
            let mean_strength = (strength_sum as f32 / count as f32) / 255.0;
            let confidence = (0.45 * coverage + 0.55 * mean_strength).clamp(0.1, 0.99);

            candidates.push(CandidateBox { rect, confidence });
            if candidates.len() >= MAX_VISION_CANDIDATES {
                break 'scan;
            }
        }
    }

    // Deduplicate near-identical boxes (e.g. inner/outer double borders),
    // keeping larger/higher-confidence boxes first.
    candidates.sort_by(|a, b| {
        b.rect
            .area()
            .cmp(&a.rect.area())
            .then_with(|| b.confidence.total_cmp(&a.confidence))
    });

    let mut kept: Vec<CandidateBox> = Vec::new();
    for cand in candidates {
        if kept
            .iter()
            .any(|existing| existing.rect.iou(&cand.rect) > config.nms_iou_threshold)
        {
            continue;
        }
        kept.push(cand);
        if kept.len()
            >= config
                .max_nodes
                .min(ozma_display_ir::scene::MAX_SCENE_NODES)
        {
            break;
        }
    }

    // Assign nesting z_order and semantic roles from geometry + containment.
    kept.iter()
        .enumerate()
        .map(|(idx, cand)| {
            let z_order = kept
                .iter()
                .enumerate()
                .filter(|(other_idx, other)| {
                    *other_idx != idx && other.rect.contains_rect(&cand.rect)
                })
                .count() as i32;

            let child_count = kept
                .iter()
                .enumerate()
                .filter(|(other_idx, other)| {
                    *other_idx != idx && cand.rect.contains_rect(&other.rect)
                })
                .count();

            let (role, interactive) = classify_box(cand.rect, child_count);
            PhysicalNode::leaf(format!("vision-{idx}"), cand.rect, role, NodeSource::Vision)
                .with_z_order(z_order)
                .with_interactive(interactive)
                .with_confidence(cand.confidence)
        })
        .collect()
}

#[inline]
fn max_channel_diff(a: [u8; 3], b: [u8; 3]) -> u8 {
    a[0].abs_diff(b[0])
        .max(a[1].abs_diff(b[1]))
        .max(a[2].abs_diff(b[2]))
}

fn classify_box(rect: Rect, child_count: usize) -> (NodeRole, bool) {
    let w = rect.width;
    let h = rect.height;

    if child_count >= 2 || (w >= 160 && h >= 120 && child_count >= 1) {
        return (NodeRole::Dialog, false);
    }
    if (24..=360).contains(&w) && (16..=80).contains(&h) && w >= h {
        return (NodeRole::Button, true);
    }
    if w >= 160 && h >= 120 {
        return (NodeRole::Container, false);
    }
    if h < 24 && w > h.saturating_mul(3) {
        return (NodeRole::Text, false);
    }
    (NodeRole::Container, false)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use image::{ImageFormat, Rgb, RgbImage};

    fn fill_rect(img: &mut RgbImage, rect: Rect, color: Rgb<u8>) {
        let x0 = rect.x.max(0) as u32;
        let y0 = rect.y.max(0) as u32;
        let x1 = (rect.right().max(0) as u32).min(img.width());
        let y1 = (rect.bottom().max(0) as u32).min(img.height());
        for y in y0..y1 {
            for x in x0..x1 {
                img.put_pixel(x, y, color);
            }
        }
    }

    fn synthetic_dialog_scene() -> (RgbImage, Rect, Rect, Rect) {
        let mut img = RgbImage::from_pixel(640, 480, Rgb([28, 32, 38]));
        let dialog = Rect::new(100, 80, 440, 280);
        let ok_btn = Rect::new(140, 280, 120, 40);
        let cancel_btn = Rect::new(340, 280, 140, 40);

        fill_rect(&mut img, dialog, Rgb([235, 238, 242]));
        fill_rect(&mut img, ok_btn, Rgb([45, 115, 225]));
        fill_rect(&mut img, cancel_btn, Rgb([205, 65, 65]));

        (img, dialog, ok_btn, cancel_btn)
    }

    fn assert_matches_rect(nodes: &[PhysicalNode], expected: Rect, expected_role: NodeRole) {
        let found = nodes
            .iter()
            .find(|n| n.bounds.iou(&expected) > 0.85)
            .unwrap_or_else(|| {
                panic!(
                    "expected node near {:?} ({:?}), got: {:?}",
                    expected, expected_role, nodes
                )
            });
        assert_eq!(found.source, NodeSource::Vision);
        assert_eq!(found.role, expected_role);
        assert!(found.confidence > 0.3 && found.confidence <= 1.0);
    }

    #[test]
    fn heuristic_detector_finds_dialog_and_buttons_in_raw_rgb() {
        let (img, dialog, ok_btn, cancel_btn) = synthetic_dialog_scene();
        let detector = HeuristicUiDetector::new();
        let nodes = detector.detect(img.as_raw(), img.width(), img.height());

        assert_eq!(nodes.len(), 3, "expected 3 UI boxes, got {nodes:?}");
        assert_matches_rect(&nodes, dialog, NodeRole::Dialog);
        assert_matches_rect(&nodes, ok_btn, NodeRole::Button);
        assert_matches_rect(&nodes, cancel_btn, NodeRole::Button);
    }

    #[test]
    fn rgba_input_is_converted_to_rgb() {
        let rgba = [10, 20, 30, 255, 40, 50, 60, 128];
        let image = decode_to_rgb(&rgba, 2, 1).expect("valid RGBA input");
        assert_eq!(image.as_raw(), &[10, 20, 30, 40, 50, 60]);
    }

    #[test]
    fn heuristic_detector_decodes_png_and_jpeg() {
        let (img, dialog, ok_btn, cancel_btn) = synthetic_dialog_scene();
        let detector = HeuristicUiDetector::new();

        // Encode to PNG
        let mut png_bytes = Vec::new();
        img.write_to(&mut Cursor::new(&mut png_bytes), ImageFormat::Png)
            .expect("PNG encode");
        let png_nodes = detector.detect(&png_bytes, img.width(), img.height());
        assert_matches_rect(&png_nodes, dialog, NodeRole::Dialog);
        assert_matches_rect(&png_nodes, ok_btn, NodeRole::Button);
        assert_matches_rect(&png_nodes, cancel_btn, NodeRole::Button);

        // Encode to JPEG
        let mut jpeg_bytes = Vec::new();
        let encoder = jpeg_encoder::Encoder::new(&mut jpeg_bytes, 90);
        encoder
            .encode(
                img.as_raw(),
                img.width() as u16,
                img.height() as u16,
                jpeg_encoder::ColorType::Rgb,
            )
            .expect("JPEG encode");
        let jpeg_nodes = detector.detect(&jpeg_bytes, img.width(), img.height());
        assert_matches_rect(&jpeg_nodes, dialog, NodeRole::Dialog);
        assert_matches_rect(&jpeg_nodes, ok_btn, NodeRole::Button);
        assert_matches_rect(&jpeg_nodes, cancel_btn, NodeRole::Button);
    }

    #[test]
    fn heuristic_detector_rejects_png_over_pixel_budget() {
        let img = RgbImage::from_pixel(2, 2, Rgb([12, 34, 56]));
        let mut png_bytes = Vec::new();
        img.write_to(&mut Cursor::new(&mut png_bytes), ImageFormat::Png)
            .expect("PNG encode");
        // Rewrite the IHDR dimensions while leaving the compressed payload
        // untouched. The decoder must enforce its allocation limit before it
        // attempts to materialize the advertised 25M-pixel image.
        png_bytes[16..20].copy_from_slice(&5000u32.to_be_bytes());
        png_bytes[20..24].copy_from_slice(&5000u32.to_be_bytes());
        let detector = HeuristicUiDetector::new();
        assert!(detector.detect(&png_bytes, 2, 2).is_empty());
    }

    #[test]
    fn heuristic_detector_rejects_jpeg_over_pixel_budget_before_decode() {
        let img = RgbImage::from_pixel(2, 2, Rgb([12, 34, 56]));
        let mut jpeg_bytes = Vec::new();
        jpeg_encoder::Encoder::new(&mut jpeg_bytes, 90)
            .encode(
                img.as_raw(),
                img.width() as u16,
                img.height() as u16,
                jpeg_encoder::ColorType::Rgb,
            )
            .expect("JPEG encode");

        // Rewrite the first baseline/progressive SOF dimensions while leaving
        // the compressed payload untouched. The decoder must reject the
        // advertised 25M-pixel image before allocating its pixel buffer.
        let sof = jpeg_bytes
            .windows(2)
            .position(|marker| {
                marker[0] == 0xff
                    && matches!(marker[1], 0xc0..=0xc3 | 0xc5..=0xc7 | 0xc9..=0xcb | 0xcd..=0xcf)
            })
            .expect("JPEG SOF marker")
            + 2;
        jpeg_bytes[sof + 3..sof + 5].copy_from_slice(&5000u16.to_be_bytes());
        jpeg_bytes[sof + 5..sof + 7].copy_from_slice(&5000u16.to_be_bytes());

        let detector = HeuristicUiDetector::new();
        assert!(detector.detect(&jpeg_bytes, 2, 2).is_empty());
    }

    struct MockFrameSource {
        bytes: Vec<u8>,
        width: u32,
        height: u32,
    }

    #[async_trait]
    impl FrameSource for MockFrameSource {
        async fn capture_frame(&self) -> Option<(Vec<u8>, u32, u32)> {
            Some((self.bytes.clone(), self.width, self.height))
        }
    }

    #[tokio::test]
    async fn vision_scene_provider_clips_and_groups_spatially() {
        let (img, dialog, ok_btn, cancel_btn) = synthetic_dialog_scene();
        let source = Arc::new(MockFrameSource {
            bytes: img.as_raw().clone(),
            width: img.width(),
            height: img.height(),
        });
        let provider =
            VisionSceneProvider::with_frame_source(source, Arc::new(HeuristicUiDetector::new()));

        let scene = provider
            .capture_scene(None)
            .await
            .expect("scene should be produced");

        assert_eq!(scene.viewport, Rect::new(0, 0, 640, 480));
        // Dialog stays top-level (opaque surface); the two buttons on the same
        // horizontal band are grouped into a Row container.
        assert!(
            scene.nodes.iter().any(|n| n.bounds.iou(&dialog) > 0.85),
            "dialog node missing from scene: {:?}",
            scene.nodes
        );
        let row = scene
            .nodes
            .iter()
            .find(|n| n.role == NodeRole::Row)
            .expect("buttons should be grouped into a Row");
        assert_eq!(row.children.len(), 2);
        assert!(row.children[0].bounds.iou(&ok_btn) > 0.85);
        assert!(row.children[1].bounds.iou(&cancel_btn) > 0.85);
    }
}
