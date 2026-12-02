// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Remote Display UI IR v2 primitives.
//!
//! Implements the core building blocks for incremental, reactive,
//! bidirectional, capability-negotiated, and accessible remote UI trees:
//! - [`DisplayCapabilities`] & [`negotiate_capabilities`]
//! - [`RemoteIrNode`], [`IrPatchOp`], [`diff_ir_nodes`], & [`apply_ir_patch`]
//! - [`eval_binding_expr`] declarative `${path | filter}` evaluation
//! - [`FabricBinding`] reactive push stream topic metadata
//! - [`RemoteDisplayIrAction`] & [`A11yHint`]

use std::collections::{HashMap, HashSet};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::{IrError, IrResult};

/// Version identifier for Remote Display UI IR v2 payloads.
pub const REMOTE_UI_IR_V2_SCHEMA: &str = "org.ozma.remote-ui-ir/2";

/// Layout density selected during capability negotiation.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LayoutDensity {
    /// Dense layout for small viewports (`width < 600 || height < 480`).
    Compact,
    /// Standard layout for desktop, tablet, and kiosk viewports.
    Standard,
}

/// Capabilities advertised by a remote display client on session handshake.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DisplayCapabilities {
    /// Target widget/renderer set (e.g. `"web"`, `"egui"`, `"lvgl"`, `"eink"`).
    pub native_set: String,
    /// Viewport width in physical/logical pixels.
    pub width: u32,
    /// Viewport height in physical/logical pixels.
    pub height: u32,
    /// Display dots-per-inch.
    pub dpi: u32,
    /// Supported input modalities (e.g. `["touch", "pointer"]`, `["none"]`).
    #[serde(default)]
    pub input: Vec<String>,
    /// Preferred color scheme (`"dark"`, `"light"`, `"mono"`).
    pub color_scheme: String,
}

/// Negotiated rendering profile produced by [`negotiate_capabilities`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct NegotiatedDisplayProfile {
    /// Target widget/renderer set echoed from capabilities.
    pub native_set: String,
    /// Viewport width in pixels.
    pub width: u32,
    /// Viewport height in pixels.
    pub height: u32,
    /// Display DPI.
    pub dpi: u32,
    /// Scale factor relative to 96 DPI.
    pub scale_factor: f64,
    /// Effective interactivity after checking `input` for `"touch"` or `"pointer"`.
    pub effective_interactive: bool,
    /// Selected layout density hint.
    pub layout_hint: LayoutDensity,
    /// Negotiated color scheme.
    pub color_scheme: String,
}

/// Negotiate effective interactivity and layout density from client capabilities.
///
/// `effective_interactive` is `true` only when `requested_interactive` is `true`
/// and `caps.input` contains `"touch"` or `"pointer"` (case-insensitive).
pub fn negotiate_capabilities(
    caps: &DisplayCapabilities,
    requested_interactive: bool,
) -> NegotiatedDisplayProfile {
    let supports_pointer_or_touch = caps.input.iter().any(|item| {
        let normalized = item.trim().to_ascii_lowercase();
        normalized == "touch" || normalized == "pointer"
    });
    let effective_interactive = requested_interactive && supports_pointer_or_touch;
    let layout_hint = if caps.width < 600 || caps.height < 480 {
        LayoutDensity::Compact
    } else {
        LayoutDensity::Standard
    };
    let scale_factor = if caps.dpi == 0 {
        1.0
    } else {
        f64::from(caps.dpi) / 96.0
    };

    NegotiatedDisplayProfile {
        native_set: caps.native_set.clone(),
        width: caps.width,
        height: caps.height,
        dpi: caps.dpi,
        scale_factor,
        effective_interactive,
        layout_hint,
        color_scheme: caps.color_scheme.clone(),
    }
}

/// Reactive push stream topic binding attached to a [`RemoteIrNode`].
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FabricBinding {
    /// Fabric pub/sub topic for reactive metric updates.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stream_topic: Option<String>,
    /// Optional dot-separated JSON field path within topic payloads.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub field_path: Option<String>,
    /// Optional minimum interval between pushed updates in milliseconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub throttle_ms: Option<u64>,
}

/// First-class accessibility and keyboard shortcut metadata.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct A11yHint {
    /// Semantic accessibility role (e.g. `"button"`, `"status"`, `"heading"`).
    #[serde(alias = "a11y_role")]
    pub role: String,
    /// Accessible label read by screen readers.
    #[serde(alias = "a11y_label")]
    pub label: String,
    /// Optional keyboard shortcut (e.g. `"Ctrl+Shift+M"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shortcut: Option<String>,
}

