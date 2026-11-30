// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Native OS accessibility [`SceneProvider`] implementation.
//!
//! Captures live UI trees from the host desktop accessibility bus and converts
//! them into [`PhysicalScene`] snapshots tagged with [`NodeSource::Accessibility`]:
//! - **Linux**: queries `org.a11y.Bus` / `org.a11y.atspi.Accessible` &
//!   `org.a11y.atspi.Component` over D-Bus (`zbus`), returning `None` gracefully
//!   when no session or accessibility bus is available (e.g. headless CI).
//! - **Windows / macOS**: provides non-panicking probes returning `None` until
//!   native UIA / NSAccessibility backends are wired.

use std::time::Duration;

use async_trait::async_trait;
use ozma_display_ir::scene::{NodeRole, NodeSource, PhysicalNode, PhysicalScene, Rect};

use crate::ui_scene::SceneProvider;

const DEFAULT_MAX_DEPTH: usize = 16;
const DEFAULT_MAX_NODES: usize = 2048;
const DEFAULT_PROBE_TIMEOUT: Duration = Duration::from_secs(3);

/// Intermediate, platform-neutral accessibility tree node.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct A11yNode {
    /// Stable or path-derived node identifier.
    pub id: String,
    /// Raw accessibility role name (e.g. `"push button"`, `"frame"`).
    pub role_name: String,
    /// Human-readable accessible name/label.
    pub label: Option<String>,
    /// Optional accessible text/value.
    pub value: Option<String>,
    /// Screen-space bounding box `(x, y, width, height)` in physical pixels.
    pub bounds: (i32, i32, i32, i32),
    /// Whether this node currently holds keyboard focus.
    pub focused: bool,
    /// Whether this node is interactive (clickable, editable, or focusable).
    pub interactive: bool,
    /// Child accessibility nodes in painter/stacking order.
    pub children: Vec<A11yNode>,
}

/// Maps an AT-SPI2 (or generic OS accessibility) role string to [`NodeRole`].
///
/// Matching is case-insensitive and normalizes `-` and `_` to spaces.
pub fn map_atspi_role(role: &str) -> NodeRole {
    let normalized = role.trim().to_ascii_lowercase().replace(['-', '_'], " ");

    match normalized.as_str() {
        "frame" | "window" | "desktop frame" => NodeRole::Window,
        "dialog" | "alert" | "file chooser" | "color chooser" | "font chooser" => NodeRole::Dialog,
        "tool bar" | "toolbar" | "status bar" | "menu bar" | "header" => NodeRole::Toolbar,
        "menu" | "popup menu" | "context menu" => NodeRole::Menu,
        "table row" | "list item" | "tree item" => NodeRole::Row,
        "table column header" | "column header" => NodeRole::Column,
        "table" | "tree table" | "tree" | "list" => NodeRole::Table,
        "panel" | "filler" | "scroll pane" | "viewport" | "split pane" | "page tab"
        | "page tab list" | "application" | "document frame" | "layered pane" | "root pane" => {
            NodeRole::Container
        }
        "push button" | "button" | "toggle button" | "check box" | "radio button" | "menu item"
        | "check menu item" | "radio menu item" | "combo box" | "spin button" | "slider"
        | "scroll bar" => NodeRole::Button,
        "text" | "password text" | "entry" | "document text" | "terminal" => NodeRole::Input,
        "link" => NodeRole::Link,
        "label" | "static" | "heading" | "paragraph" | "caption" => NodeRole::Text,
        "image" | "icon" | "canvas" => NodeRole::Image,
        "video" | "audio" | "embedded" => NodeRole::Media,
        _ => NodeRole::Unknown,
    }
}

/// Returns `true` if `role` is inherently interactive for pointer/keyboard targeting.
pub const fn is_interactive_role(role: NodeRole) -> bool {
    matches!(
        role,
        NodeRole::Button | NodeRole::Input | NodeRole::Link | NodeRole::Menu
    )
}

/// Converts raw `(x, y, width, height)` extents into a [`Rect`], returning
/// `None` when either dimension is non-positive.
pub fn extents_to_rect(extents: (i32, i32, i32, i32)) -> Option<Rect> {
    let (x, y, width, height) = extents;
    if width <= 0 || height <= 0 {
        return None;
    }
    Some(Rect::new(x, y, width as u32, height as u32))
}

