// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Physical Scene IR — a structural view of the actual rendered screen/page.
//!
//! Bridges the gap between raw DOM/accessibility trees and raw pixel frames:
//! nodes carry physical screen-space [`Rect`]s, paint/stacking `z_order`,
//! semantic roles, and provenance ([`NodeSource`]). Passes clip to the
//! viewport, cull occluded elements, and group flat detections (such as OCR
//! word boxes) into spatial rows and columns.

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

/// Schema identifier for serialized [`PhysicalScene`] documents.
pub const SCENE_IR_SCHEMA: &str = "org.ozma.physical-scene/1";
/// Hard maximum number of physical nodes retained in a scene snapshot.
pub const MAX_SCENE_NODES: usize = 2048;
/// Hard maximum wireframe width, including query-driven projections.
pub const MAX_WIREFRAME_COLS: usize = 240;
/// Hard maximum wireframe height, including query-driven projections.
pub const MAX_WIREFRAME_ROWS: usize = 100;

/// Axis-aligned rectangle in physical screen/viewport pixels.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
}

impl Rect {
    /// Creates a new rectangle.
    pub const fn new(x: i32, y: i32, width: u32, height: u32) -> Self {
        Self {
            x,
            y,
            width,
            height,
        }
    }

    /// Returns `true` when either dimension is zero.
    pub const fn is_empty(&self) -> bool {
        self.width == 0 || self.height == 0
    }

    /// Right edge (`x + width`), saturating on overflow.
    pub const fn right(&self) -> i32 {
        self.x.saturating_add_unsigned(self.width)
    }

    /// Bottom edge (`y + height`), saturating on overflow.
    pub const fn bottom(&self) -> i32 {
        self.y.saturating_add_unsigned(self.height)
    }

    /// Geometric midpoint `(cx, cy)` for safe click targeting.
    pub const fn center(&self) -> (i32, i32) {
        (
            self.x.saturating_add_unsigned(self.width / 2),
            self.y.saturating_add_unsigned(self.height / 2),
        )
    }

    /// Pixel area as `u64`.
    pub const fn area(&self) -> u64 {
        (self.width as u64) * (self.height as u64)
    }

    /// Returns the intersection of two rectangles, or `None` if disjoint.
    pub fn intersect(&self, other: &Rect) -> Option<Rect> {
        let x1 = self.x.max(other.x);
        let y1 = self.y.max(other.y);
        let x2 = self.right().min(other.right());
        let y2 = self.bottom().min(other.bottom());
        if x2 <= x1 || y2 <= y1 {
            return None;
        }
        Some(Rect::new(x1, y1, (x2 - x1) as u32, (y2 - y1) as u32))
    }

    /// Returns the smallest bounding box enclosing both rectangles.
    pub fn union(&self, other: &Rect) -> Rect {
        if self.is_empty() {
            return *other;
        }
        if other.is_empty() {
            return *self;
        }
        let x1 = self.x.min(other.x);
        let y1 = self.y.min(other.y);
        let x2 = self.right().max(other.right());
        let y2 = self.bottom().max(other.bottom());
        Rect::new(x1, y1, (x2 - x1) as u32, (y2 - y1) as u32)
    }

    /// Returns `true` if `other` is completely contained within `self`.
    pub const fn contains_rect(&self, other: &Rect) -> bool {
        !self.is_empty()
            && !other.is_empty()
            && other.x >= self.x
            && other.y >= self.y
            && other.right() <= self.right()
            && other.bottom() <= self.bottom()
    }

    /// Intersection-over-Union in `[0.0, 1.0]`.
    pub fn iou(&self, other: &Rect) -> f32 {
        let Some(inter) = self.intersect(other) else {
            return 0.0;
        };
        let inter_area = inter.area() as f64;
        let union_area = (self.area() + other.area() - inter.area()) as f64;
        if union_area <= 0.0 {
            0.0
        } else {
            (inter_area / union_area) as f32
        }
    }
}

/// Origin of a [`PhysicalNode`] observation.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NodeSource {
    /// OS accessibility tree (AT-SPI2, UIA, NSAccessibility).
    Accessibility,
    /// Browser `DOMSnapshot` + `AXTree` over CDP.
    DomSnapshot,
    /// Live browser scene commit from `ozma-protocol::scene`.
    BrowserScene,
    /// OCR text-box detection over a captured frame.
    Ocr,
    /// Visual UI/layout detector (e.g. ONNX/OmniParser) over a captured frame.
    Vision,
    /// Synthetic spatial container created by grouping child nodes.
    Composite,
}

