//! Application state, approval dialog state machine, and `eframe::App` UI.

use std::collections::HashSet;
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::Result;
use eframe::egui;
use tracing::{error, info, warn};

use crate::client::{AgentStatus, ApprovalRequest, OzmaClient};
use crate::notifications::{
    default_notification_backend, NotificationBackend, NotificationUrgency, OsNotification,
};
use crate::tray::{default_tray_backend, TrayController, TrayMenuAction, TrayStatus};

const APP_NAME: &str = "ozma-agent-ui";

/// User decision on a pending approval request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ApprovalDecision {
    /// Approve this single request.
    Approve,
    /// Deny this request.
    Deny,
    /// Approve and remember an always-allow rule.
    AlwaysAllow,
}

/// Configuration for [`OzmaApp`].
#[derive(Clone, Debug)]
pub struct UiConfig {
    /// Base URL of the local `ozma-agent` HTTP API.
    pub agent_url: String,
    /// Optional bearer token for authenticated agent APIs.
    pub bearer_token: Option<String>,
    /// Background polling interval in seconds.
    pub poll_interval_secs: u64,
    /// Run without native tray/notification side effects.
    pub headless: bool,
}

impl Default for UiConfig {
    fn default() -> Self {
        Self {
            agent_url: "http://localhost:7381".to_string(),
            bearer_token: None,
            poll_interval_secs: 5,
            headless: false,
        }
    }
}

/// Pure state machine managing the pending approval queue and modal dialog.
#[derive(Debug, Default)]
pub struct ApprovalDialogState {
    /// Current pending approval requests.
    pub pending: Vec<ApprovalRequest>,
    /// Currently focused approval request ID.
    pub selected_id: Option<String>,
    /// IDs already seen (to avoid duplicate OS notifications).
    seen_ids: HashSet<String>,
    /// Optional reason entered when denying a request.
    pub deny_reason: String,
    /// Whether the approval modal dialog is currently visible.
    pub show_modal: bool,
    /// Last user-visible action banner.
    pub last_banner: Option<String>,
}

impl ApprovalDialogState {
    /// Create a new empty dialog state.
    pub fn new() -> Self {
        Self::default()
    }

    /// Replace the pending approval list and return any newly observed requests.
    pub fn ingest_pending(&mut self, approvals: Vec<ApprovalRequest>) -> Vec<ApprovalRequest> {
        let mut newly_arrived = Vec::new();
        for req in &approvals {
            if self.seen_ids.insert(req.id.clone()) {
                newly_arrived.push(req.clone());
            }
        }

        let current_ids: HashSet<String> = approvals.iter().map(|r| r.id.clone()).collect();
        self.seen_ids.retain(|id| current_ids.contains(id));

        self.pending = approvals;

        if let Some(selected) = &self.selected_id {
            if !self.pending.iter().any(|r| &r.id == selected) {
                self.selected_id = self.pending.first().map(|r| r.id.clone());
            }
        } else {
            self.selected_id = self.pending.first().map(|r| r.id.clone());
        }

        if !newly_arrived.is_empty() {
            self.show_modal = true;
        } else if self.pending.is_empty() {
            self.show_modal = false;
        }

        newly_arrived
    }

    /// Return the currently selected approval request, if any.
    pub fn current(&self) -> Option<&ApprovalRequest> {
        let id = self.selected_id.as_deref()?;
        self.pending.iter().find(|r| r.id == id)
    }

    /// Focus a specific approval request by ID and open the modal.
    pub fn select(&mut self, id: &str) {
        if self.pending.iter().any(|r| r.id == id) {
            self.selected_id = Some(id.to_string());
            self.show_modal = true;
        }
    }

    /// Open the modal for the first pending approval, if any.
    pub fn open_if_pending(&mut self) {
        if !self.pending.is_empty() {
            if self.selected_id.is_none() {
                self.selected_id = self.pending.first().map(|r| r.id.clone());
            }
            self.show_modal = true;
        }
    }