/// Converts a slice of root [`A11yNode`]s into a [`PhysicalScene`].
///
/// Assigns monotonically increasing `z_order` in pre-order (painter's order)
/// so later siblings and top-level windows/dialogs stack strictly above earlier
/// ones, tags every node with [`NodeSource::Accessibility`], clips to
/// `viewport` (or the union of valid node bounds if `None`), and marks occluded
/// nodes. Returns `None` if no valid bounded nodes exist.
pub fn a11y_tree_to_scene(roots: &[A11yNode], viewport: Option<Rect>) -> Option<PhysicalScene> {
    let mut next_z = 0i32;
    let mut nodes: Vec<PhysicalNode> = roots
        .iter()
        .filter_map(|root| convert_node(root, &mut next_z))
        .collect();

    if nodes.is_empty() {
        return None;
    }

    let resolved_viewport = match viewport {
        Some(v) if !v.is_empty() => v,
        Some(_) => return None,
        None => {
            let mut union = Rect::default();
            for node in &nodes {
                union = union.union(&node.bounds);
            }
            if union.is_empty() {
                return None;
            }
            union
        }
    };

    let mut scene = PhysicalScene::new(resolved_viewport, std::mem::take(&mut nodes));
    if viewport.is_some() {
        scene.clip_to_viewport();
        if scene.nodes.is_empty() {
            return None;
        }
    }
    scene.mark_occluded();
    Some(scene)
}

fn convert_node(node: &A11yNode, next_z: &mut i32) -> Option<PhysicalNode> {
    let role = map_atspi_role(&node.role_name);
    let z_order = *next_z;
    *next_z = next_z.saturating_add(1);

    let children: Vec<PhysicalNode> = node
        .children
        .iter()
        .filter_map(|child| convert_node(child, next_z))
        .collect();

    let bounds = match extents_to_rect(node.bounds) {
        Some(rect) => rect,
        None => {
            // Containers without explicit extents can still wrap valid children.
            let mut union = Rect::default();
            for child in &children {
                union = union.union(&child.bounds);
            }
            if union.is_empty() {
                return None;
            }
            union
        }
    };

    let label = node
        .label
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let value = node
        .value
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);

    Some(PhysicalNode {
        id: node.id.clone(),
        bounds,
        z_order,
        role,
        label,
        value,
        interactive: node.interactive || is_interactive_role(role),
        focused: node.focused,
        occluded: false,
        source: NodeSource::Accessibility,
        confidence: 1.0,
        children,
    })
}

/// Live OS accessibility [`SceneProvider`].
#[derive(Clone, Debug)]
pub struct OsAccessibilityProvider {
    viewport: Option<Rect>,
    max_depth: usize,
    max_nodes: usize,
    probe_timeout: Duration,
}

impl Default for OsAccessibilityProvider {
    fn default() -> Self {
        Self {
            viewport: None,
            max_depth: DEFAULT_MAX_DEPTH,
            max_nodes: DEFAULT_MAX_NODES,
            probe_timeout: DEFAULT_PROBE_TIMEOUT,
        }
    }
}

impl OsAccessibilityProvider {
    /// Creates a provider with default traversal limits.
    pub fn new() -> Self {
        Self::default()
    }

    /// Constrains captured scenes to a known physical display `viewport`.
    pub fn with_viewport(mut self, viewport: Rect) -> Self {
        self.viewport = Some(viewport);
        self
    }

    /// Overrides the maximum accessibility tree recursion depth.
    pub fn with_max_depth(mut self, max_depth: usize) -> Self {
        self.max_depth = max_depth;
        self
    }

    /// Overrides the maximum number of accessibility nodes visited per capture.
    pub fn with_max_nodes(mut self, max_nodes: usize) -> Self {
        self.max_nodes = max_nodes;
        self
    }

    /// Overrides the D-Bus/platform probe timeout.
    pub fn with_probe_timeout(mut self, timeout: Duration) -> Self {
        self.probe_timeout = timeout;
        self
    }
}

#[async_trait]
impl SceneProvider for OsAccessibilityProvider {
    async fn capture_scene(&self, console: Option<&str>) -> Option<PhysicalScene> {
        capture_platform_scene(self, console).await
    }
}

#[cfg(target_os = "linux")]
async fn capture_platform_scene(
    provider: &OsAccessibilityProvider,
    _console: Option<&str>,
) -> Option<PhysicalScene> {
    let viewport = provider.viewport;
    let max_depth = provider.max_depth;
    let max_nodes = provider.max_nodes;

    match tokio::time::timeout(
        provider.probe_timeout,
        linux_atspi::capture_atspi_scene(viewport, max_depth, max_nodes),
    )
    .await
    {
        Ok(scene) => scene,
        Err(_) => {
            tracing::debug!("AT-SPI2 accessibility probe timed out");
            None
        }
    }
}