/// Semantic role of a node in physical screen space.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NodeRole {
    Window,
    Dialog,
    Toolbar,
    Menu,
    Row,
    Column,
    Card,
    Table,
    Button,
    Input,
    Link,
    Text,
    Image,
    Media,
    Container,
    Unknown,
}

impl NodeRole {
    /// Whether this role typically acts as an opaque surface that occludes
    /// lower `z_order` nodes behind it.
    pub const fn is_opaque_surface(self) -> bool {
        matches!(self, Self::Window | Self::Dialog | Self::Menu | Self::Card)
    }

    /// Short tag used in compact wireframe projections.
    pub const fn short_tag(self) -> &'static str {
        match self {
            Self::Window => "win",
            Self::Dialog => "dlg",
            Self::Toolbar => "bar",
            Self::Menu => "menu",
            Self::Row => "row",
            Self::Column => "col",
            Self::Card => "card",
            Self::Table => "tbl",
            Self::Button => "btn",
            Self::Input => "inp",
            Self::Link => "lnk",
            Self::Text => "txt",
            Self::Image => "img",
            Self::Media => "vid",
            Self::Container => "box",
            Self::Unknown => "elm",
        }
    }
}

/// Coarse content classification for remote-display encoding/diffing hints.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RegionKind {
    Text,
    Ui,
    Media,
}

/// Region hint emitted for `ozma-display` / `ozma-encode`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RegionHint {
    pub bounds: Rect,
    pub kind: RegionKind,
    pub z_order: i32,
}

/// A single node in the physical scene tree.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PhysicalNode {
    pub id: String,
    pub bounds: Rect,
    #[serde(default)]
    pub z_order: i32,
    pub role: NodeRole,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value: Option<String>,
    #[serde(default)]
    pub interactive: bool,
    #[serde(default)]
    pub focused: bool,
    #[serde(default)]
    pub occluded: bool,
    pub source: NodeSource,
    #[serde(default = "default_confidence")]
    pub confidence: f32,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub children: Vec<PhysicalNode>,
}

const fn default_confidence() -> f32 {
    1.0
}

impl PhysicalNode {
    /// Creates a leaf node with default flags (`interactive = false`, `confidence = 1.0`).
    pub fn leaf(id: impl Into<String>, bounds: Rect, role: NodeRole, source: NodeSource) -> Self {
        Self {
            id: id.into(),
            bounds,
            z_order: 0,
            role,
            label: None,
            value: None,
            interactive: false,
            focused: false,
            occluded: false,
            source,
            confidence: 1.0,
            children: Vec::new(),
        }
    }

    /// Builder helper to attach a human-readable label.
    pub fn with_label(mut self, label: impl Into<String>) -> Self {
        self.label = Some(label.into());
        self
    }

    /// Builder helper to set `z_order`.
    pub fn with_z_order(mut self, z_order: i32) -> Self {
        self.z_order = z_order;
        self
    }

    /// Builder helper to mark the node interactive.
    pub fn with_interactive(mut self, interactive: bool) -> Self {
        self.interactive = interactive;
        self
    }

    /// Builder helper to set confidence in `[0.0, 1.0]`.
    pub fn with_confidence(mut self, confidence: f32) -> Self {
        self.confidence = confidence;
        self
    }
}

/// Physical scene snapshot for one viewport/display.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PhysicalScene {
    pub viewport: Rect,
    pub nodes: Vec<PhysicalNode>,
}

impl PhysicalScene {
    /// Creates a new scene for `viewport`.
    pub fn new(viewport: Rect, nodes: Vec<PhysicalNode>) -> Self {
        Self { viewport, nodes }
    }

    /// Counts this scene's nodes, including nested children.
    pub fn node_count(&self) -> usize {
        fn count(nodes: &[PhysicalNode]) -> usize {
            nodes.iter().fold(0usize, |total, node| {
                total
                    .saturating_add(1)
                    .saturating_add(count(&node.children))
            })
        }
        count(&self.nodes)
    }

    /// Retains at most `max_nodes` in preorder, including nested children.
    pub fn truncate_to_node_limit(&mut self, max_nodes: usize) {
        fn truncate(nodes: &mut Vec<PhysicalNode>, remaining: &mut usize) {
            let mut kept = Vec::with_capacity(nodes.len().min(*remaining));
            for mut node in std::mem::take(nodes) {
                if *remaining == 0 {
                    break;
                }
                *remaining -= 1;
                truncate(&mut node.children, remaining);
                kept.push(node);
            }
            *nodes = kept;
        }
        let mut remaining = max_nodes;
        truncate(&mut self.nodes, &mut remaining);
    }

