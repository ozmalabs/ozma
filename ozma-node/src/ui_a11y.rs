// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Native OS accessibility [`SceneProvider`] implementation.
//!
//! Captures live UI trees from the host desktop accessibility bus and converts
//! them into [`PhysicalScene`] snapshots tagged with [`NodeSource::Accessibility`]:
//! - **Linux**: queries `org.a11y.Bus` / `org.a11y.atspi.Accessible` &
//!   `org.a11y.atspi.Component` over D-Bus (`zbus`), returning `None` gracefully
//!   when no session or accessibility bus is available (e.g. headless CI).
//! - **Windows**: queries `IUIAutomation` (`CUIAutomation` / `ControlViewWalker`)
//!   over COM, returning `None` gracefully when COM/UIA or a desktop session is
//!   unavailable.
//! - **macOS**: enumerates on-screen windows via `CGWindowListCopyWindowInfo` and
//!   traverses `AXUIElement` trees when Accessibility trust is granted, falling
//!   back to top-level window bounds or returning `None` cleanly in headless CI.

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
    provider: &OsAccessibilityProvider,
    _console: Option<&str>,
) -> Option<PhysicalScene> {
    let viewport = provider.viewport;
    let max_depth = provider.max_depth;
    let max_nodes = provider.max_nodes;

    let probe = tokio::task::spawn_blocking(move || {
        windows_uia::capture_uia_scene(viewport, max_depth, max_nodes)
    });

    match tokio::time::timeout(provider.probe_timeout, probe).await {
        Ok(Ok(scene)) => scene,
        Ok(Err(err)) => {
            tracing::debug!("Windows UIA accessibility probe task failed: {err}");
            None
        }
        Err(_) => {
            tracing::debug!("Windows UIA accessibility probe timed out");
            None
        }
    }
}