#[cfg(windows)]
async fn capture_platform_scene(
    _provider: &OsAccessibilityProvider,
    _console: Option<&str>,
) -> Option<PhysicalScene> {
    // Windows UI Automation (UIA) backend placeholder; returns None cleanly
    // until COM UIA tree traversal is wired.
    None
}

#[cfg(target_os = "macos")]
async fn capture_platform_scene(
    _provider: &OsAccessibilityProvider,
    _console: Option<&str>,
) -> Option<PhysicalScene> {
    // macOS NSAccessibility (AXUIElement) backend placeholder; returns None
    // cleanly until ApplicationServices traversal is wired.
    None
}

#[cfg(not(any(target_os = "linux", windows, target_os = "macos")))]
async fn capture_platform_scene(
    _provider: &OsAccessibilityProvider,
    _console: Option<&str>,
) -> Option<PhysicalScene> {
    None
}

#[cfg(target_os = "linux")]
mod linux_atspi {
    use std::collections::HashSet;

    use ozma_display_ir::scene::{PhysicalScene, Rect};
    use zbus::zvariant::OwnedObjectPath;

    use super::{a11y_tree_to_scene, A11yNode};

    const A11Y_BUS_DEST: &str = "org.a11y.Bus";
    const A11Y_BUS_PATH: &str = "/org/a11y/bus";
    const A11Y_BUS_IFACE: &str = "org.a11y.Bus";

    const ATSPI_REGISTRY_DEST: &str = "org.a11y.atspi.Registry";
    const ATSPI_ROOT_PATH: &str = "/org/a11y/atspi/accessible/root";
    const ATSPI_ACCESSIBLE_IFACE: &str = "org.a11y.atspi.Accessible";
    const ATSPI_COMPONENT_IFACE: &str = "org.a11y.atspi.Component";

    // AT-SPI2 coordinate type: screen coordinates.
    const ATSPI_COORD_TYPE_SCREEN: u32 = 0;

    // AT-SPI2 StateType bit indices in word 0 of GetState().
    const ATSPI_STATE_FOCUSABLE: u32 = 13;
    const ATSPI_STATE_FOCUSED: u32 = 14;
    const ATSPI_STATE_SENSITIVE: u32 = 23;
    const ATSPI_STATE_SHOWING: u32 = 25;
    const ATSPI_STATE_VISIBLE: u32 = 30;

    fn has_state(states: &[u32], bit: u32) -> bool {
        let word = (bit / 32) as usize;
        let offset = bit % 32;
        states
            .get(word)
            .is_some_and(|w| (w & (1u32 << offset)) != 0)
    }

    async fn connect_atspi_bus() -> Option<zbus::Connection> {
        if let Ok(addr) = std::env::var("AT_SPI_BUS_ADDRESS") {
            let trimmed = addr.trim();
            if !trimmed.is_empty() {
                if let Ok(builder) = zbus::connection::Builder::address(trimmed) {
                    if let Ok(conn) = builder.build().await {
                        return Some(conn);
                    }
                }
            }
        }

        let session = zbus::Connection::session().await.ok()?;
        let bus_proxy = zbus::Proxy::new(&session, A11Y_BUS_DEST, A11Y_BUS_PATH, A11Y_BUS_IFACE)
            .await
            .ok()?;
        let address: String = bus_proxy.call("GetAddress", &()).await.ok()?;
        let trimmed = address.trim();
        if trimmed.is_empty() {
            return None;
        }
        zbus::connection::Builder::address(trimmed)
            .ok()?
            .build()
            .await
            .ok()
    }

    pub(super) async fn capture_atspi_scene(
        viewport: Option<Rect>,
        max_depth: usize,
        max_nodes: usize,
    ) -> Option<PhysicalScene> {
        let conn = connect_atspi_bus().await?;
        let root_proxy = zbus::Proxy::new(
            &conn,
            ATSPI_REGISTRY_DEST,
            ATSPI_ROOT_PATH,
            ATSPI_ACCESSIBLE_IFACE,
        )
        .await
        .ok()?;

        let children: Vec<(String, OwnedObjectPath)> =
            root_proxy.call("GetChildren", &()).await.ok()?;
        if children.is_empty() {
            return None;
        }

        let mut remaining = max_nodes;
        let mut visited = HashSet::new();
        let mut roots = Vec::new();

        for (bus_name, path) in children {
            if remaining == 0 {
                break;
            }
            if let Some(node) = walk_accessible(
                &conn,
                &bus_name,
                path.as_str(),
                0,
                max_depth,
                &mut remaining,
                &mut visited,
            )
            .await
            {
                roots.push(node);
            }
        }

        a11y_tree_to_scene(&roots, viewport)
    }