    /// Clips all nodes recursively to `self.viewport`, dropping empty rects.
    pub fn clip_to_viewport(&mut self) {
        let viewport = self.viewport;
        self.nodes = std::mem::take(&mut self.nodes)
            .into_iter()
            .filter_map(|node| clip_node(node, &viewport))
            .collect();
    }

    /// Marks nodes covered by higher-`z_order` opaque surfaces as `occluded = true`.
    ///
    /// A node is considered occluded when an opaque surface (`Window`, `Dialog`,
    /// `Menu`, `Card`) with strictly higher `z_order` covers at least 95% of
    /// its area.
    pub fn mark_occluded(&mut self) {
        let mut surfaces: Vec<(i32, Rect)> = Vec::new();
        collect_opaque_surfaces(&self.nodes, &mut surfaces);
        surfaces.sort_by_key(|b| std::cmp::Reverse(b.0));
        for node in &mut self.nodes {
            mark_node_occluded(node, &surfaces);
        }
    }

    /// Removes any nodes marked `occluded = true` from the tree.
    pub fn prune_occluded(&mut self) {
        self.nodes.retain(|n| !n.occluded);
        for node in &mut self.nodes {
            prune_children(node);
        }
    }

    /// Groups flat leaf nodes into spatial [`NodeRole::Row`] containers based
    /// on vertical band overlap, sorting rows top-to-bottom and items left-to-right.
    ///
    /// Existing container nodes (those that already have children) are preserved
    /// and sorted in visual reading order.
    pub fn group_spatially(&mut self) {
        let mut containers = Vec::new();
        let mut leaves = Vec::new();
        for mut node in std::mem::take(&mut self.nodes) {
            if node.children.is_empty() && !node.role.is_opaque_surface() {
                leaves.push(node);
            } else {
                sort_reading_order(&mut node.children);
                containers.push(node);
            }
        }

        let mut grouped = group_leaves_into_rows(leaves);
        containers.append(&mut grouped);
        sort_reading_order(&mut containers);
        self.nodes = containers;
    }

