// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Platform-neutral application and window presentation graph.
//!
//! An application owns window nodes; each window has an optional logical
//! display target.  The target is an Ozma graph/display ID, never a native
//! monitor index, so the same IR works across remote and local platforms.

use std::collections::HashSet;

use serde::{Deserialize, Serialize};

use crate::scene::Rect;
use crate::{IrError, IrResult};

pub const APPLICATION_GRAPH_SCHEMA: &str = "org.ozma.application-graph/1";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApplicationGraphNodeKind {
    Application,
    Window,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DisplayArea {
    pub display_id: String,
    pub bounds: Rect,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct VisibleWindowRegion {
    pub display_id: String,
    /// The clipped rectangle in global desktop coordinates.
    pub bounds: Rect,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApplicationGraphNode {
    pub id: String,
    pub kind: ApplicationGraphNodeKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_id: Option<String>,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bounds: Option<Rect>,
    #[serde(default)]
    pub visible_regions: Vec<VisibleWindowRegion>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub coordinate_space: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window_behavior: Option<String>,
    #[serde(default)]
    pub task_switcher: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub application_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window_id: Option<String>,
    #[serde(default)]
    pub widget_node_ids: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub category: Option<String>,
    #[serde(default)]
    pub interactive: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApplicationGraph {
    pub schema: String,
    pub revision: u64,
    pub nodes: Vec<ApplicationGraphNode>,
}

impl ApplicationGraph {
    /// Validate stable IDs and application-to-window parentage.
    pub fn validate(&self) -> IrResult<()> {
        if self.schema != APPLICATION_GRAPH_SCHEMA {
            return Err(IrError::InvalidValue {
                field: "application_graph.schema",
                message: format!("expected `{APPLICATION_GRAPH_SCHEMA}`"),
            });
        }
        let mut ids = HashSet::new();
        for node in &self.nodes {
            if node.id.trim().is_empty() || !ids.insert(node.id.as_str()) {
                return Err(IrError::InvalidValue {
                    field: "application_graph.nodes.id",
                    message: format!("empty or duplicate graph node id `{}`", node.id),
                });
            }
            match node.kind {
                ApplicationGraphNodeKind::Application if node.parent_id.is_some() => {
                    return Err(IrError::InvalidValue {
                        field: "application_graph.nodes.parent_id",
                        message: "application nodes cannot have a parent".to_owned(),
                    });
                }
                ApplicationGraphNodeKind::Window if node.parent_id.is_none() => {
                    return Err(IrError::InvalidValue {
                        field: "application_graph.nodes.parent_id",
                        message: "window nodes require an application parent".to_owned(),
                    });
                }
                _ => {}
            }
        }
        for node in &self.nodes {
            if let Some(parent_id) = &node.parent_id {
                if !self.nodes.iter().any(|parent| {
                    parent.id == *parent_id && parent.kind == ApplicationGraphNodeKind::Application
                }) {
                    return Err(IrError::InvalidValue {
                        field: "application_graph.nodes.parent_id",
                        message: format!("window parent `{parent_id}` is missing"),
                    });
                }
            }
        }
        Ok(())
    }

    /// Update one window's logical display destination.
    pub fn move_window(&mut self, window_id: &str, display_id: &str) -> IrResult<()> {
        if display_id.trim().is_empty() {
            return Err(IrError::EmptyField("display_id"));
        }
        let node = self
            .nodes
            .iter_mut()
            .find(|node| {
                node.kind == ApplicationGraphNodeKind::Window
                    && node.window_id.as_deref() == Some(window_id)
            })
            .ok_or_else(|| IrError::InvalidValue {
                field: "application_graph.window_id",
                message: format!("unknown window `{window_id}`"),
            })?;
        node.display_id = Some(display_id.to_owned());
        self.revision = self.revision.saturating_add(1);
        Ok(())
    }

    /// Move or resize a window in desktop-global coordinates and calculate
    /// its visible slice on every intersecting display. This preserves one
    /// top-level window while allowing it to straddle display boundaries.
    pub fn place_window(
        &mut self,
        window_id: &str,
        bounds: Rect,
        displays: &[DisplayArea],
    ) -> IrResult<()> {
        if bounds.is_empty() {
            return Err(IrError::InvalidValue {
                field: "application_graph.bounds",
                message: "window bounds must have positive width and height".to_owned(),
            });
        }
        let node = self
            .nodes
            .iter_mut()
            .find(|node| {
                node.kind == ApplicationGraphNodeKind::Window
                    && node.window_id.as_deref() == Some(window_id)
            })
            .ok_or_else(|| IrError::InvalidValue {
                field: "application_graph.window_id",
                message: format!("unknown window `{window_id}`"),
            })?;
        node.bounds = Some(bounds);
        node.visible_regions = displays
            .iter()
            .filter_map(|display| {
                bounds
                    .intersect(&display.bounds)
                    .map(|clipped| VisibleWindowRegion {
                        display_id: display.display_id.clone(),
                        bounds: clipped,
                    })
            })
            .collect();
        node.coordinate_space = Some("desktop_global".to_owned());
        node.window_behavior = Some("native_top_level".to_owned());
        self.revision = self.revision.saturating_add(1);
        Ok(())
    }
}