    fn walk_accessible<'a>(
        conn: &'a zbus::Connection,
        bus_name: &'a str,
        object_path: &'a str,
        depth: usize,
        max_depth: usize,
        remaining: &'a mut usize,
        visited: &'a mut HashSet<(String, String)>,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Option<A11yNode>> + Send + 'a>> {
        Box::pin(async move {
            if depth > max_depth || *remaining == 0 || bus_name.is_empty() || object_path.is_empty()
            {
                return None;
            }
            if !visited.insert((bus_name.to_owned(), object_path.to_owned())) {
                return None;
            }
            *remaining = remaining.saturating_sub(1);

            let accessible = zbus::Proxy::new(conn, bus_name, object_path, ATSPI_ACCESSIBLE_IFACE)
                .await
                .ok()?;

            let states: Vec<u32> = accessible.call("GetState", &()).await.unwrap_or_default();
            if depth >= 2
                && !states.is_empty()
                && !has_state(&states, ATSPI_STATE_VISIBLE)
                && !has_state(&states, ATSPI_STATE_SHOWING)
            {
                return None;
            }

            let role_name: String = accessible
                .call("GetRoleName", &())
                .await
                .unwrap_or_else(|_| "unknown".to_owned());
            let label: Option<String> = accessible.get_property("Name").await.ok();

            let extents: (i32, i32, i32, i32) =
                match zbus::Proxy::new(conn, bus_name, object_path, ATSPI_COMPONENT_IFACE).await {
                    Ok(component) => component
                        .call("GetExtents", &(ATSPI_COORD_TYPE_SCREEN,))
                        .await
                        .unwrap_or((0, 0, 0, 0)),
                    Err(_) => (0, 0, 0, 0),
                };

            let child_refs: Vec<(String, OwnedObjectPath)> = accessible
                .call("GetChildren", &())
                .await
                .unwrap_or_default();
            let mut children = Vec::new();
            for (child_bus, child_path) in child_refs {
                if *remaining == 0 {
                    break;
                }
                if let Some(child) = walk_accessible(
                    conn,
                    &child_bus,
                    child_path.as_str(),
                    depth + 1,
                    max_depth,
                    remaining,
                    visited,
                )
                .await
                {
                    children.push(child);
                }
            }

            Some(A11yNode {
                id: format!("{bus_name}:{object_path}"),
                role_name,
                label,
                value: None,
                bounds: extents,
                focused: has_state(&states, ATSPI_STATE_FOCUSED),
                interactive: has_state(&states, ATSPI_STATE_FOCUSABLE)
                    && has_state(&states, ATSPI_STATE_SENSITIVE),
                children,
            })
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn node(
        id: &str,
        role_name: &str,
        bounds: (i32, i32, i32, i32),
        children: Vec<A11yNode>,
    ) -> A11yNode {
        A11yNode {
            id: id.to_owned(),
            role_name: role_name.to_owned(),
            label: Some(id.to_owned()),
            value: None,
            bounds,
            focused: false,
            interactive: false,
            children,
        }
    }

    #[test]
    fn maps_atspi_roles_consistently() {
        assert_eq!(map_atspi_role("frame"), NodeRole::Window);
        assert_eq!(map_atspi_role("Window"), NodeRole::Window);
        assert_eq!(map_atspi_role("dialog"), NodeRole::Dialog);
        assert_eq!(map_atspi_role("alert"), NodeRole::Dialog);
        assert_eq!(map_atspi_role("tool bar"), NodeRole::Toolbar);
        assert_eq!(map_atspi_role("menu-bar"), NodeRole::Toolbar);
        assert_eq!(map_atspi_role("popup_menu"), NodeRole::Menu);
        assert_eq!(map_atspi_role("table row"), NodeRole::Row);
        assert_eq!(map_atspi_role("table column header"), NodeRole::Column);
        assert_eq!(map_atspi_role("table"), NodeRole::Table);
        assert_eq!(map_atspi_role("push button"), NodeRole::Button);
        assert_eq!(map_atspi_role("check box"), NodeRole::Button);
        assert_eq!(map_atspi_role("text"), NodeRole::Input);
        assert_eq!(map_atspi_role("password text"), NodeRole::Input);
        assert_eq!(map_atspi_role("link"), NodeRole::Link);
        assert_eq!(map_atspi_role("label"), NodeRole::Text);
        assert_eq!(map_atspi_role("image"), NodeRole::Image);
        assert_eq!(map_atspi_role("video"), NodeRole::Media);
        assert_eq!(map_atspi_role("panel"), NodeRole::Container);
        assert_eq!(map_atspi_role("custom-widget"), NodeRole::Unknown);
    }

    #[test]
    fn converts_tree_to_physical_scene_with_accessibility_source() {
        let mut btn = node("submit", "push button", (120, 200, 90, 32), vec![]);
        btn.focused = true;

        let mut input = node("email", "entry", (120, 140, 220, 36), vec![]);
        input.value = Some("user@example.com".to_owned());

        let win = node("main-win", "frame", (100, 100, 400, 300), vec![input, btn]);

        let scene = a11y_tree_to_scene(&[win], Some(Rect::new(0, 0, 1920, 1080)))
            .expect("expected valid PhysicalScene");

        assert_eq!(scene.viewport, Rect::new(0, 0, 1920, 1080));
        assert_eq!(scene.nodes.len(), 1);
        let root = &scene.nodes[0];
        assert_eq!(root.role, NodeRole::Window);
        assert_eq!(root.source, NodeSource::Accessibility);
        assert_eq!(root.bounds, Rect::new(100, 100, 400, 300));
        assert_eq!(root.children.len(), 2);

        let email = &root.children[0];
        assert_eq!(email.role, NodeRole::Input);
        assert!(email.interactive);
        assert_eq!(email.value.as_deref(), Some("user@example.com"));
        assert_eq!(email.source, NodeSource::Accessibility);

        let submit = &root.children[1];
        assert_eq!(submit.role, NodeRole::Button);
        assert!(submit.interactive);
        assert!(submit.focused);
        assert_eq!(submit.source, NodeSource::Accessibility);
    }

    #[test]
    fn z_order_stacks_later_windows_and_marks_occluded_nodes() {
        let bg_btn = node("bg-btn", "push button", (150, 150, 100, 40), vec![]);
        let bg_win = node("bg-win", "frame", (100, 100, 500, 400), vec![bg_btn]);

        let fg_dlg = node("fg-dlg", "dialog", (100, 100, 500, 400), vec![]);

        let scene = a11y_tree_to_scene(&[bg_win, fg_dlg], None).expect("scene");
        assert_eq!(scene.nodes.len(), 2);

        let first = &scene.nodes[0];
        let second = &scene.nodes[1];

        assert!(second.z_order > first.z_order);
        assert!(second.z_order > first.children[0].z_order);
        assert!(first.occluded, "background window should be occluded");
        assert!(
            first.children[0].occluded,
            "background child button should be occluded by foreground dialog"
        );
        assert!(!second.occluded, "foreground dialog must remain visible");
    }

    #[test]
    fn skips_empty_leaf_extents_and_clips_to_viewport() {
        let empty = node("empty", "label", (10, 10, 0, 20), vec![]);
        let offscreen = node("offscreen", "push button", (2000, 2000, 80, 30), vec![]);
        let partial = node("partial", "push button", (950, 50, 100, 40), vec![]);
        let win = node(
            "win",
            "frame",
            (0, 0, 1100, 800),
            vec![empty, offscreen, partial],
        );

        let scene =
            a11y_tree_to_scene(&[win], Some(Rect::new(0, 0, 1000, 600))).expect("clipped scene");
        assert_eq!(scene.nodes[0].bounds, Rect::new(0, 0, 1000, 600));
        assert_eq!(scene.nodes[0].children.len(), 1);
        assert_eq!(scene.nodes[0].children[0].id, "partial");
        assert_eq!(
            scene.nodes[0].children[0].bounds,
            Rect::new(950, 50, 50, 40)
        );
    }

    #[tokio::test]
    async fn headless_capture_scene_returns_none_cleanly() {
        // Point AT_SPI_BUS_ADDRESS at an invalid/unreachable address so the
        // test never depends on a desktop session or hangs in CI.
        let prev = std::env::var_os("AT_SPI_BUS_ADDRESS");
        std::env::set_var(
            "AT_SPI_BUS_ADDRESS",
            "unix:path=/nonexistent/ozma-atspi.sock",
        );

        let provider =
            OsAccessibilityProvider::new().with_probe_timeout(Duration::from_millis(250));
        let scene = provider.capture_scene(None).await;
        assert!(scene.is_none());

        match prev {
            Some(val) => std::env::set_var("AT_SPI_BUS_ADDRESS", val),
            None => std::env::remove_var("AT_SPI_BUS_ADDRESS"),
        }
    }
}
