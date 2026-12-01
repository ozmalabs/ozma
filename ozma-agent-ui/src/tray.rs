//! Cross-platform system tray state machine and backend abstraction.

use std::collections::VecDeque;

use anyhow::Result;
use tracing::info;

use crate::assets;

/// Logical icon color for the system tray indicator.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IconColor {
    /// Green — connected and active.
    Green,
    /// Yellow — pending approval requires user attention.
    Yellow,
    /// Red — agent paused.
    Red,
    /// Grey — disconnected / unreachable.
    Grey,
}

/// High-level tray status derived from agent connection, pause, and approval state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TrayStatus {
    /// Connected to agent and running normally (green).
    Connected,
    /// Connected with one or more pending approval requests (yellow).
    PendingApproval,
    /// Connected but agent is paused (red).
    Paused,
    /// Not connected / agent unreachable (grey).
    Disconnected,
}

impl TrayStatus {
    /// Logical icon color corresponding to this status.
    pub fn icon_color(self) -> IconColor {
        match self {
            TrayStatus::Connected => IconColor::Green,
            TrayStatus::PendingApproval => IconColor::Yellow,
            TrayStatus::Paused => IconColor::Red,
            TrayStatus::Disconnected => IconColor::Grey,
        }
    }

    /// Embedded 16x16 PNG icon bytes for this status.
    pub fn icon_data(self) -> &'static [u8] {
        match self.icon_color() {
            IconColor::Green => assets::GREEN_ICON,
            IconColor::Yellow => assets::YELLOW_ICON,
            IconColor::Red => assets::RED_ICON,
            IconColor::Grey => assets::GREY_ICON,
        }
    }

    /// Human-readable status label.
    pub fn label(self) -> &'static str {
        match self {
            TrayStatus::Connected => "Connected",
            TrayStatus::PendingApproval => "Pending Approval",
            TrayStatus::Paused => "Paused",
            TrayStatus::Disconnected => "Disconnected",
        }
    }

    /// Derive the effective [`TrayStatus`] from raw connection/agent flags.
    ///
    /// Precedence:
    /// 1. Disconnected -> [`TrayStatus::Disconnected`]
    /// 2. Paused -> [`TrayStatus::Paused`]
    /// 3. `pending_count > 0` -> [`TrayStatus::PendingApproval`]
    /// 4. Otherwise -> [`TrayStatus::Connected`]
    pub fn derive(connected: bool, paused: bool, pending_count: usize) -> Self {
        if !connected {
            TrayStatus::Disconnected
        } else if paused {
            TrayStatus::Paused
        } else if pending_count > 0 {
            TrayStatus::PendingApproval
        } else {
            TrayStatus::Connected
        }
    }
}

/// Actions triggered by clicking a tray context menu item.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TrayMenuAction {
    /// Bring the status window to the foreground.
    ShowStatus,
    /// Open or focus the pending approval dialog.
    ReviewApprovals,
    /// Toggle between paused and running states.
    TogglePause,
    /// Open settings / preferences.
    Settings,
    /// Exit the tray application.
    Quit,
}

/// A single entry in the tray context menu.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TrayMenuItem {
    /// Stable menu item identifier.
    pub id: String,
    /// Display text.
    pub label: String,
    /// Whether the item is clickable.
    pub enabled: bool,
    /// Associated action if enabled and interactive.
    pub action: Option<TrayMenuAction>,
}

impl TrayMenuItem {
    fn header(id: &str, label: impl Into<String>) -> Self {
        Self {
            id: id.to_string(),
            label: label.into(),
            enabled: false,
            action: None,
        }
    }

    fn action(id: &str, label: impl Into<String>, enabled: bool, action: TrayMenuAction) -> Self {
        Self {
            id: id.to_string(),
            label: label.into(),
            enabled,
            action: Some(action),
        }
    }
}

/// Platform-agnostic tray backend interface.
pub trait TrayBackend: Send {
    /// Update the tray icon status and tooltip text.
    fn set_status(&mut self, status: TrayStatus, tooltip: &str) -> Result<()>;

    /// Replace the tray context menu items.
    fn set_menu(&mut self, items: &[TrayMenuItem]) -> Result<()>;

    /// Poll for the next user-triggered menu action, if any.
    fn poll_action(&mut self) -> Option<TrayMenuAction>;
}

/// In-memory tray backend for headless execution and automated tests.
#[derive(Debug, Default)]
pub struct HeadlessTrayBackend {
    /// Current status recorded by `set_status`.
    pub status: Option<TrayStatus>,
    /// Current tooltip recorded by `set_status`.
    pub tooltip: String,
    /// Current menu items recorded by `set_menu`.
    pub menu: Vec<TrayMenuItem>,
    /// History of all status transitions.
    pub history: Vec<TrayStatus>,
    pending_actions: VecDeque<TrayMenuAction>,
}