    /// Renders a compact `cols x rows` ASCII wireframe of visible, non-occluded
    /// nodes for token-efficient LLM perception.
    pub fn to_wireframe(&self, cols: usize, rows: usize) -> String {
        let cols = cols.clamp(16, MAX_WIREFRAME_COLS);
        let rows = rows.clamp(6, MAX_WIREFRAME_ROWS);
        if self.viewport.is_empty() {
            return String::new();
        }

        let mut grid = vec![vec![' '; cols]; rows];
        let mut flat = Vec::new();
        collect_visible_leaves(&self.nodes, &mut flat);

        for node in flat {
            draw_node_on_grid(&mut grid, &self.viewport, node, cols, rows);
        }

        grid.into_iter()
            .map(|row| row.into_iter().collect::<String>().trim_end().to_owned())
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// Projects the scene into the `/ui/hints` JSON shape expected by
    /// `ozma-node` controller compatibility (`http_baseline.json`).
    pub fn to_ui_hints(&self, level: u8) -> Value {
        let mut windows = Vec::new();
        let mut focused_window: Option<Value> = None;
        let mut controls = Vec::new();
        let mut focused_control: Option<Value> = None;

        collect_ui_hints(
            &self.nodes,
            level,
            &mut windows,
            &mut focused_window,
            &mut controls,
            &mut focused_control,
        );

        let available = !windows.is_empty() || !controls.is_empty();
        json!({
            "ok": true,
            "available": available,
            "level": level,
            "windows": windows,
            "focused_window": focused_window,
            "controls": controls,
            "focused_control": focused_control,
            "hint": if available {
                "Physical scene IR active."
            } else {
                "No visible UI elements in physical scene."
            },
        })
    }

    /// Emits flat [`RegionHint`]s for `ozma-display` / `ozma-encode`.
    pub fn to_region_hints(&self) -> Vec<RegionHint> {
        let mut out = Vec::new();
        collect_region_hints(&self.nodes, &mut out);
        out
    }

    /// Merges non-overlapping nodes from `secondary` (e.g. OCR/Vision) into
    /// `self` (e.g. Accessibility/`DOMSnapshot`), skipping any secondary node
    /// whose `iou` with an existing non-occluded node is `>= iou_threshold`.
    pub fn fuse_from(&mut self, secondary: &PhysicalScene, iou_threshold: f32) {
        let mut existing = Vec::new();
        collect_visible_leaves(&self.nodes, &mut existing);
        let existing_rects: Vec<Rect> = existing.into_iter().map(|n| n.bounds).collect();

        let mut secondary_leaves = Vec::new();
        collect_visible_leaves(&secondary.nodes, &mut secondary_leaves);

        for node in secondary_leaves {
            let overlaps = existing_rects
                .iter()
                .any(|r| r.iou(&node.bounds) >= iou_threshold);
            if !overlaps {
                self.nodes.push(node.clone());
            }
        }
    }

    /// Parses a Chrome DevTools Protocol `DOMSnapshot.captureSnapshot` JSON
    /// payload into a clipped, occlusion-culled [`PhysicalScene`].
    ///
    /// Uses `layout.bounds` and `layout.paintOrders` from the browser's actual
    /// post-layout render tree rather than raw DOM nesting.
    pub fn from_cdp_dom_snapshot(snapshot: &Value, viewport: Rect) -> Option<Self> {
        let strings: Vec<&str> = snapshot
            .get("strings")?
            .as_array()?
            .iter()
            .map(|v| v.as_str().unwrap_or(""))
            .collect();
        let doc = snapshot.get("documents")?.as_array()?.first()?;
        let nodes_obj = doc.get("nodes")?;
        let layout_obj = doc.get("layout")?;

        let node_names = nodes_obj.get("nodeName")?.as_array()?;
        let node_attrs = nodes_obj.get("attributes").and_then(|v| v.as_array());
        let layout_node_indices = layout_obj.get("nodeIndex")?.as_array()?;
        let layout_bounds = layout_obj.get("bounds")?.as_array()?;
        let layout_paint_orders = layout_obj.get("paintOrders").and_then(|v| v.as_array());
        let layout_texts = layout_obj.get("text").and_then(|v| v.as_array());

        let str_at = |idx: usize| -> &str { strings.get(idx).copied().unwrap_or("") };

        let mut physical_nodes = Vec::new();
        for (layout_idx, node_idx_val) in layout_node_indices.iter().enumerate() {
            if physical_nodes.len() >= MAX_SCENE_NODES {
                break;
            }
            let Some(node_idx) = node_idx_val.as_u64().map(|v| v as usize) else {
                continue;
            };
            let Some(rect_arr) = layout_bounds.get(layout_idx).and_then(|v| v.as_array()) else {
                continue;
            };
            if rect_arr.len() < 4 {
                continue;
            }
            let x = rect_arr[0].as_f64().unwrap_or(0.0).round() as i32;
            let y = rect_arr[1].as_f64().unwrap_or(0.0).round() as i32;
            let w = rect_arr[2].as_f64().unwrap_or(0.0).max(0.0).round() as u32;
            let h = rect_arr[3].as_f64().unwrap_or(0.0).max(0.0).round() as u32;
            let bounds = Rect::new(x, y, w, h);
            if bounds.is_empty() {
                continue;
            }

            let tag = node_names
                .get(node_idx)
                .and_then(|v| v.as_u64())
                .map(|i| str_at(i as usize))
                .unwrap_or("");

            let mut aria_role: Option<&str> = None;
            let mut attr_label: Option<String> = None;
            if let Some(attrs) = node_attrs
                .and_then(|a| a.get(node_idx))
                .and_then(|v| v.as_array())
            {
                for idx in 0..(attrs.len() / 2) {
                    let k = attrs[idx * 2]
                        .as_u64()
                        .map(|i| str_at(i as usize))
                        .unwrap_or("");
                    let v = attrs[idx * 2 + 1]
                        .as_u64()
                        .map(|i| str_at(i as usize))
                        .unwrap_or("");
                    if k.eq_ignore_ascii_case("role") && !v.is_empty() {
                        aria_role = Some(v);
                    } else if matches!(
                        k.to_ascii_lowercase().as_str(),
                        "aria-label" | "placeholder" | "title" | "alt"
                    ) && !v.is_empty()
                        && attr_label.is_none()
                    {
                        attr_label = Some(v.to_owned());
                    }
                }
            }

            let layout_text = layout_texts
                .and_then(|t| t.get(layout_idx))
                .and_then(|v| v.as_i64())
                .filter(|&i| i >= 0)
                .map(|i| str_at(i as usize).trim())
                .filter(|s| !s.is_empty())
                .map(str::to_owned);

            let label = attr_label.or(layout_text);
            let (role, interactive) = classify_dom_node(tag, aria_role);

            // Skip anonymous non-interactive containers without a label.
            if matches!(role, NodeRole::Container | NodeRole::Unknown)
                && !interactive
                && label.is_none()
            {
                continue;
            }

            let z_order = layout_paint_orders
                .and_then(|p| p.get(layout_idx))
                .and_then(|v| v.as_i64())
                .map(|v| v as i32)
                .unwrap_or(layout_idx as i32);

            let mut node = PhysicalNode::leaf(
                format!("dom-{node_idx}"),
                bounds,
                role,
                NodeSource::DomSnapshot,
            )
            .with_z_order(z_order)
            .with_interactive(interactive);
            if let Some(lbl) = label {
                node = node.with_label(lbl);
            }
            physical_nodes.push(node);
        }

        let mut scene = Self::new(viewport, physical_nodes);
        scene.clip_to_viewport();
        scene.mark_occluded();
        scene.prune_occluded();
        Some(scene)
    }
}

fn classify_dom_node(tag: &str, aria_role: Option<&str>) -> (NodeRole, bool) {
    if let Some(r) = aria_role {
        match r.to_ascii_lowercase().as_str() {
            "button" => return (NodeRole::Button, true),
            "link" => return (NodeRole::Link, true),
            "textbox" | "searchbox" | "combobox" => return (NodeRole::Input, true),
            "menuitem" | "tab" | "checkbox" | "radio" | "switch" => {
                return (NodeRole::Button, true)
            }
            "dialog" | "alertdialog" => return (NodeRole::Dialog, false),
            "menu" | "menubar" => return (NodeRole::Menu, false),
            "toolbar" => return (NodeRole::Toolbar, false),
            "table" | "grid" => return (NodeRole::Table, false),
            "img" => return (NodeRole::Image, false),
            _ => {}
        }
    }
    match tag.to_ascii_uppercase().as_str() {
        "BUTTON" => (NodeRole::Button, true),
        "A" => (NodeRole::Link, true),
        "INPUT" | "TEXTAREA" | "SELECT" => (NodeRole::Input, true),
        "IMG" | "SVG" => (NodeRole::Image, false),
        "VIDEO" | "CANVAS" => (NodeRole::Media, false),
        "DIALOG" => (NodeRole::Dialog, false),
        "NAV" => (NodeRole::Toolbar, false),
        "TABLE" => (NodeRole::Table, false),
        "#TEXT" | "P" | "SPAN" | "H1" | "H2" | "H3" | "H4" | "LABEL" => (NodeRole::Text, false),
        _ => (NodeRole::Container, false),
    }
}

fn clip_node(mut node: PhysicalNode, clip: &Rect) -> Option<PhysicalNode> {
    let clipped = node.bounds.intersect(clip)?;
    node.bounds = clipped;
    if !node.children.is_empty() {
        node.children = std::mem::take(&mut node.children)
            .into_iter()
            .filter_map(|child| clip_node(child, &clipped))
            .collect();
    }
    Some(node)
}

fn collect_opaque_surfaces(nodes: &[PhysicalNode], out: &mut Vec<(i32, Rect)>) {
    for node in nodes {
        if node.role.is_opaque_surface() && !node.bounds.is_empty() {
            out.push((node.z_order, node.bounds));
        }
        collect_opaque_surfaces(&node.children, out);
    }
}

fn mark_node_occluded(node: &mut PhysicalNode, surfaces: &[(i32, Rect)]) {
    let area = node.bounds.area();
    if area > 0 {
        for (surf_z, surf_rect) in surfaces {
            if *surf_z <= node.z_order {
                break;
            }
            if let Some(inter) = node.bounds.intersect(surf_rect) {
                if inter.area() * 100 >= area * 95 {
                    node.occluded = true;
                    break;
                }
            }
        }
    }
    for child in &mut node.children {
        if node.occluded {
            child.occluded = true;
        }
        mark_node_occluded(child, surfaces);
    }
}

fn prune_children(node: &mut PhysicalNode) {
    node.children.retain(|c| !c.occluded);
    for child in &mut node.children {
        prune_children(child);
    }
}

fn sort_reading_order(nodes: &mut [PhysicalNode]) {
    nodes.sort_by(|a, b| {
        a.bounds
            .y
            .cmp(&b.bounds.y)
            .then(a.bounds.x.cmp(&b.bounds.x))
    });
}

fn group_leaves_into_rows(mut leaves: Vec<PhysicalNode>) -> Vec<PhysicalNode> {
    if leaves.is_empty() {
        return Vec::new();
    }
    sort_reading_order(&mut leaves);

    let mut rows: Vec<Vec<PhysicalNode>> = Vec::new();
    for leaf in leaves {
        let placed = rows.iter_mut().find(|row| {
            let row_top = row.iter().map(|n| n.bounds.y).min().unwrap_or(0);
            let row_bot = row.iter().map(|n| n.bounds.bottom()).max().unwrap_or(0);
            let overlap = leaf.bounds.bottom().min(row_bot) - leaf.bounds.y.max(row_top);
            let min_h = leaf.bounds.height.min((row_bot - row_top).max(1) as u32) as i32;
            overlap * 2 >= min_h
        });
        match placed {
            Some(row) => row.push(leaf),
            None => rows.push(vec![leaf]),
        }
    }

    rows.into_iter()
        .enumerate()
        .map(|(idx, mut row)| {
            row.sort_by_key(|a| a.bounds.x);
            if row.len() == 1 {
                return row.into_iter().next().unwrap();
            }
            let bounds = row
                .iter()
                .fold(Rect::default(), |acc, n| acc.union(&n.bounds));
            let z_order = row.iter().map(|n| n.z_order).max().unwrap_or(0);
            let label = row
                .iter()
                .filter_map(|n| n.label.as_deref())
                .collect::<Vec<_>>()
                .join(" ");
            PhysicalNode {
                id: format!("row-{idx}"),
                bounds,
                z_order,
                role: NodeRole::Row,
                label: if label.is_empty() { None } else { Some(label) },
                value: None,
                interactive: row.iter().any(|n| n.interactive),
                focused: row.iter().any(|n| n.focused),
                occluded: false,
                source: NodeSource::Composite,
                confidence: 1.0,
                children: row,
            }
        })
        .collect()
}

fn collect_visible_leaves<'a>(nodes: &'a [PhysicalNode], out: &mut Vec<&'a PhysicalNode>) {
    for node in nodes {
        if node.occluded || node.bounds.is_empty() {
            continue;
        }
        if node.children.is_empty() || node.interactive {
            out.push(node);
        } else {
            collect_visible_leaves(&node.children, out);
        }
    }
}