    /// Apply a decision to the currently selected approval request, removing it
    /// from the queue and advancing selection to the next pending request.
    pub fn decide_current(
        &mut self,
        decision: ApprovalDecision,
    ) -> Option<(String, ApprovalDecision, Option<String>)> {
        let id = self.selected_id.take()?;
        let pos = self.pending.iter().position(|r| r.id == id)?;
        self.pending.remove(pos);

        let reason = if decision == ApprovalDecision::Deny && !self.deny_reason.trim().is_empty() {
            Some(self.deny_reason.trim().to_string())
        } else {
            None
        };
        self.deny_reason.clear();

        self.selected_id = self.pending.first().map(|r| r.id.clone());
        self.show_modal = !self.pending.is_empty();

        Some((id, decision, reason))
    }
}

/// Asynchronous results delivered from background tasks to [`OzmaApp`].
#[derive(Debug)]
pub enum UiEvent {
    /// Result of polling agent status and pending approvals.
    Polled {
        status: Result<AgentStatus, String>,
        approvals: Result<Vec<ApprovalRequest>, String>,
    },
    /// Result of a user-initiated control or approval request.
    ActionCompleted(Result<String, String>),
}

/// Main Ozma Agent Manager application.
pub struct OzmaApp {
    config: UiConfig,
    client: OzmaClient,
    runtime: Arc<tokio::runtime::Runtime>,
    tray: TrayController,
    notifications: Arc<dyn NotificationBackend>,
    dialog: ApprovalDialogState,
    agent_status: Option<AgentStatus>,
    connected: bool,
    paused: bool,
    last_error: Option<String>,
    autostart_enabled: bool,
    show_settings: bool,
    poll_in_flight: bool,
    last_poll_at: Option<Instant>,
    rx: Receiver<UiEvent>,
    tx: Sender<UiEvent>,
}

impl OzmaApp {
    /// Create a new [`OzmaApp`] with platform-appropriate backends.
    pub fn new(config: UiConfig) -> Result<Self> {
        let tray = TrayController::new(default_tray_backend(config.headless))?;
        let notifications = default_notification_backend(config.headless);
        Self::with_backends(config, tray, notifications)
    }

    /// Create a new [`OzmaApp`] with explicitly injected tray & notification backends.
    pub fn with_backends(
        config: UiConfig,
        tray: TrayController,
        notifications: Arc<dyn NotificationBackend>,
    ) -> Result<Self> {
        let runtime = Arc::new(
            tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .enable_all()
                .build()?,
        );
        let client = OzmaClient::new(config.agent_url.clone(), config.bearer_token.clone());
        let autostart_enabled = notifications
            .is_autostart_enabled(APP_NAME)
            .unwrap_or(false);
        let (tx, rx) = mpsc::channel();

        Ok(Self {
            config,
            client,
            runtime,
            tray,
            notifications,
            dialog: ApprovalDialogState::new(),
            agent_status: None,
            connected: false,
            paused: false,
            last_error: None,
            autostart_enabled,
            show_settings: false,
            poll_in_flight: false,
            last_poll_at: None,
            rx,
            tx,
        })
    }

    /// Current derived tray status.
    pub fn tray_status(&self) -> TrayStatus {
        self.tray.status()
    }

    /// Reference to the approval dialog state machine.
    pub fn dialog(&self) -> &ApprovalDialogState {
        &self.dialog
    }

    /// Mutable reference to the approval dialog state machine.
    pub fn dialog_mut(&mut self) -> &mut ApprovalDialogState {
        &mut self.dialog
    }

    /// Trigger an asynchronous poll of agent status and pending approvals.
    pub fn trigger_poll(&mut self) {
        if self.poll_in_flight {
            return;
        }
        self.poll_in_flight = true;
        self.last_poll_at = Some(Instant::now());

        let client = self.client.clone();
        let tx = self.tx.clone();
        self.runtime.spawn(async move {
            let status = client.get_status().await.map_err(|e| e.to_string());
            let approvals = if status.is_ok() {
                client.pending_approvals().await.map_err(|e| e.to_string())
            } else {
                Ok(Vec::new())
            };
            let _ = tx.send(UiEvent::Polled { status, approvals });
        });
    }