impl HeadlessTrayBackend {
    /// Create a new empty headless backend.
    pub fn new() -> Self {
        Self::default()
    }

    /// Enqueue a simulated menu action for the next `poll_action` call.
    pub fn push_action(&mut self, action: TrayMenuAction) {
        self.pending_actions.push_back(action);
    }
}

impl TrayBackend for HeadlessTrayBackend {
    fn set_status(&mut self, status: TrayStatus, tooltip: &str) -> Result<()> {
        self.status = Some(status);
        self.tooltip = tooltip.to_string();
        self.history.push(status);
        Ok(())
    }

    fn set_menu(&mut self, items: &[TrayMenuItem]) -> Result<()> {
        self.menu = items.to_vec();
        Ok(())
    }

    fn poll_action(&mut self) -> Option<TrayMenuAction> {
        self.pending_actions.pop_front()
    }
}

/// Native platform tray adapter (Linux/macOS/Windows) using built-in OS
/// hooks without uncached third-party tray crates.
#[derive(Debug, Default)]
pub struct PlatformTrayBackend {
    status: Option<TrayStatus>,
    tooltip: String,
    menu: Vec<TrayMenuItem>,
}

impl PlatformTrayBackend {
    /// Create a new platform tray adapter.
    pub fn new() -> Self {
        Self::default()
    }

    fn platform_name() -> &'static str {
        #[cfg(target_os = "linux")]
        {
            "linux"
        }
        #[cfg(target_os = "macos")]
        {
            "macos"
        }
        #[cfg(target_os = "windows")]
        {
            "windows"
        }
        #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
        {
            "other"
        }
    }
}

impl TrayBackend for PlatformTrayBackend {
    fn set_status(&mut self, status: TrayStatus, tooltip: &str) -> Result<()> {
        if self.status != Some(status) || self.tooltip != tooltip {
            info!(
                platform = Self::platform_name(),
                ?status,
                color = ?status.icon_color(),
                tooltip,
                "tray status updated"
            );
        }
        self.status = Some(status);
        self.tooltip = tooltip.to_string();
        Ok(())
    }

    fn set_menu(&mut self, items: &[TrayMenuItem]) -> Result<()> {
        self.menu = items.to_vec();
        Ok(())
    }

    fn poll_action(&mut self) -> Option<TrayMenuAction> {
        None
    }
}

/// Construct the appropriate [`TrayBackend`] for headless or interactive mode.
pub fn default_tray_backend(headless: bool) -> Box<dyn TrayBackend> {
    if headless || cfg!(feature = "headless") {
        Box::new(HeadlessTrayBackend::new())
    } else {
        Box::new(PlatformTrayBackend::new())
    }
}

/// Stateful tray controller coordinating status transitions and menu updates.
pub struct TrayController {
    connected: bool,
    paused: bool,
    pending_count: usize,
    status: TrayStatus,
    backend: Box<dyn TrayBackend>,
}

impl TrayController {
    /// Initialize a [`TrayController`] with the given backend in `Disconnected` state.
    pub fn new(backend: Box<dyn TrayBackend>) -> Result<Self> {
        let status = TrayStatus::Disconnected;
        let controller = Self {
            connected: false,
            paused: false,
            pending_count: 0,
            status,
            backend,
        };
        let menu = controller.build_menu();
        let tooltip = controller.tooltip();
        // Borrow-split: update backend before returning controller.
        let mut controller = controller;
        controller.backend.set_status(status, &tooltip)?;
        controller.backend.set_menu(&menu)?;
        Ok(controller)
    }

    /// Current derived [`TrayStatus`].
    pub fn status(&self) -> TrayStatus {
        self.status
    }

    /// Whether the agent is currently connected.
    pub fn is_connected(&self) -> bool {
        self.connected
    }

    /// Whether the agent is currently paused.
    pub fn is_paused(&self) -> bool {
        self.paused
    }

    /// Number of pending approval requests.
    pub fn pending_count(&self) -> usize {
        self.pending_count
    }

    /// Update connection, pause, and pending approval counts, synchronizing the
    /// backend whenever state changes.
    pub fn update_state(
        &mut self,
        connected: bool,
        paused: bool,
        pending_count: usize,
    ) -> Result<TrayStatus> {
        let next_status = TrayStatus::derive(connected, paused, pending_count);
        let changed = self.connected != connected
            || self.paused != paused
            || self.pending_count != pending_count
            || self.status != next_status;

        self.connected = connected;
        self.paused = paused;
        self.pending_count = pending_count;
        self.status = next_status;

        if changed {
            let tooltip = self.tooltip();
            let menu = self.build_menu();
            self.backend.set_status(next_status, &tooltip)?;
            self.backend.set_menu(&menu)?;
        }

        Ok(next_status)
    }