#[cfg(target_os = "macos")]
async fn capture_platform_scene(
    provider: &OsAccessibilityProvider,
    _console: Option<&str>,
) -> Option<PhysicalScene> {
    let viewport = provider.viewport;
    let max_depth = provider.max_depth;
    let max_nodes = provider.max_nodes;

    let probe = tokio::task::spawn_blocking(move || {
        macos_ax::capture_ax_scene(viewport, max_depth, max_nodes)
    });

    match tokio::time::timeout(provider.probe_timeout, probe).await {
        Ok(Ok(scene)) => scene,
        Ok(Err(err)) => {
            tracing::debug!("macOS accessibility probe task failed: {err}");
            None
        }
        Err(_) => {
            tracing::debug!("macOS accessibility probe timed out");
            None
        }
    }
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

#[cfg(windows)]
mod windows_uia {
    use ozma_display_ir::scene::{PhysicalScene, Rect};
    use windows::Win32::Foundation::RPC_E_CHANGED_MODE;
    use windows::Win32::System::Com::{
        CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_INPROC_SERVER,
        COINIT_MULTITHREADED,
    };
    use windows::Win32::UI::Accessibility::{
        CUIAutomation, IUIAutomation, IUIAutomationElement, IUIAutomationTreeWalker,
        IUIAutomationValuePattern, UIA_AppBarControlTypeId, UIA_ButtonControlTypeId,
        UIA_CheckBoxControlTypeId, UIA_ComboBoxControlTypeId, UIA_DataGridControlTypeId,
        UIA_DataItemControlTypeId, UIA_DocumentControlTypeId, UIA_EditControlTypeId,
        UIA_GroupControlTypeId, UIA_HeaderControlTypeId, UIA_HeaderItemControlTypeId,
        UIA_HyperlinkControlTypeId, UIA_ImageControlTypeId, UIA_ListControlTypeId,
        UIA_ListItemControlTypeId, UIA_MenuBarControlTypeId, UIA_MenuControlTypeId,
        UIA_MenuItemControlTypeId, UIA_PaneControlTypeId, UIA_RadioButtonControlTypeId,
        UIA_ScrollBarControlTypeId, UIA_SliderControlTypeId, UIA_SpinnerControlTypeId,
        UIA_SplitButtonControlTypeId, UIA_StatusBarControlTypeId, UIA_TabControlTypeId,
        UIA_TabItemControlTypeId, UIA_TableControlTypeId, UIA_TextControlTypeId,
        UIA_ToolBarControlTypeId, UIA_TreeControlTypeId, UIA_TreeItemControlTypeId,
        UIA_ValuePatternId, UIA_WindowControlTypeId, UIA_CONTROLTYPE_ID,
    };

    use super::{a11y_tree_to_scene, A11yNode};

    struct ComGuard {
        should_uninit: bool,
    }

    impl ComGuard {
        fn init() -> Option<Self> {
            let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
            if hr.is_ok() {
                Some(Self {
                    should_uninit: true,
                })
            } else if hr == RPC_E_CHANGED_MODE {
                Some(Self {
                    should_uninit: false,
                })
            } else {
                None
            }
        }
    }

    impl Drop for ComGuard {
        fn drop(&mut self) {
            if self.should_uninit {
                unsafe { CoUninitialize() };
            }
        }
    }

    fn map_uia_control_type(control_type: UIA_CONTROLTYPE_ID) -> &'static str {
        match control_type {
            UIA_WindowControlTypeId => "window",
            UIA_PaneControlTypeId
            | UIA_GroupControlTypeId
            | UIA_TabControlTypeId
            | UIA_TabItemControlTypeId => "panel",
            UIA_ToolBarControlTypeId | UIA_AppBarControlTypeId => "tool bar",
            UIA_StatusBarControlTypeId => "status bar",
            UIA_MenuBarControlTypeId => "menu bar",
            UIA_MenuControlTypeId => "menu",
            UIA_ButtonControlTypeId | UIA_SplitButtonControlTypeId => "push button",
            UIA_CheckBoxControlTypeId => "check box",
            UIA_RadioButtonControlTypeId => "radio button",
            UIA_MenuItemControlTypeId => "menu item",
            UIA_ComboBoxControlTypeId => "combo box",
            UIA_SliderControlTypeId => "slider",
            UIA_SpinnerControlTypeId => "spin button",
            UIA_ScrollBarControlTypeId => "scroll bar",
            UIA_EditControlTypeId | UIA_DocumentControlTypeId => "text",
            UIA_HyperlinkControlTypeId => "link",
            UIA_TextControlTypeId | UIA_HeaderControlTypeId => "label",
            UIA_ImageControlTypeId => "image",
            UIA_TableControlTypeId
            | UIA_TreeControlTypeId
            | UIA_ListControlTypeId
            | UIA_DataGridControlTypeId => "table",
            UIA_ListItemControlTypeId | UIA_TreeItemControlTypeId | UIA_DataItemControlTypeId => {
                "list item"
            }
            UIA_HeaderItemControlTypeId => "table column header",
            _ => "unknown",
        }
    }

    pub(super) fn capture_uia_scene(
        viewport: Option<Rect>,
        max_depth: usize,
        max_nodes: usize,
    ) -> Option<PhysicalScene> {
        let _com = ComGuard::init()?;
        let automation: IUIAutomation =
            unsafe { CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER) }.ok()?;
        let root = unsafe { automation.GetRootElement() }.ok()?;
        let walker = unsafe { automation.ControlViewWalker() }.ok()?;

        let mut remaining = max_nodes;
        let mut roots = Vec::new();
        let mut current = unsafe { walker.GetFirstChildElement(&root) }.ok();
        let mut index = 0usize;

        while let Some(element) = current {
            if remaining == 0 {
                break;
            }
            let path = format!("uia:{index}");
            if let Some(node) = walk_element(&walker, &element, &path, 0, max_depth, &mut remaining)
            {
                roots.push(node);
            }
            index = index.saturating_add(1);
            current = unsafe { walker.GetNextSiblingElement(&element) }.ok();
        }

        a11y_tree_to_scene(&roots, viewport)
    }

    fn walk_element(
        walker: &IUIAutomationTreeWalker,
        element: &IUIAutomationElement,
        fallback_id: &str,
        depth: usize,
        max_depth: usize,
        remaining: &mut usize,
    ) -> Option<A11yNode> {
        if depth > max_depth || *remaining == 0 {
            return None;
        }
        *remaining = remaining.saturating_sub(1);

        if depth >= 2
            && unsafe { element.CurrentIsOffscreen() }
                .ok()
                .is_some_and(|offscreen| offscreen.as_bool())
        {
            return None;
        }

        let control_type = unsafe { element.CurrentControlType() }.ok()?;
        let role_name = map_uia_control_type(control_type).to_owned();
        let label = unsafe { element.CurrentName() }
            .ok()
            .map(|b| b.to_string())
            .filter(|s| !s.trim().is_empty());

        let automation_id = unsafe { element.CurrentAutomationId() }
            .ok()
            .map(|b| b.to_string())
            .filter(|s| !s.trim().is_empty());

        let rect = unsafe { element.CurrentBoundingRectangle() }.ok()?;
        let bounds = (
            rect.left,
            rect.top,
            rect.right.saturating_sub(rect.left),
            rect.bottom.saturating_sub(rect.top),
        );

        let focused = unsafe { element.CurrentHasKeyboardFocus() }
            .ok()
            .is_some_and(|b| b.as_bool());
        let interactive = unsafe { element.CurrentIsKeyboardFocusable() }
            .ok()
            .is_some_and(|b| b.as_bool());

        let value =
            unsafe { element.GetCurrentPatternAs::<IUIAutomationValuePattern>(UIA_ValuePatternId) }
                .ok()
                .and_then(|pattern| unsafe { pattern.CurrentValue() }.ok())
                .map(|b| b.to_string())
                .filter(|s| !s.trim().is_empty());

        let mut children = Vec::new();
        if depth < max_depth && *remaining > 0 {
            let mut child_opt = unsafe { walker.GetFirstChildElement(element) }.ok();
            let mut idx = 0usize;
            while let Some(child) = child_opt {
                if *remaining == 0 {
                    break;
                }
                let child_path = format!("{fallback_id}/{idx}");
                if let Some(node) =
                    walk_element(walker, &child, &child_path, depth + 1, max_depth, remaining)
                {
                    children.push(node);
                }
                idx = idx.saturating_add(1);
                child_opt = unsafe { walker.GetNextSiblingElement(&child) }.ok();
            }
        }

        Some(A11yNode {
            id: automation_id.unwrap_or_else(|| fallback_id.to_owned()),
            role_name,
            label,
            value,
            bounds,
            focused,
            interactive,
            children,
        })
    }
}