    /// Dispatch a decision for the currently active approval request.
    pub fn submit_decision(&mut self, decision: ApprovalDecision) {
        let Some((id, decision, reason)) = self.dialog.decide_current(decision) else {
            return;
        };
        let client = self.client.clone();
        let tx = self.tx.clone();
        self.runtime.spawn(async move {
            let res = match decision {
                ApprovalDecision::Approve => {
                    client.approve(&id).await.map(|_| format!("Approved {id}"))
                }
                ApprovalDecision::Deny => client
                    .deny(&id, reason.as_deref())
                    .await
                    .map(|_| format!("Denied {id}")),
                ApprovalDecision::AlwaysAllow => client
                    .always_allow(&id)
                    .await
                    .map(|_| format!("Always-allowed {id}")),
            };
            let _ = tx.send(UiEvent::ActionCompleted(res.map_err(|e| e.to_string())));
        });
        let _ = self
            .tray
            .update_state(self.connected, self.paused, self.dialog.pending.len());
    }

    /// Toggle pause/resume on the connected agent.
    pub fn toggle_pause(&mut self) {
        let currently_paused = self.paused;
        let client = self.client.clone();
        let tx = self.tx.clone();
        self.runtime.spawn(async move {
            let res = if currently_paused {
                client.resume().await.map(|_| "Agent resumed".to_string())
            } else {
                client.pause().await.map(|_| "Agent paused".to_string())
            };
            let _ = tx.send(UiEvent::ActionCompleted(res.map_err(|e| e.to_string())));
        });
    }

    /// Toggle login autostart registration.
    pub fn set_autostart(&mut self, enable: bool) {
        let res = if enable {
            std::env::current_exe()
                .map_err(anyhow::Error::from)
                .and_then(|exe| self.notifications.register_autostart(APP_NAME, &exe))
        } else {
            self.notifications.unregister_autostart(APP_NAME)
        };

        match res {
            Ok(()) => {
                self.autostart_enabled = enable;
                self.last_error = None;
            }
            Err(err) => {
                self.last_error = Some(format!("Autostart update failed: {err}"));
            }
        }
    }

    /// Process queued [`UiEvent`]s and tray menu actions. Returns `true` if the
    /// application should exit.
    pub fn process_events(&mut self) -> bool {
        let mut should_quit = false;

        while let Ok(ev) = self.rx.try_recv() {
            match ev {
                UiEvent::Polled { status, approvals } => {
                    self.poll_in_flight = false;
                    match status {
                        Ok(st) => {
                            self.connected = true;
                            self.paused = st.is_paused();
                            self.agent_status = Some(st);
                            self.last_error = None;
                        }
                        Err(err) => {
                            self.connected = false;
                            self.paused = false;
                            self.agent_status = None;
                            self.last_error = Some(err);
                        }
                    }

                    if let Ok(list) = approvals {
                        let new_reqs = self.dialog.ingest_pending(list);
                        for req in new_reqs {
                            let title = format!("Ozma Approval Required: {}", req.action);
                            let body = if req.description.is_empty() {
                                format!("Requester: {}", req.requester)
                            } else {
                                format!("{}: {}", req.requester, req.description)
                            };
                            let notif =
                                OsNotification::new(title, body, NotificationUrgency::Critical);
                            if let Err(err) = self.notifications.send(&notif) {
                                warn!(error = %err, "failed to send approval notification");
                            }
                        }
                    }

                    if let Err(err) = self.tray.update_state(
                        self.connected,
                        self.paused,
                        self.dialog.pending.len(),
                    ) {
                        error!(error = %err, "failed to update tray state");
                    }
                }
                UiEvent::ActionCompleted(res) => match res {
                    Ok(msg) => {
                        info!("{msg}");
                        self.dialog.last_banner = Some(msg);
                        self.last_error = None;
                        self.trigger_poll();
                    }
                    Err(err) => {
                        self.last_error = Some(err);
                    }
                },
            }
        }

        while let Some(action) = self.tray.poll_action() {
            match action {
                TrayMenuAction::ShowStatus => {
                    self.show_settings = false;
                }
                TrayMenuAction::ReviewApprovals => {
                    self.dialog.open_if_pending();
                }
                TrayMenuAction::TogglePause => {
                    if self.connected {
                        self.toggle_pause();
                    }
                }
                TrayMenuAction::Settings => {
                    self.show_settings = !self.show_settings;
                }
                TrayMenuAction::Quit => {
                    should_quit = true;
                }
            }
        }

        should_quit
    }