fn draw_node_on_grid(
    grid: &mut [Vec<char>],
    viewport: &Rect,
    node: &PhysicalNode,
    cols: usize,
    rows: usize,
) {
    let vw = viewport.width.max(1) as f32;
    let vh = viewport.height.max(1) as f32;
    // Coordinates originate in browser snapshots and can span the full i32
    // range. Widen before subtracting so an off-screen node cannot panic in
    // debug builds (or wrap into the visible grid in release builds).
    let dx = i64::from(node.bounds.x) - i64::from(viewport.x);
    let dy = i64::from(node.bounds.y) - i64::from(viewport.y);
    let mut gx = ((dx.max(0) as f32 / vw) * cols as f32).floor() as usize;
    let gy = ((dy.max(0) as f32 / vh) * rows as f32).floor() as usize;
    if gy >= rows || gx >= cols {
        return;
    }

    // Avoid clobbering an adjacent label on the same wireframe row.
    while gx < cols && grid[gy][gx] != ' ' {
        gx += 1;
    }
    if gx >= cols {
        return;
    }

    let text = match node.label.as_deref() {
        Some(lbl) if !lbl.is_empty() => format!("[{}:{lbl}]", node.role.short_tag()),
        _ => format!("[{}]", node.role.short_tag()),
    };
    let max_len = cols - gx;
    for (offset, ch) in text.chars().take(max_len).enumerate() {
        grid[gy][gx + offset] = ch;
    }
}