#[cfg(target_os = "macos")]
mod macos_ax {
    use std::collections::HashSet;
    use std::ffi::c_void;

    use core_foundation::array::{CFArray, CFArrayRef};
    use core_foundation::base::{CFRelease, CFType, CFTypeRef, TCFType};
    use core_foundation::boolean::CFBoolean;
    use core_foundation::dictionary::{CFDictionary, CFDictionaryRef};
    use core_foundation::number::CFNumber;
    use core_foundation::string::CFString;
    use core_graphics::geometry::{CGPoint, CGRect, CGSize};
    use core_graphics::window::{
        copy_window_info, kCGNullWindowID, kCGWindowListExcludeDesktopElements,
        kCGWindowListOptionOnScreenOnly,
    };
    use ozma_display_ir::scene::{PhysicalScene, Rect};

    use super::{a11y_tree_to_scene, A11yNode};

    type AXUIElementRef = *const c_void;
    type AXValueRef = *const c_void;
    type AXError = i32;

    const K_AX_ERROR_SUCCESS: AXError = 0;
    const K_AX_VALUE_CGPOINT_TYPE: u32 = 1;
    const K_AX_VALUE_CGSIZE_TYPE: u32 = 2;

    #[link(name = "ApplicationServices", kind = "framework")]
    extern "C" {
        fn AXIsProcessTrusted() -> bool;
        fn AXUIElementCreateApplication(pid: i32) -> AXUIElementRef;
        fn AXUIElementCopyAttributeValue(
            element: AXUIElementRef,
            attribute: core_foundation::string::CFStringRef,
            value: *mut CFTypeRef,
        ) -> AXError;
        fn AXValueGetValue(value: AXValueRef, the_type: u32, value_ptr: *mut c_void) -> bool;
    }

    struct AxElement(AXUIElementRef);