/// A node in a Remote Display UI IR v2 tree.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RemoteIrNode {
    /// Stable node identifier unique within a frame.
    pub id: String,
    /// Component kind (e.g. `"container"`, `"text"`, `"button"`, `"gauge"`).
    pub kind: String,
    /// Optional text or binding expression template.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    /// Component properties.
    #[serde(default, skip_serializing_if = "Map::is_empty")]
    pub props: Map<String, Value>,
    /// Optional reactive fabric stream binding.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub binding: Option<FabricBinding>,
    /// Optional accessibility and shortcut hint.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub a11y: Option<A11yHint>,
    /// Ordered child nodes.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub children: Vec<RemoteIrNode>,
}

/// Incremental P-frame patch operation on a [`RemoteIrNode`] tree.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum IrPatchOp {
    /// Replace the node with matching `id` in-place.
    Replace {
        /// Target node identifier.
        id: String,
        /// Replacement subtree.
        node: RemoteIrNode,
    },
    /// Append `node` as a child of `parent_id`.
    Insert {
        /// Parent node identifier.
        parent_id: String,
        /// New child subtree.
        node: RemoteIrNode,
    },
    /// Remove the node with matching `id` (and its subtree).
    Remove {
        /// Target node identifier to remove.
        id: String,
    },
}

/// Compute a minimal sequence of [`IrPatchOp`] deltas transforming `base` into `next`.
pub fn diff_ir_nodes(base: &RemoteIrNode, next: &RemoteIrNode) -> Vec<IrPatchOp> {
    let mut ops = Vec::new();
    diff_into(base, next, &mut ops);
    ops
}

fn diff_into(base: &RemoteIrNode, next: &RemoteIrNode, ops: &mut Vec<IrPatchOp>) {
    if base.id != next.id
        || base.kind != next.kind
        || base.text != next.text
        || base.props != next.props
        || base.binding != next.binding
        || base.a11y != next.a11y
    {
        ops.push(IrPatchOp::Replace {
            id: base.id.clone(),
            node: next.clone(),
        });
        return;
    }

    if base.children == next.children {
        return;
    }

    let next_ids: HashSet<&str> = next.children.iter().map(|c| c.id.as_str()).collect();
    let remaining_base: Vec<&RemoteIrNode> = base
        .children
        .iter()
        .filter(|c| next_ids.contains(c.id.as_str()))
        .collect();

    // If surviving children keep their relative order and any new children are
    // appended at the end, we can emit granular Remove / Replace / Insert ops.
    // Otherwise (reordering or middle insertion), replace the parent node.
    let can_patch_incrementally = next.children.len() >= remaining_base.len()
        && remaining_base
            .iter()
            .zip(next.children.iter())
            .all(|(b, n)| b.id == n.id);

    if !can_patch_incrementally {
        ops.push(IrPatchOp::Replace {
            id: base.id.clone(),
            node: next.clone(),
        });
        return;
    }

    for child in &base.children {
        if !next_ids.contains(child.id.as_str()) {
            ops.push(IrPatchOp::Remove {
                id: child.id.clone(),
            });
        }
    }

    let base_by_id: HashMap<&str, &RemoteIrNode> =
        base.children.iter().map(|c| (c.id.as_str(), c)).collect();

    for next_child in &next.children {
        if let Some(base_child) = base_by_id.get(next_child.id.as_str()) {
            diff_into(base_child, next_child, ops);
        } else {
            ops.push(IrPatchOp::Insert {
                parent_id: base.id.clone(),
                node: next_child.clone(),
            });
        }
    }
}

/// Apply a sequence of [`IrPatchOp`] deltas to `base`, returning the updated tree.
pub fn apply_ir_patch(base: &RemoteIrNode, ops: &[IrPatchOp]) -> IrResult<RemoteIrNode> {
    let mut tree = base.clone();
    for op in ops {
        match op {
            IrPatchOp::Replace { id, node } => {
                if !replace_node(&mut tree, id, node) {
                    return Err(IrError::InvalidValue {
                        field: "patch.id",
                        message: format!("unknown node id `{id}` for replace"),
                    });
                }
            }
            IrPatchOp::Insert { parent_id, node } => {
                if !insert_node(&mut tree, parent_id, node) {
                    return Err(IrError::InvalidValue {
                        field: "patch.parent_id",
                        message: format!("unknown parent node id `{parent_id}` for insert"),
                    });
                }
            }
            IrPatchOp::Remove { id } => {
                if tree.id == *id {
                    return Err(IrError::InvalidValue {
                        field: "patch.id",
                        message: "cannot remove root node".to_string(),
                    });
                }
                if !remove_node(&mut tree, id) {
                    return Err(IrError::InvalidValue {
                        field: "patch.id",
                        message: format!("unknown node id `{id}` for remove"),
                    });
                }
            }
        }
    }
    Ok(tree)
}