fn collect_ui_hints(
    nodes: &[PhysicalNode],
    level: u8,
    windows: &mut Vec<Value>,
    focused_window: &mut Option<Value>,
    controls: &mut Vec<Value>,
    focused_control: &mut Option<Value>,
) {
    for node in nodes {
        if node.occluded {
            continue;
        }
        if matches!(node.role, NodeRole::Window | NodeRole::Dialog) {
            let win = json!({
                "title": node.label.clone().unwrap_or_default(),
                "x": node.bounds.x,
                "y": node.bounds.y,
                "width": node.bounds.width,
                "height": node.bounds.height,
                "focused": node.focused,
            });
            if node.focused && focused_window.is_none() {
                *focused_window = Some(win.clone());
            }
            windows.push(win);
        } else if level >= 2 && (node.interactive || node.label.is_some()) {
            let ctrl = json!({
                "id": node.id,
                "control_type": node.role.short_tag(),
                "name": node.label.clone().unwrap_or_default(),
                "value": node.value.clone().unwrap_or_default(),
                "x": node.bounds.x,
                "y": node.bounds.y,
                "width": node.bounds.width,
                "height": node.bounds.height,
                "focused": node.focused,
                "clickable": node.interactive,
            });
            if node.focused && focused_control.is_none() {
                *focused_control = Some(ctrl.clone());
            }
            controls.push(ctrl);
        }
        if level >= 3
            || matches!(
                node.role,
                NodeRole::Window | NodeRole::Dialog | NodeRole::Row
            )
        {
            collect_ui_hints(
                &node.children,
                level,
                windows,
                focused_window,
                controls,
                focused_control,
            );
        }
    }
}