    impl Drop for AxElement {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe { CFRelease(self.0) };
            }
        }
    }

    fn copy_ax_attr(element: AXUIElementRef, attr: &str) -> Option<CFType> {
        let key = CFString::new(attr);
        let mut value: CFTypeRef = std::ptr::null();
        let err = unsafe {
            AXUIElementCopyAttributeValue(element, key.as_concrete_TypeRef(), &mut value)
        };
        if err != K_AX_ERROR_SUCCESS || value.is_null() {
            return None;
        }
        Some(unsafe { CFType::wrap_under_create_rule(value) })
    }

    fn copy_ax_string(element: AXUIElementRef, attr: &str) -> Option<String> {
        copy_ax_attr(element, attr)?
            .downcast::<CFString>()
            .map(|s| s.to_string())
            .filter(|s| !s.trim().is_empty())
    }

    fn copy_ax_bool(element: AXUIElementRef, attr: &str) -> bool {
        copy_ax_attr(element, attr)
            .and_then(|v| v.downcast::<CFBoolean>())
            .is_some_and(bool::from)
    }

    fn copy_ax_bounds(element: AXUIElementRef) -> (i32, i32, i32, i32) {
        let mut pos = CGPoint::new(0.0, 0.0);
        let mut size = CGSize::new(0.0, 0.0);
        let Some(pos_val) = copy_ax_attr(element, "AXPosition") else {
            return (0, 0, 0, 0);
        };
        let Some(size_val) = copy_ax_attr(element, "AXSize") else {
            return (0, 0, 0, 0);
        };
        let got_pos = unsafe {
            AXValueGetValue(
                pos_val.as_CFTypeRef(),
                K_AX_VALUE_CGPOINT_TYPE,
                (&mut pos as *mut CGPoint).cast(),
            )
        };
        let got_size = unsafe {
            AXValueGetValue(
                size_val.as_CFTypeRef(),
                K_AX_VALUE_CGSIZE_TYPE,
                (&mut size as *mut CGSize).cast(),
            )
        };
        if !got_pos || !got_size {
            return (0, 0, 0, 0);
        }
        (
            pos.x.round() as i32,
            pos.y.round() as i32,
            size.width.round() as i32,
            size.height.round() as i32,
        )
    }

    fn map_ax_role(role: &str) -> &'static str {
        match role {
            "AXWindow" => "window",
            "AXSheet" | "AXDialog" => "dialog",
            "AXToolbar" => "tool bar",
            "AXMenuBar" => "menu bar",
            "AXMenu" => "menu",
            "AXMenuItem" | "AXMenuBarItem" => "menu item",
            "AXButton" | "AXPopUpButton" => "push button",
            "AXCheckBox" => "check box",
            "AXRadioButton" => "radio button",
            "AXComboBox" => "combo box",
            "AXSlider" => "slider",
            "AXIncrementor" => "spin button",
            "AXScrollBar" => "scroll bar",
            "AXTextField" | "AXTextArea" => "text",
            "AXLink" => "link",
            "AXStaticText" | "AXHeading" => "label",
            "AXImage" => "image",
            "AXTable" | "AXOutline" | "AXList" => "table",
            "AXRow" => "table row",
            "AXColumn" => "table column header",
            "AXGroup" | "AXScrollArea" | "AXSplitGroup" | "AXTabGroup" | "AXApplication" => "panel",
            _ => "unknown",
        }
    }

    fn dict_string(dict: &CFDictionary<CFString, CFType>, key: &str) -> Option<String> {
        let cf_key = CFString::new(key);
        dict.find(&cf_key)
            .and_then(|v| v.downcast::<CFString>())
            .map(|s| s.to_string())
            .filter(|s| !s.trim().is_empty())
    }

    fn dict_i32(dict: &CFDictionary<CFString, CFType>, key: &str) -> Option<i32> {
        let cf_key = CFString::new(key);
        dict.find(&cf_key)
            .and_then(|v| v.downcast::<CFNumber>())
            .and_then(|n| n.to_i32())
    }

    fn dict_bounds(dict: &CFDictionary<CFString, CFType>) -> Option<(i32, i32, i32, i32)> {
        let cf_key = CFString::new("kCGWindowBounds");
        let raw = dict.find(&cf_key)?;
        let bounds_dict: CFDictionary<CFString, CFType> =
            unsafe { CFDictionary::wrap_under_get_rule(raw.as_CFTypeRef() as CFDictionaryRef) };
        let rect = CGRect::from_dict_representation(&bounds_dict.to_untyped())?;
        Some((
            rect.origin.x.round() as i32,
            rect.origin.y.round() as i32,
            rect.size.width.round() as i32,
            rect.size.height.round() as i32,
        ))
    }

    pub(super) fn capture_ax_scene(
        viewport: Option<Rect>,
        max_depth: usize,
        max_nodes: usize,
    ) -> Option<PhysicalScene> {
        let window_array = copy_window_info(
            kCGWindowListOptionOnScreenOnly | kCGWindowListExcludeDesktopElements,
            kCGNullWindowID,
        )?;
        let count = window_array.len();
        if count == 0 {
            return None;
        }

        // CGWindowListCopyWindowInfo returns front-to-back order; reverse to
        // build painter's order (background -> foreground) for a11y_tree_to_scene.
        let mut window_dicts = Vec::with_capacity(count as usize);
        for idx in (0..count).rev() {
            let ptr = *window_array.get(idx)?;
            if ptr.is_null() {
                continue;
            }
            let dict: CFDictionary<CFString, CFType> =
                unsafe { CFDictionary::wrap_under_get_rule(ptr as CFDictionaryRef) };
            // Skip non-normal layers (e.g. desktop wallpaper / menubar overlays).
            if dict_i32(&dict, "kCGWindowLayer").unwrap_or(0) != 0 {
                continue;
            }
            window_dicts.push(dict);
        }

        if window_dicts.is_empty() {
            return None;
        }

        let trusted = unsafe { AXIsProcessTrusted() };
        let mut remaining = max_nodes;
        let mut roots = Vec::new();

        if trusted {
            let mut seen_pids = HashSet::new();
            for (idx, dict) in window_dicts.iter().enumerate() {
                if remaining == 0 {
                    break;
                }
                let Some(pid) = dict_i32(dict, "kCGWindowOwnerPID") else {
                    continue;
                };
                if !seen_pids.insert(pid) {
                    continue;
                }
                let app_ref = unsafe { AXUIElementCreateApplication(pid) };
                if app_ref.is_null() {
                    continue;
                }
                let app = AxElement(app_ref);
                if let Some(node) = walk_ax_element(
                    app.0,
                    &format!("ax:{pid}:{idx}"),
                    0,
                    max_depth,
                    &mut remaining,
                ) {
                    roots.push(node);
                }
            }
        }

        if roots.is_empty() {
            for (idx, dict) in window_dicts.iter().enumerate() {
                if remaining == 0 {
                    break;
                }
                let Some(bounds) = dict_bounds(dict) else {
                    continue;
                };
                let title = dict_string(dict, "kCGWindowName")
                    .or_else(|| dict_string(dict, "kCGWindowOwnerName"));
                let win_id = dict_i32(dict, "kCGWindowNumber").unwrap_or(idx as i32);
                remaining = remaining.saturating_sub(1);
                roots.push(A11yNode {
                    id: format!("cgwindow:{win_id}"),
                    role_name: "window".to_owned(),
                    label: title,
                    value: None,
                    bounds,
                    focused: false,
                    interactive: false,
                    children: Vec::new(),
                });
            }
        }

        a11y_tree_to_scene(&roots, viewport)
    }

    fn walk_ax_element(
        element: AXUIElementRef,
        fallback_id: &str,
        depth: usize,
        max_depth: usize,
        remaining: &mut usize,
    ) -> Option<A11yNode> {
        if element.is_null() || depth > max_depth || *remaining == 0 {
            return None;
        }
        *remaining = remaining.saturating_sub(1);

        let raw_role = copy_ax_string(element, "AXRole").unwrap_or_default();
        let role_name = map_ax_role(&raw_role).to_owned();
        let label = copy_ax_string(element, "AXTitle")
            .or_else(|| copy_ax_string(element, "AXDescription"))
            .or_else(|| copy_ax_string(element, "AXRoleDescription"));
        let value = copy_ax_string(element, "AXValue");
        let bounds = copy_ax_bounds(element);
        let focused = copy_ax_bool(element, "AXFocused");

        let mut children = Vec::new();
        if depth < max_depth && *remaining > 0 {
            if let Some(cf_children) = copy_ax_attr(element, "AXChildren") {
                if let Some(array) = cf_children.downcast::<CFArray>() {
                    for idx in 0..array.len() {
                        if *remaining == 0 {
                            break;
                        }
                        if let Some(child_ptr) = array.get(idx) {
                            let child_ref = *child_ptr as AXUIElementRef;
                            if let Some(child) = walk_ax_element(
                                child_ref,
                                &format!("{fallback_id}/{idx}"),
                                depth + 1,
                                max_depth,
                                remaining,
                            ) {
                                children.push(child);
                            }
                        }
                    }
                }
            }
        }

        Some(A11yNode {
            id: copy_ax_string(element, "AXIdentifier").unwrap_or_else(|| fallback_id.to_owned()),
            role_name,
            label,
            value,
            bounds,
            focused,
            interactive: focused,
            children,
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
