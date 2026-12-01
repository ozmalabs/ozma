// SPDX-License-Identifier: AGPL-3.0-only
//! Projects `ozma-display-ir` [`PhysicalScene`] trees into a flat,
//! Kotlin/Compose-friendly render list.

use ozma_display_ir::scene::{NodeRole, PhysicalNode, PhysicalScene, Rect, MAX_SCENE_NODES};
use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Errors returned while parsing or projecting Display IR JSON.
#[derive(Debug, Error)]
pub enum DisplayIrError {
    #[error("display IR JSON must not be empty")]
    EmptyInput,
    #[error("failed to parse PhysicalScene JSON: {0}")]
    InvalidJson(#[from] serde_json::Error),
    #[error("display IR contains too many nodes (maximum {MAX_SCENE_NODES})")]
    TooManyNodes,
}

/// Flat, Kotlin-friendly representation of a single [`PhysicalNode`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AndroidDisplayNode {
    pub id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parent_id: Option<String>,
    pub depth: u32,
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
    pub z_order: i32,
    pub role: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub value: Option<String>,
    pub interactive: bool,
    pub focused: bool,
    pub occluded: bool,
    pub confidence: f32,
}

/// Flat render list projected from a [`PhysicalScene`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AndroidDisplayProjection {
    pub viewport: Rect,
    pub node_count: usize,
    pub nodes: Vec<AndroidDisplayNode>,
}

/// Parses a serialized [`PhysicalScene`] JSON string and flattens it into an
/// [`AndroidDisplayProjection`].
pub fn project_display_ir(scene_json: &str) -> Result<AndroidDisplayProjection, DisplayIrError> {
    if scene_json.trim().is_empty() {
        return Err(DisplayIrError::EmptyInput);
    }
    let scene: PhysicalScene = serde_json::from_str(scene_json)?;
    if scene.node_count() > MAX_SCENE_NODES {
        return Err(DisplayIrError::TooManyNodes);
    }
    Ok(project_physical_scene(&scene))
}

/// Flattens a [`PhysicalScene`] in preorder into [`AndroidDisplayNode`] entries.
pub fn project_physical_scene(scene: &PhysicalScene) -> AndroidDisplayProjection {
    let mut nodes = Vec::with_capacity(scene.node_count());
    for node in &scene.nodes {
        flatten_node(node, None, 0, &mut nodes);
    }
    AndroidDisplayProjection {
        viewport: scene.viewport,
        node_count: nodes.len(),
        nodes,
    }
}

fn flatten_node(
    node: &PhysicalNode,
    parent_id: Option<&str>,
    depth: u32,
    out: &mut Vec<AndroidDisplayNode>,
) {
    out.push(AndroidDisplayNode {
        id: node.id.clone(),
        parent_id: parent_id.map(str::to_string),
        depth,
        x: node.bounds.x,
        y: node.bounds.y,
        width: node.bounds.width,
        height: node.bounds.height,
        z_order: node.z_order,
        role: role_name(node.role).to_string(),
        label: node.label.clone(),
        value: node.value.clone(),
        interactive: node.interactive,
        focused: node.focused,
        occluded: node.occluded,
        confidence: node.confidence,
    });

    for child in &node.children {
        flatten_node(child, Some(&node.id), depth.saturating_add(1), out);
    }
}

const fn role_name(role: NodeRole) -> &'static str {
    match role {
        NodeRole::Window => "window",
        NodeRole::Dialog => "dialog",
        NodeRole::Toolbar => "toolbar",
        NodeRole::Menu => "menu",
        NodeRole::Row => "row",
        NodeRole::Column => "column",
        NodeRole::Card => "card",
        NodeRole::Table => "table",
        NodeRole::Button => "button",
        NodeRole::Input => "input",
        NodeRole::Link => "link",
        NodeRole::Text => "text",
        NodeRole::Image => "image",
        NodeRole::Media => "media",
        NodeRole::Container => "container",
        NodeRole::Unknown => "unknown",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ozma_display_ir::scene::NodeSource;

    #[test]
    fn flattens_nested_physical_scene_in_preorder() {
        let mut root = PhysicalNode::leaf(
            "win-1",
            Rect::new(0, 0, 1080, 1920),
            NodeRole::Window,
            NodeSource::Accessibility,
        )
        .with_label("Ozma Fleet");

        let btn = PhysicalNode::leaf(
            "btn-power",
            Rect::new(40, 120, 200, 64),
            NodeRole::Button,
            NodeSource::Accessibility,
        )
        .with_label("Power On")
        .with_interactive(true)
        .with_z_order(2);

        root.children.push(btn);

        let scene = PhysicalScene::new(Rect::new(0, 0, 1080, 1920), vec![root]);
        let json = serde_json::to_string(&scene).unwrap();
        let projected = project_display_ir(&json).unwrap();

        assert_eq!(projected.viewport, Rect::new(0, 0, 1080, 1920));
        assert_eq!(projected.node_count, 2);
        assert_eq!(projected.nodes[0].id, "win-1");
        assert_eq!(projected.nodes[0].parent_id, None);
        assert_eq!(projected.nodes[0].depth, 0);
        assert_eq!(projected.nodes[0].role, "window");

        assert_eq!(projected.nodes[1].id, "btn-power");
        assert_eq!(projected.nodes[1].parent_id.as_deref(), Some("win-1"));
        assert_eq!(projected.nodes[1].depth, 1);
        assert_eq!(projected.nodes[1].role, "button");
        assert!(projected.nodes[1].interactive);
        assert_eq!(projected.nodes[1].z_order, 2);
    }

    #[test]
    fn rejects_empty_or_invalid_json() {
        assert!(matches!(
            project_display_ir("   "),
            Err(DisplayIrError::EmptyInput)
        ));
        assert!(matches!(
            project_display_ir("{not-json"),
            Err(DisplayIrError::InvalidJson(_))
        ));
    }

    #[test]
    fn rejects_scenes_over_the_node_limit() {
        let nodes = (0..=MAX_SCENE_NODES)
            .map(|index| {
                PhysicalNode::leaf(
                    format!("node-{index}"),
                    Rect::new(0, 0, 1, 1),
                    NodeRole::Text,
                    NodeSource::Accessibility,
                )
            })
            .collect();
        let scene = PhysicalScene::new(Rect::new(0, 0, 1, 1), nodes);
        let json = serde_json::to_string(&scene).unwrap();

        assert!(matches!(
            project_display_ir(&json),
            Err(DisplayIrError::TooManyNodes)
        ));
    }
}