fn collect_region_hints(nodes: &[PhysicalNode], out: &mut Vec<RegionHint>) {
    for node in nodes {
        if node.occluded || node.bounds.is_empty() {
            continue;
        }
        if node.children.is_empty() {
            let kind = match node.role {
                NodeRole::Text | NodeRole::Link => RegionKind::Text,
                NodeRole::Image | NodeRole::Media => RegionKind::Media,
                _ => RegionKind::Ui,
            };
            out.push(RegionHint {
                bounds: node.bounds,
                kind,
                z_order: node.z_order,
            });
        } else {
            collect_region_hints(&node.children, out);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clip_to_viewport_drops_offscreen_and_clamps_partial_nodes() {
        let mut scene = PhysicalScene::new(
            Rect::new(0, 0, 1000, 800),
            vec![
                PhysicalNode::leaf(
                    "offscreen",
                    Rect::new(1100, 10, 50, 20),
                    NodeRole::Button,
                    NodeSource::DomSnapshot,
                ),
                PhysicalNode::leaf(
                    "partial",
                    Rect::new(950, 780, 100, 50),
                    NodeRole::Button,
                    NodeSource::DomSnapshot,
                ),
            ],
        );
        scene.clip_to_viewport();
        assert_eq!(scene.nodes.len(), 1);
        assert_eq!(scene.nodes[0].id, "partial");
        assert_eq!(scene.nodes[0].bounds, Rect::new(950, 780, 50, 20));
    }

    #[test]
    fn occlusion_culls_elements_behind_higher_z_modal() {
        let mut scene = PhysicalScene::new(
            Rect::new(0, 0, 1000, 800),
            vec![
                PhysicalNode::leaf(
                    "bg-btn",
                    Rect::new(300, 300, 100, 40),
                    NodeRole::Button,
                    NodeSource::DomSnapshot,
                )
                .with_z_order(1)
                .with_label("Hidden"),
                PhysicalNode::leaf(
                    "side-btn",
                    Rect::new(20, 20, 100, 40),
                    NodeRole::Button,
                    NodeSource::DomSnapshot,
                )
                .with_z_order(1)
                .with_label("Visible"),
                PhysicalNode::leaf(
                    "modal",
                    Rect::new(200, 200, 500, 400),
                    NodeRole::Dialog,
                    NodeSource::DomSnapshot,
                )
                .with_z_order(10)
                .with_label("Confirm"),
            ],
        );
        scene.mark_occluded();
        scene.prune_occluded();
        let ids: Vec<&str> = scene.nodes.iter().map(|n| n.id.as_str()).collect();
        assert_eq!(ids, vec!["side-btn", "modal"]);
    }

    #[test]
    fn group_spatially_clusters_same_line_leaves_into_rows() {
        let mut scene = PhysicalScene::new(
            Rect::new(0, 0, 1000, 800),
            vec![
                PhysicalNode::leaf(
                    "w2",
                    Rect::new(120, 20, 60, 20),
                    NodeRole::Text,
                    NodeSource::Ocr,
                )
                .with_label("World"),
                PhysicalNode::leaf(
                    "w1",
                    Rect::new(20, 22, 60, 20),
                    NodeRole::Text,
                    NodeSource::Ocr,
                )
                .with_label("Hello"),
                PhysicalNode::leaf(
                    "w3",
                    Rect::new(20, 100, 80, 20),
                    NodeRole::Button,
                    NodeSource::Ocr,
                )
                .with_label("Submit"),
            ],
        );
        scene.group_spatially();
        assert_eq!(scene.nodes.len(), 2);
        assert_eq!(scene.nodes[0].role, NodeRole::Row);
        assert_eq!(scene.nodes[0].label.as_deref(), Some("Hello World"));
        assert_eq!(scene.nodes[1].id, "w3");
    }

    #[test]
    fn wireframe_and_ui_hints_project_physical_layout() {
        let mut scene = PhysicalScene::new(
            Rect::new(0, 0, 1000, 500),
            vec![
                PhysicalNode::leaf(
                    "b1",
                    Rect::new(50, 50, 150, 40),
                    NodeRole::Button,
                    NodeSource::Accessibility,
                )
                .with_label("Save")
                .with_interactive(true),
                PhysicalNode::leaf(
                    "t1",
                    Rect::new(500, 250, 200, 40),
                    NodeRole::Text,
                    NodeSource::Ocr,
                )
                .with_label("Ready"),
            ],
        );
        scene.group_spatially();
        let wf = scene.to_wireframe(80, 20);
        assert!(wf.contains("[btn:Save]"));
        assert!(wf.contains("[txt:Ready]"));

        let hints = scene.to_ui_hints(3);
        assert_eq!(hints["available"], true);
        assert_eq!(hints["controls"].as_array().unwrap().len(), 2);
        assert_eq!(scene.to_region_hints().len(), 2);
    }

    #[test]
    fn wireframe_handles_extreme_coordinate_differences() {
        let scene = PhysicalScene::new(
            Rect::new(i32::MIN, i32::MIN, 100, 100),
            vec![PhysicalNode::leaf(
                "offscreen",
                Rect::new(i32::MAX, i32::MAX, 10, 10),
                NodeRole::Button,
                NodeSource::Ocr,
            )],
        );

        // The coordinate delta exceeds i32::MAX but should simply place the
        // node outside the compact projection rather than panic.
        assert!(!scene.to_wireframe(16, 6).contains("btn:offscreen"));
    }

    #[test]
    fn fuse_from_merges_only_non_overlapping_secondary_nodes() {
        let mut primary = PhysicalScene::new(
            Rect::new(0, 0, 1000, 500),
            vec![PhysicalNode::leaf(
                "btn",
                Rect::new(50, 50, 100, 40),
                NodeRole::Button,
                NodeSource::Accessibility,
            )
            .with_label("Save")
            .with_interactive(true)],
        );
        let secondary = PhysicalScene::new(
            Rect::new(0, 0, 1000, 500),
            vec![
                PhysicalNode::leaf(
                    "ocr-dup",
                    Rect::new(52, 52, 96, 36),
                    NodeRole::Text,
                    NodeSource::Ocr,
                )
                .with_label("Save"),
                PhysicalNode::leaf(
                    "ocr-new",
                    Rect::new(400, 200, 120, 30),
                    NodeRole::Text,
                    NodeSource::Ocr,
                )
                .with_label("Canvas Label"),
            ],
        );
        primary.fuse_from(&secondary, 0.3);
        assert_eq!(primary.nodes.len(), 2);
        assert_eq!(primary.nodes[1].id, "ocr-new");
    }

    #[test]
    fn from_cdp_dom_snapshot_extracts_layout_and_culls_occluded() {
        let snapshot = json!({
            "strings": [
                "DIV", "BUTTON", "INPUT", "DIALOG",
                "aria-label", "Submit", "placeholder", "Search...",
                "Confirm"
            ],
            "documents": [{
                "nodes": {
                    "nodeName": [0, 1, 2, 3],
                    "attributes": [
                        [],
                        [4, 5],
                        [6, 7],
                        [4, 8]
                    ]
                },
                "layout": {
                    "nodeIndex": [0, 1, 2, 3],
                    "bounds": [
                        [0.0, 0.0, 1280.0, 720.0],
                        [200.0, 200.0, 100.0, 40.0],
                        [20.0, 20.0, 240.0, 32.0],
                        [150.0, 150.0, 400.0, 300.0]
                    ],
                    "paintOrders": [1, 2, 3, 20],
                    "text": [-1, -1, -1, -1]
                }
            }]
        });

        let scene = PhysicalScene::from_cdp_dom_snapshot(&snapshot, Rect::new(0, 0, 1280, 720))
            .expect("valid snapshot");
        // DIV has no label/interactive so skipped; BUTTON at (200,200) is occluded by DIALOG at (150,150..550,450).
        let ids: Vec<&str> = scene.nodes.iter().map(|n| n.id.as_str()).collect();
        assert_eq!(ids, vec!["dom-2", "dom-3"]);
        assert_eq!(scene.nodes[0].role, NodeRole::Input);
        assert_eq!(scene.nodes[0].label.as_deref(), Some("Search..."));
        assert!(scene.nodes[0].interactive);
        assert_eq!(scene.nodes[1].role, NodeRole::Dialog);
    }
}