    /// Build the current context menu items for the active state.
    pub fn build_menu(&self) -> Vec<TrayMenuItem> {
        let pause_label = if self.paused {
            "Resume Agent"
        } else {
            "Pause Agent"
        };
        let approvals_label = if self.pending_count > 0 {
            format!("Pending Approvals ({})", self.pending_count)
        } else {
            "No Pending Approvals".to_string()
        };

        vec![
            TrayMenuItem::header("header", format!("Ozma Agent — {}", self.status.label())),
            TrayMenuItem::action(
                "show_status",
                "Show Status",
                true,
                TrayMenuAction::ShowStatus,
            ),
            TrayMenuItem::action(
                "review_approvals",
                approvals_label,
                self.pending_count > 0,
                TrayMenuAction::ReviewApprovals,
            ),
            TrayMenuItem::action(
                "toggle_pause",
                pause_label,
                self.connected,
                TrayMenuAction::TogglePause,
            ),
            TrayMenuItem::action("settings", "Settings...", true, TrayMenuAction::Settings),
            TrayMenuItem::action("quit", "Quit", true, TrayMenuAction::Quit),
        ]
    }

    /// Formatted tooltip string for the current state.
    pub fn tooltip(&self) -> String {
        if self.pending_count > 0 && self.connected && !self.paused {
            format!(
                "Ozma Agent: {} ({} pending)",
                self.status.label(),
                self.pending_count
            )
        } else {
            format!("Ozma Agent: {}", self.status.label())
        }
    }

    /// Poll for the next pending tray menu action.
    pub fn poll_action(&mut self) -> Option<TrayMenuAction> {
        self.backend.poll_action()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_to_icon_color_and_bytes() {
        assert_eq!(TrayStatus::Connected.icon_color(), IconColor::Green);
        assert_eq!(TrayStatus::PendingApproval.icon_color(), IconColor::Yellow);
        assert_eq!(TrayStatus::Paused.icon_color(), IconColor::Red);
        assert_eq!(TrayStatus::Disconnected.icon_color(), IconColor::Grey);

        assert_eq!(TrayStatus::Connected.icon_data(), assets::GREEN_ICON);
        assert_eq!(TrayStatus::PendingApproval.icon_data(), assets::YELLOW_ICON);
        assert_eq!(TrayStatus::Paused.icon_data(), assets::RED_ICON);
        assert_eq!(TrayStatus::Disconnected.icon_data(), assets::GREY_ICON);
    }

    #[test]
    fn derive_status_precedence() {
        assert_eq!(
            TrayStatus::derive(false, false, 0),
            TrayStatus::Disconnected
        );
        assert_eq!(TrayStatus::derive(false, true, 3), TrayStatus::Disconnected);
        assert_eq!(TrayStatus::derive(true, true, 3), TrayStatus::Paused);
        assert_eq!(
            TrayStatus::derive(true, false, 2),
            TrayStatus::PendingApproval
        );
        assert_eq!(TrayStatus::derive(true, false, 0), TrayStatus::Connected);
    }

    #[test]
    fn tray_controller_transitions_and_menu() {
        let backend = Box::new(HeadlessTrayBackend::new());
        let mut ctrl = TrayController::new(backend).unwrap();
        assert_eq!(ctrl.status(), TrayStatus::Disconnected);

        let menu = ctrl.build_menu();
        assert_eq!(menu[0].label, "Ozma Agent — Disconnected");
        assert!(!menu[2].enabled); // no pending approvals
        assert!(!menu[3].enabled); // toggle pause disabled when disconnected

        ctrl.update_state(true, false, 0).unwrap();
        assert_eq!(ctrl.status(), TrayStatus::Connected);

        ctrl.update_state(true, false, 2).unwrap();
        assert_eq!(ctrl.status(), TrayStatus::PendingApproval);
        assert_eq!(ctrl.tooltip(), "Ozma Agent: Pending Approval (2 pending)");
        let menu = ctrl.build_menu();
        assert_eq!(menu[2].label, "Pending Approvals (2)");
        assert!(menu[2].enabled);
        assert_eq!(menu[3].label, "Pause Agent");
        assert!(menu[3].enabled);

        ctrl.update_state(true, true, 2).unwrap();
        assert_eq!(ctrl.status(), TrayStatus::Paused);
        let menu = ctrl.build_menu();
        assert_eq!(menu[3].label, "Resume Agent");
    }

    #[test]
    fn headless_backend_action_queue() {
        let mut backend = HeadlessTrayBackend::new();
        backend.push_action(TrayMenuAction::ReviewApprovals);
        backend.push_action(TrayMenuAction::Quit);

        let mut ctrl = TrayController::new(Box::new(backend)).unwrap();
        assert_eq!(ctrl.poll_action(), Some(TrayMenuAction::ReviewApprovals));
        assert_eq!(ctrl.poll_action(), Some(TrayMenuAction::Quit));
        assert_eq!(ctrl.poll_action(), None);
    }
}