fn replace_node(current: &mut RemoteIrNode, id: &str, replacement: &RemoteIrNode) -> bool {
    if current.id == id {
        *current = replacement.clone();
        return true;
    }
    current
        .children
        .iter_mut()
        .any(|child| replace_node(child, id, replacement))
}

fn insert_node(current: &mut RemoteIrNode, parent_id: &str, new_child: &RemoteIrNode) -> bool {
    if current.id == parent_id {
        current.children.push(new_child.clone());
        return true;
    }
    current
        .children
        .iter_mut()
        .any(|child| insert_node(child, parent_id, new_child))
}

fn remove_node(current: &mut RemoteIrNode, id: &str) -> bool {
    if let Some(pos) = current.children.iter().position(|c| c.id == id) {
        current.children.remove(pos);
        return true;
    }
    current
        .children
        .iter_mut()
        .any(|child| remove_node(child, id))
}

/// Evaluate declarative `${path}` and `${path | filter}` expressions against `context`.
///
/// Supported filters: `formatBytes`, `upper`, and `lower`.
/// Missing paths resolve to an empty string.
pub fn eval_binding_expr(template: &str, context: &Value) -> String {
    let mut out = String::with_capacity(template.len());
    let mut rest = template;

    while let Some(start) = rest.find("${") {
        out.push_str(&rest[..start]);
        let after_open = &rest[start + 2..];
        let Some(end) = after_open.find('}') else {
            out.push_str(&rest[start..]);
            return out;
        };
        let expr = &after_open[..end];
        out.push_str(&eval_single_expr(expr, context));
        rest = &after_open[end + 1..];
    }

    out.push_str(rest);
    out
}

fn eval_single_expr(expr: &str, context: &Value) -> String {
    let (path, filter) = match expr.split_once('|') {
        Some((p, f)) => (p.trim(), Some(f.trim())),
        None => (expr.trim(), None),
    };

    let resolved = resolve_json_path(context, path);
    match filter {
        Some("formatBytes") => resolved.map(format_bytes_value).unwrap_or_default(),
        Some("upper") => resolved
            .map(value_to_string)
            .unwrap_or_default()
            .to_uppercase(),
        Some("lower") => resolved
            .map(value_to_string)
            .unwrap_or_default()
            .to_lowercase(),
        _ => resolved.map(value_to_string).unwrap_or_default(),
    }
}

fn resolve_json_path<'a>(context: &'a Value, path: &str) -> Option<&'a Value> {
    if path.is_empty() {
        return None;
    }
    let mut current = context;
    for segment in path.split('.') {
        match current {
            Value::Object(map) => current = map.get(segment)?,
            Value::Array(items) => {
                let idx: usize = segment.parse().ok()?;
                current = items.get(idx)?;
            }
            _ => return None,
        }
    }
    Some(current)
}

fn value_to_string(value: &Value) -> String {
    match value {
        Value::Null => String::new(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => n.to_string(),
        Value::String(s) => s.clone(),
        Value::Array(_) | Value::Object(_) => value.to_string(),
    }
}

fn format_bytes_value(value: &Value) -> String {
    let bytes = match value {
        Value::Number(n) => n.as_f64(),
        Value::String(s) => s.trim().parse::<f64>().ok(),
        _ => None,
    };
    let Some(bytes) = bytes.filter(|b| b.is_finite() && *b >= 0.0) else {
        return String::new();
    };

    const UNITS: &[&str] = &["B", "KiB", "MiB", "GiB", "TiB"];
    if bytes < 1024.0 {
        return format!("{bytes:.0} B");
    }

    let mut scaled = bytes;
    let mut unit_idx = 0;
    while scaled >= 1024.0 && unit_idx + 1 < UNITS.len() {
        scaled /= 1024.0;
        unit_idx += 1;
    }
    format!("{scaled:.1} {}", UNITS[unit_idx])
}

/// Bidirectional action dispatched from a remote display back to the host.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RemoteDisplayIrAction {
    /// Frame sequence number the user interacted with (for stale-frame checks).
    pub frame_seq: u64,
    /// Owning application identifier.
    pub app_id: String,
    /// Target node identifier.
    pub node_id: String,
    /// Action identifier declared on the node.
    pub action_id: String,
    /// Action payload parameters.
    #[serde(default)]
    pub params: Value,
}