    fn status_color(status: TrayStatus) -> egui::Color32 {
        match status {
            TrayStatus::Connected => egui::Color32::from_rgb(46, 160, 67),
            TrayStatus::PendingApproval => egui::Color32::from_rgb(210, 153, 34),
            TrayStatus::Paused => egui::Color32::from_rgb(218, 54, 51),
            TrayStatus::Disconnected => egui::Color32::from_rgb(139, 148, 158),
        }
    }
}

impl eframe::App for OzmaApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        let should_poll = match self.last_poll_at {
            None => true,
            Some(at) => at.elapsed() >= Duration::from_secs(self.config.poll_interval_secs.max(1)),
        };
        if should_poll {
            self.trigger_poll();
        }

        if self.process_events() {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            return;
        }

        ctx.request_repaint_after(Duration::from_millis(500));

        egui::CentralPanel::default().show(ctx, |ui| {
            ui.heading("Ozma Agent Manager");
            ui.label(format!("Agent URL: {}", self.client.base_url()));
            ui.separator();

            let tray_status = self.tray.status();
            ui.horizontal(|ui| {
                let (rect, _) =
                    ui.allocate_exact_size(egui::vec2(12.0, 12.0), egui::Sense::hover());
                ui.painter()
                    .circle_filled(rect.center(), 6.0, Self::status_color(tray_status));
                ui.strong(format!("Status: {}", tray_status.label()));
                if let Some(st) = &self.agent_status {
                    ui.label(format!("(v{})", st.version));
                }
            });

            if let Some(banner) = &self.dialog.last_banner {
                ui.colored_label(egui::Color32::from_rgb(46, 160, 67), banner);
            }
            if let Some(err) = &self.last_error {
                ui.colored_label(egui::Color32::from_rgb(218, 54, 51), err);
            }

            ui.separator();

            ui.horizontal(|ui| {
                if ui.button("Refresh").clicked() {
                    self.trigger_poll();
                }

                let pause_label = if self.paused {
                    "Resume Agent"
                } else {
                    "Pause Agent"
                };
                if ui
                    .add_enabled(self.connected, egui::Button::new(pause_label))
                    .clicked()
                {
                    self.toggle_pause();
                }

                if ui.button("Settings").clicked() {
                    self.show_settings = !self.show_settings;
                }

                if ui.button("Quit").clicked() {
                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                }
            });

            ui.separator();
            ui.heading(format!("Pending Approvals ({})", self.dialog.pending.len()));

            if self.dialog.pending.is_empty() {
                ui.label("No pending approval requests.");
            } else {
                let items: Vec<(String, String, String)> = self
                    .dialog
                    .pending
                    .iter()
                    .map(|r| (r.id.clone(), r.requester.clone(), r.action.clone()))
                    .collect();
                for (id, requester, action) in items {
                    ui.horizontal(|ui| {
                        ui.label(format!("{requester} — {action} ({id})"));
                        if ui.button("Review").clicked() {
                            self.dialog.select(&id);
                        }
                    });
                }
            }
        });

        if self.dialog.show_modal {
            if let Some(req) = self.dialog.current().cloned() {
                egui::Window::new("Approval Required")
                    .collapsible(false)
                    .resizable(false)
                    .anchor(egui::Align2::CENTER_CENTER, egui::vec2(0.0, 0.0))
                    .show(ctx, |ui| {
                        ui.strong(format!("Requester: {}", req.requester));
                        ui.label(format!("Action: {}", req.action));
                        if !req.description.is_empty() {
                            ui.label(format!("Details: {}", req.description));
                        }
                        if let Some(secs) = req.duration_secs {
                            ui.label(format!("Duration: {}s", secs));
                        }
                        ui.small(format!("Request ID: {}", req.id));
                        ui.separator();

                        ui.horizontal(|ui| {
                            ui.label("Deny reason (optional):");
                            ui.text_edit_singleline(&mut self.dialog.deny_reason);
                        });

                        ui.separator();
                        ui.horizontal(|ui| {
                            if ui.button("Approve").clicked() {
                                self.submit_decision(ApprovalDecision::Approve);
                            }
                            if ui.button("Always Allow").clicked() {
                                self.submit_decision(ApprovalDecision::AlwaysAllow);
                            }
                            if ui.button("Deny").clicked() {
                                self.submit_decision(ApprovalDecision::Deny);
                            }
                            if ui.button("Later").clicked() {
                                self.dialog.show_modal = false;
                            }
                        });
                    });
            }
        }

        if self.show_settings {
            let mut open = self.show_settings;
            egui::Window::new("Settings")
                .open(&mut open)
                .resizable(false)
                .show(ctx, |ui| {
                    ui.label(format!("Agent URL: {}", self.config.agent_url));
                    ui.label(format!(
                        "Poll interval: {}s",
                        self.config.poll_interval_secs
                    ));
                    let mut autostart = self.autostart_enabled;
                    if ui.checkbox(&mut autostart, "Launch at login").changed() {
                        self.set_autostart(autostart);
                    }
                });
            self.show_settings = open;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::notifications::FakeNotificationBackend;
    use crate::tray::HeadlessTrayBackend;

    fn sample_approval(id: &str) -> ApprovalRequest {
        ApprovalRequest {
            id: id.to_string(),
            requester: "peer-alpha".to_string(),
            action: "remote_input".to_string(),
            description: "Allow keyboard & mouse control".to_string(),
            duration_secs: Some(300),
            created_at: None,
        }
    }

    #[test]
    fn approval_dialog_state_machine_lifecycle() {
        let mut state = ApprovalDialogState::new();
        assert!(state.current().is_none());
        assert!(!state.show_modal);

        let added = state.ingest_pending(vec![sample_approval("req-1"), sample_approval("req-2")]);
        assert_eq!(added.len(), 2);
        assert!(state.show_modal);
        assert_eq!(state.current().unwrap().id, "req-1");

        // Re-ingesting the same items should not report newly arrived items.
        let added_again =
            state.ingest_pending(vec![sample_approval("req-1"), sample_approval("req-2")]);
        assert!(added_again.is_empty());

        // Deny first item with reason -> advances to req-2.
        state.deny_reason = "not now".to_string();
        let decided = state.decide_current(ApprovalDecision::Deny).unwrap();
        assert_eq!(
            decided,
            (
                "req-1".to_string(),
                ApprovalDecision::Deny,
                Some("not now".to_string())
            )
        );
        assert_eq!(state.current().unwrap().id, "req-2");
        assert!(state.show_modal);

        // Approve second item -> queue empty, modal closes.
        let decided2 = state.decide_current(ApprovalDecision::Approve).unwrap();
        assert_eq!(
            decided2,
            ("req-2".to_string(), ApprovalDecision::Approve, None)
        );
        assert!(state.current().is_none());
        assert!(!state.show_modal);
    }

    #[test]
    fn ozma_app_processes_polled_events_and_notifies() {
        let notif_backend = Arc::new(FakeNotificationBackend::new());
        let tray = TrayController::new(Box::new(HeadlessTrayBackend::new())).unwrap();
        let config = UiConfig {
            headless: true,
            ..Default::default()
        };

        let mut app = OzmaApp::with_backends(config, tray, notif_backend.clone()).unwrap();
        assert_eq!(app.tray_status(), TrayStatus::Disconnected);

        app.tx
            .send(UiEvent::Polled {
                status: Ok(AgentStatus {
                    status: "running".to_string(),
                    version: "0.1.0".to_string(),
                    paused: false,
                    node_id: Some("node-1".to_string()),
                    pending_approvals: 1,
                }),
                approvals: Ok(vec![sample_approval("req-42")]),
            })
            .unwrap();

        assert!(!app.process_events());
        assert_eq!(app.tray_status(), TrayStatus::PendingApproval);
        assert_eq!(notif_backend.sent_notifications().len(), 1);
        assert!(app.dialog().show_modal);
    }
}
