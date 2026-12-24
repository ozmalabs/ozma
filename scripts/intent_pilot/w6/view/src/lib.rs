//! Interactive W6 channel view core.
//!
//! The core is independent of GTK. It reuses the shared `intent-pilot` library
//! for request construction, package checks, bounded session state and response
//! decoding, and the existing `intent-pilot-view` renderer for scroll anchors.
//! The GTK front-end in `gtk.rs` only paints a `UiModel` and reports which
//! control actually took focus. `main.rs` owns the stdin protocol and the
//! request/preemption epochs.

use std::collections::HashSet;

use intent_pilot::model::{parse_events, parse_history, Snapshot};
use intent_pilot::package::{
    load_package, RequestParams, SitePackage, OP_EVENTS_POLL, OP_HISTORY_OLDER, OP_HISTORY_OPEN,
};
use intent_pilot::state::Session;
use intent_pilot::transport::{Fetcher, HttpFetcher, RequestTarget, MAX_BODY_BYTES};
use intent_pilot::Mode;
use intent_pilot_view::Renderer as AnchorRenderer;
use serde::Serialize;
use serde_json::Value;

/// Anchor viewport height. The W6 fixture has at most four rows, so the whole
/// channel fits while anchor semantics match the existing Rust renderer.
pub const VIEW_HEIGHT: usize = 2;

/// Protocol focus value for the browser-like "no control focused" state. In
/// the GTK window this is a real focus on the focusable body container, not a
/// button; GTK reports that container as focused to AT-SPI.
pub const FOCUS_BODY: &str = "body";

pub const WINDOW_TITLE: &str = "Ozma W6 Channel View";

// Accessible names shared with the W6 fixture page (index.html).
pub const NAME_CHANNEL_A: &str = "Channel a";
pub const NAME_CHANNEL_B: &str = "Channel b";
pub const NAME_EVENTS: &str = "Apply events";
pub const NAME_OLDER: &str = "Load older";
pub const NAME_MESSAGES: &str = "Messages";
pub const NAME_HANDOFF: &str = "Open full site";
pub const NAME_DISABLE: &str = "Disable native view";
pub const NAME_RESTORE: &str = "Restore native view";
pub const NAME_QUIT: &str = "Quit";
pub const NAME_HEADING: &str = "Demo channels";
pub const NAME_NAV: &str = "Channels and actions";
pub const NAME_MAIN: &str = "Channel history";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Action {
    A,
    B,
    Older,
    Events,
    Disable,
    Handoff,
    Restore,
    Quit,
}

impl Action {
    pub fn is_preempt(self) -> bool {
        matches!(self, Action::Disable | Action::Handoff | Action::Quit)
    }
}

/// Parse one stdin protocol line. Only `{"action":"..."}` is accepted.
pub fn parse_action(line: &str) -> Result<Action, String> {
    let value: Value =
        serde_json::from_str(line).map_err(|error| format!("invalid JSON action: {error}"))?;
    let object = value
        .as_object()
        .ok_or_else(|| "action line must be a JSON object".to_string())?;
    for key in object.keys() {
        if key != "action" {
            return Err(format!("unknown action field `{key}`"));
        }
    }
    let name = object
        .get("action")
        .and_then(Value::as_str)
        .ok_or_else(|| "action must be a string".to_string())?;
    match name {
        "a" => Ok(Action::A),
        "b" => Ok(Action::B),
        "older" => Ok(Action::Older),
        "events" => Ok(Action::Events),
        "disable" => Ok(Action::Disable),
        "handoff" => Ok(Action::Handoff),
        "restore" => Ok(Action::Restore),
        "quit" => Ok(Action::Quit),
        other => Err(format!("unknown action `{other}`")),
    }
}

/// One flushed reply line. Field order matches the documented protocol.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Reply {
    pub ok: bool,
    pub snapshot: Option<Snapshot>,
    pub focus: String,
    pub anchor: Option<u64>,
    pub handoff: bool,
    pub error: Option<String>,
}

impl Reply {
    pub fn error(message: impl Into<String>, focus: String, handoff: bool) -> Self {
        Self {
            ok: false,
            snapshot: None,
            focus,
            anchor: None,
            handoff,
            error: Some(message.into()),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InterruptReason {
    Disabled,
    Handoff,
    Quit,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PendingOp {
    Open { channel: String },
    Restore { channel: String },
    Older { channel: String, cursor: String },
    Events { channel: String, after: u64 },
}

/// Everything needed to run one bounded loopback read off the UI thread.
#[derive(Debug, Clone)]
pub struct RequestSpec {
    pub port: u16,
    pub target: RequestTarget,
    pub op: PendingOp,
    pub response_op: Option<&'static str>,
    pub max_body: usize,
}

/// Execute the loopback request described by `spec`. Runs on a helper thread
/// so a preempting disable/handoff/quit never waits for a delayed server.
pub fn fetch_request(spec: &RequestSpec) -> Result<Value, String> {
    let mut fetcher =
        HttpFetcher::new(spec.port, spec.max_body).map_err(|error| error.to_string())?;
    fetcher
        .fetch(&spec.target)
        .map_err(|error| error.to_string())
}

#[derive(Debug, Clone)]
pub struct UiModel {
    pub mode: &'static str,
    pub heading: &'static str,
    pub status: String,
    pub active: Option<String>,
    pub loaded: bool,
    pub rows: Vec<intent_pilot_view::Row>,
    pub anchor: Option<u64>,
    pub next: Option<String>,
    pub busy: bool,
    pub handed_off: bool,
    pub disabled: bool,
    pub desired_focus: String,
    pub scroll_top: usize,
}

#[derive(Debug)]
pub enum Step {
    /// No request required. `update_ui` is false for pure error replies that
    /// must not move focus or repaint state.
    Ready {
        reply: Reply,
        update_ui: bool,
    },
    Fetch(RequestSpec),
}

pub struct Engine {
    pub mode: Mode,
    pub port: u16,
    package: Option<SitePackage>,
    session: Session,
    renderer: AnchorRenderer,
    active: Option<String>,
    loaded_channels: HashSet<String>,
    last_channel: Option<String>,
    last_snapshot: Option<Snapshot>,
    all_rows: Vec<intent_pilot_view::Row>,
    anchor: Option<u64>,
    frame_top: usize,
    status: String,
    focus: String,
    busy: bool,
    handed_off: bool,
    disabled: bool,
}

impl Engine {
    pub fn new(mode: Mode, port: u16) -> Result<Self, String> {
        if port == 0 {
            return Err("port must be between 1 and 65535".into());
        }
        let package = if mode == Mode::Package {
            Some(load_package().map_err(|error| error.to_string())?)
        } else {
            None
        };
        let session = Self::make_session(package.as_ref())?;
        let renderer = AnchorRenderer::new(VIEW_HEIGHT)?;
        Ok(Self {
            mode,
            port,
            package,
            session,
            renderer,
            active: None,
            loaded_channels: HashSet::new(),
            last_channel: None,
            last_snapshot: None,
            all_rows: Vec::new(),
            anchor: None,
            frame_top: 0,
            status: "Ready. Select a channel.".into(),
            focus: FOCUS_BODY.into(),
            busy: false,
            handed_off: false,
            disabled: false,
        })
    }

    fn make_session(package: Option<&SitePackage>) -> Result<Session, String> {
        match package {
            Some(package) => {
                Session::with_limits(package.limits()).map_err(|error| error.to_string())
            }
            None => Ok(Session::default()),
        }
    }

    fn max_body(&self) -> usize {
        self.package
            .as_ref()
            .map_or(MAX_BODY_BYTES, |package| package.guards.max_response_bytes)
    }

    fn reset_state(&mut self) -> Result<(), String> {
        self.session = Self::make_session(self.package.as_ref())?;
        self.renderer = AnchorRenderer::new(VIEW_HEIGHT)?;
        self.active = None;
        self.loaded_channels.clear();
        self.last_snapshot = None;
        self.all_rows.clear();
        self.anchor = None;
        self.frame_top = 0;
        self.busy = false;
        Ok(())
    }

    pub fn handoff_flag(&self) -> bool {
        self.handed_off || self.disabled
    }

    pub fn current_snapshot(&self) -> Option<Snapshot> {
        self.last_snapshot.clone()
    }

    pub fn current_anchor(&self) -> Option<u64> {
        self.anchor
    }

    pub fn current_focus(&self) -> String {
        self.effective_focus()
    }

    fn effective_focus(&self) -> String {
        if self.handoff_flag() {
            NAME_RESTORE.into()
        } else if self.busy {
            // Async button activation disables the controls while the request
            // is in flight, so the real browser moves focus to the body. The
            // native window similarly rests focus on its body container.
            FOCUS_BODY.into()
        } else {
            self.focus.clone()
        }
    }

    pub fn ui_model(&self) -> UiModel {
        UiModel {
            mode: match self.mode {
                Mode::Native => "native",
                Mode::Package => "package",
            },
            heading: NAME_HEADING,
            status: self.status.clone(),
            active: self.active.clone(),
            loaded: self
                .active
                .as_ref()
                .is_some_and(|channel| self.loaded_channels.contains(channel)),
            rows: self.all_rows.clone(),
            anchor: self.anchor,
            next: self
                .last_snapshot
                .as_ref()
                .and_then(|snap| snap.next.clone()),
            busy: self.busy,
            handed_off: self.handoff_flag(),
            disabled: self.disabled,
            desired_focus: self.effective_focus(),
            scroll_top: self.frame_top,
        }
    }

    fn build_target(
        &self,
        op_id: &str,
        params: RequestParams<'_>,
    ) -> Result<RequestTarget, String> {
        if let Some(package) = &self.package {
            return package
                .target(op_id, params)
                .map_err(|error| error.to_string());
        }
        match op_id {
            OP_HISTORY_OPEN => Ok(RequestTarget::new(
                "/history",
                vec![("channel", params.channel)],
            )),
            OP_HISTORY_OLDER => {
                let cursor = params
                    .cursor
                    .ok_or_else(|| "older request requires a cursor".to_string())?;
                Ok(RequestTarget::new(
                    "/history",
                    vec![("channel", params.channel), ("cursor", cursor)],
                ))
            }
            OP_EVENTS_POLL => {
                let after = params
                    .after
                    .ok_or_else(|| "events request requires an after sequence".to_string())?
                    .to_string();
                Ok(RequestTarget::new(
                    "/events",
                    vec![("channel", params.channel), ("after", after.as_str())],
                ))
            }
            _ => Err(format!("unsupported operation {op_id}")),
        }
    }

    fn response_op(&self, op_id: &'static str) -> Option<&'static str> {
        self.package.as_ref().map(|_| op_id)
    }

    fn history_spec(
        &self,
        op_id: &'static str,
        pending: PendingOp,
        params: RequestParams<'_>,
    ) -> Result<RequestSpec, String> {
        let target = self.build_target(op_id, params)?;
        Ok(RequestSpec {
            port: self.port,
            target,
            op: pending,
            response_op: self.response_op(op_id),
            max_body: self.max_body(),
        })
    }

    fn current_reply(&self, ok: bool, focus: String, error: Option<String>) -> Reply {
        Reply {
            ok,
            snapshot: if self.handoff_flag() {
                None
            } else {
                self.last_snapshot.clone()
            },
            focus,
            anchor: if self.handoff_flag() {
                None
            } else {
                self.anchor
            },
            handoff: self.handoff_flag(),
            error,
        }
    }

    fn state_error(&self, message: &str) -> Step {
        Step::Ready {
            reply: Reply::error(message, self.effective_focus(), self.handoff_flag()),
            update_ui: false,
        }
    }

    fn begin_open(&mut self, channel: &str, restore: bool) -> Result<Step, String> {
        let pending = if restore {
            PendingOp::Restore {
                channel: channel.to_owned(),
            }
        } else {
            PendingOp::Open {
                channel: channel.to_owned(),
            }
        };
        let spec = self.history_spec(
            OP_HISTORY_OPEN,
            pending,
            RequestParams {
                channel,
                cursor: None,
                after: None,
            },
        )?;
        self.active = Some(channel.to_owned());
        self.last_snapshot = None;
        self.all_rows.clear();
        self.anchor = None;
        self.frame_top = 0;
        self.busy = true;
        self.status = format!("Loading channel {channel}…");
        self.focus = FOCUS_BODY.into();
        Ok(Step::Fetch(spec))
    }

    fn show_cached(&mut self, channel: &str, snapshot: Snapshot) -> Step {
        self.active = Some(channel.to_owned());
        self.busy = false;
        self.loaded_channels.insert(channel.to_owned());
        let _ = self.render_snapshot(&snapshot);
        self.status = format!(
            "Channel {channel} — {} messages, sequence {}.",
            snapshot.rows.len(),
            snapshot.seq
        );
        self.focus = format!("Channel {channel}");
        let reply = self.current_reply(true, self.effective_focus(), None);
        Step::Ready {
            reply,
            update_ui: true,
        }
    }

    fn render_snapshot(&mut self, snapshot: &Snapshot) -> intent_pilot_view::Frame {
        let rows: Vec<intent_pilot_view::Row> = snapshot
            .rows
            .iter()
            .map(|row| intent_pilot_view::Row {
                id: row.id,
                revision: row.revision,
                author: row.author.clone(),
                text: row.text.clone(),
            })
            .collect();
        let view_snapshot = intent_pilot_view::Snapshot {
            tenant: snapshot.tenant.clone(),
            channel: snapshot.channel.clone(),
            seq: snapshot.seq,
            rows,
            next: snapshot.next.clone(),
        };
        let frame = self.renderer.push(&view_snapshot);
        // The renderer owns the two-row anchor viewport; the window exposes
        // every row of the channel and scrolls that viewport anchor to the top.
        self.all_rows = view_snapshot.rows;
        self.anchor = frame.anchor;
        self.frame_top = frame.top;
        self.last_snapshot = Some(snapshot.clone());
        frame
    }

    /// Prepare one action. Network reads are returned as a `RequestSpec`; all
    /// state checks happen before a request can be issued.
    pub fn prepare(&mut self, action: Action) -> Result<Step, String> {
        match action {
            Action::Disable => {
                self.reset_state()?;
                self.disabled = true;
                self.handed_off = false;
                self.last_channel = None;
                self.status = "Native view disabled — handed off to the full site.".into();
                self.focus = NAME_RESTORE.into();
                Ok(Step::Ready {
                    reply: Reply {
                        ok: true,
                        snapshot: None,
                        focus: NAME_RESTORE.into(),
                        anchor: None,
                        handoff: true,
                        error: None,
                    },
                    update_ui: true,
                })
            }
            Action::Handoff => {
                if self.handoff_flag() {
                    return Ok(Step::Ready {
                        reply: Reply {
                            ok: true,
                            snapshot: None,
                            focus: NAME_RESTORE.into(),
                            anchor: None,
                            handoff: true,
                            error: None,
                        },
                        update_ui: true,
                    });
                }
                if let Some(channel) = self.active.clone() {
                    if self.loaded_channels.contains(&channel) {
                        self.last_channel = Some(channel);
                    }
                }
                self.reset_state()?;
                self.handed_off = true;
                self.status = "Handed off to the full site. Native view is inactive.".into();
                self.focus = NAME_RESTORE.into();
                Ok(Step::Ready {
                    reply: Reply {
                        ok: true,
                        snapshot: None,
                        focus: NAME_RESTORE.into(),
                        anchor: None,
                        handoff: true,
                        error: None,
                    },
                    update_ui: true,
                })
            }
            Action::Restore => {
                if self.disabled {
                    self.disabled = false;
                    self.handed_off = false;
                    self.reset_state()?;
                    self.last_channel = None;
                    self.status = "Native view restored. Select a channel.".into();
                    self.focus = NAME_CHANNEL_A.into();
                    Ok(Step::Ready {
                        reply: Reply {
                            ok: true,
                            snapshot: None,
                            focus: NAME_CHANNEL_A.into(),
                            anchor: None,
                            handoff: false,
                            error: None,
                        },
                        update_ui: true,
                    })
                } else if self.handed_off {
                    let prior = self.last_channel.take();
                    self.handed_off = false;
                    self.reset_state()?;
                    match prior {
                        Some(channel) => self.begin_open(&channel, true),
                        None => {
                            self.status = "Native view restored. Select a channel.".into();
                            self.focus = NAME_CHANNEL_A.into();
                            Ok(Step::Ready {
                                reply: Reply {
                                    ok: true,
                                    snapshot: None,
                                    focus: NAME_CHANNEL_A.into(),
                                    anchor: None,
                                    handoff: false,
                                    error: None,
                                },
                                update_ui: true,
                            })
                        }
                    }
                } else {
                    let reply = self.current_reply(true, self.effective_focus(), None);
                    Ok(Step::Ready {
                        reply,
                        update_ui: false,
                    })
                }
            }
            Action::A | Action::B => {
                if self.disabled {
                    return Ok(self.state_error("native view is disabled; restore first"));
                }
                if self.handed_off {
                    return Ok(self.state_error("handed off to the full site; restore first"));
                }
                let channel = if action == Action::A { "a" } else { "b" };
                if let Some(snapshot) = self.session.cached(channel) {
                    if self.active.as_deref() == Some(channel)
                        && self.last_snapshot.as_ref() == Some(&snapshot)
                        && self.loaded_channels.contains(channel)
                    {
                        // Cached re-activation: no request, repaint cached view.
                    }
                    return Ok(self.show_cached(channel, snapshot));
                }
                self.begin_open(channel, false)
            }
            Action::Older => {
                if self.disabled {
                    return Ok(self.state_error("native view is disabled; restore first"));
                }
                if self.handed_off {
                    return Ok(self.state_error("handed off to the full site; restore first"));
                }
                let Some(channel) = self.active.clone() else {
                    return Ok(self.state_error("no channel is open"));
                };
                if !self.loaded_channels.contains(&channel) {
                    return Ok(self.state_error("channel is not loaded"));
                }
                let Some(next) = self.last_snapshot.as_ref().and_then(|s| s.next.clone()) else {
                    return Ok(self.state_error("no older page available"));
                };
                let spec = self.history_spec(
                    OP_HISTORY_OLDER,
                    PendingOp::Older {
                        channel: channel.clone(),
                        cursor: next.clone(),
                    },
                    RequestParams {
                        channel: &channel,
                        cursor: Some(&next),
                        after: None,
                    },
                )?;
                self.busy = true;
                self.status = format!("Loading older messages for channel {channel}…");
                Ok(Step::Fetch(spec))
            }
            Action::Events => {
                if self.disabled {
                    return Ok(self.state_error("native view is disabled; restore first"));
                }
                if self.handed_off {
                    return Ok(self.state_error("handed off to the full site; restore first"));
                }
                let Some(channel) = self.active.clone() else {
                    return Ok(self.state_error("no channel is open"));
                };
                if !self.loaded_channels.contains(&channel) {
                    return Ok(self.state_error("channel is not loaded"));
                }
                let Some(seq) = self.last_snapshot.as_ref().map(|s| s.seq) else {
                    return Ok(self.state_error("channel is not loaded"));
                };
                let target = self.build_target(
                    OP_EVENTS_POLL,
                    RequestParams {
                        channel: &channel,
                        cursor: None,
                        after: Some(seq),
                    },
                )?;
                let spec = RequestSpec {
                    port: self.port,
                    target,
                    op: PendingOp::Events {
                        channel: channel.clone(),
                        after: seq,
                    },
                    response_op: self.response_op(OP_EVENTS_POLL),
                    max_body: self.max_body(),
                };
                self.busy = true;
                self.status = format!("Applying events to channel {channel}…");
                Ok(Step::Fetch(spec))
            }
            Action::Quit => {
                let reply = self.current_reply(true, self.effective_focus(), None);
                Ok(Step::Ready {
                    reply,
                    update_ui: false,
                })
            }
        }
    }

    fn apply_response(&mut self, spec: &RequestSpec, value: Value) -> Result<(), String> {
        let check = |value: &Value| -> Result<(), String> {
            if let (Some(package), Some(op_id)) = (&self.package, spec.response_op) {
                package
                    .check_response(op_id, value)
                    .map_err(|error| error.to_string())?;
            }
            Ok(())
        };
        check(&value)?;
        match &spec.op {
            PendingOp::Open { channel } | PendingOp::Restore { channel } => {
                let history = parse_history(value).map_err(|error| error.to_string())?;
                let snapshot = self
                    .session
                    .open_history(channel, None, history)
                    .map_err(|error| error.to_string())?;
                self.active = Some(channel.clone());
                self.loaded_channels.insert(channel.clone());
                self.busy = false;
                let _ = self.render_snapshot(&snapshot);
                self.status = format!(
                    "Channel {channel} — loaded {} messages.",
                    snapshot.rows.len()
                );
                // Async load buttons are disabled while fetching, matching
                // the browser's move of focus to the body.
                self.focus = FOCUS_BODY.into();
                Ok(())
            }
            PendingOp::Older { channel, cursor } => {
                let history = parse_history(value).map_err(|error| error.to_string())?;
                let snapshot = self
                    .session
                    .open_history(channel, Some(cursor.as_str()), history)
                    .map_err(|error| error.to_string())?;
                self.busy = false;
                let _ = self.render_snapshot(&snapshot);
                self.status = format!(
                    "Channel {channel} — {} messages loaded.",
                    snapshot.rows.len()
                );
                self.focus = FOCUS_BODY.into();
                Ok(())
            }
            PendingOp::Events { channel, after } => {
                let events = parse_events(value).map_err(|error| error.to_string())?;
                let applied = events.events.len();
                let snapshot = self
                    .session
                    .apply_events(channel, *after, events)
                    .map_err(|error| error.to_string())?;
                self.busy = false;
                let _ = self.render_snapshot(&snapshot);
                let plural = if applied == 1 { "" } else { "s" };
                self.status = format!(
                    "Channel {channel} — applied {applied} event{plural}, sequence {}.",
                    snapshot.seq
                );
                self.focus = FOCUS_BODY.into();
                Ok(())
            }
        }
    }

    /// Apply a validated response and produce the protocol reply.
    pub fn finish(&mut self, spec: &RequestSpec, value: Value) -> Reply {
        match self.apply_response(spec, value) {
            Ok(()) => self.current_reply(true, self.effective_focus(), None),
            Err(error) => self.fail_pending(spec, error),
        }
    }

    /// Mark a failed or invalid response without publishing any partial state.
    pub fn fail_pending(&mut self, spec: &RequestSpec, error: String) -> Reply {
        self.busy = false;
        match &spec.op {
            PendingOp::Open { channel } | PendingOp::Restore { channel } => {
                self.loaded_channels.remove(channel);
                self.last_snapshot = None;
                self.all_rows.clear();
                self.anchor = None;
                self.frame_top = 0;
                self.status = format!("Channel {channel} — load failed: {error}");
                self.focus = FOCUS_BODY.into();
                Reply::error(error, self.effective_focus(), false)
            }
            PendingOp::Older { channel, .. } => {
                self.status = format!("Channel {channel} — older load failed: {error}");
                self.focus = FOCUS_BODY.into();
                self.current_reply(false, self.effective_focus(), Some(error))
            }
            PendingOp::Events { channel, .. } => {
                self.status = format!("Channel {channel} — events failed: {error}");
                self.focus = FOCUS_BODY.into();
                self.current_reply(false, self.effective_focus(), Some(error))
            }
        }
    }

    /// Discard an in-flight action after disable/handoff/quit preempted it.
    pub fn abort_pending(&mut self, spec: &RequestSpec, reason: InterruptReason) -> Reply {
        self.busy = false;
        let (message, handoff) = match reason {
            InterruptReason::Disabled => ("disabled", true),
            InterruptReason::Handoff => ("handed off", true),
            InterruptReason::Quit => ("cancelled by quit", self.handoff_flag()),
        };
        match &spec.op {
            PendingOp::Open { channel } | PendingOp::Restore { channel } => {
                self.loaded_channels.remove(channel);
                self.last_snapshot = None;
                self.all_rows.clear();
                self.anchor = None;
                self.frame_top = 0;
                self.status = format!("Channel {channel} — load failed: {message}");
                self.focus = FOCUS_BODY.into();
            }
            PendingOp::Older { channel, .. } => {
                self.status = format!("Channel {channel} — older load failed: {message}");
            }
            PendingOp::Events { channel, .. } => {
                self.status = format!("Channel {channel} — events failed: {message}");
            }
        }
        self.focus = FOCUS_BODY.into();
        Reply {
            ok: false,
            snapshot: None,
            focus: self.effective_focus(),
            anchor: None,
            handoff,
            error: Some(message.to_owned()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parses_all_actions_and_rejects_bad_lines() {
        for (text, expected) in [
            (r#"{"action":"a"}"#, Action::A),
            (r#"{"action":"b"}"#, Action::B),
            (r#"{"action":"older"}"#, Action::Older),
            (r#"{"action":"events"}"#, Action::Events),
            (r#"{"action":"disable"}"#, Action::Disable),
            (r#"{"action":"handoff"}"#, Action::Handoff),
            (r#"{"action":"restore"}"#, Action::Restore),
            (r#"{"action":"quit"}"#, Action::Quit),
        ] {
            assert_eq!(parse_action(text).unwrap(), expected);
        }
        for bad in [
            "",
            "[]",
            "{}",
            r#"{"action":1}"#,
            r#"{"action":"nope"}"#,
            r#"{"action":"a","extra":true}"#,
        ] {
            assert!(parse_action(bad).is_err(), "accepted {bad}");
        }
    }

    #[test]
    fn cached_navigation_and_anchor_ledger_use_shared_renderer() {
        let mut engine = Engine::new(Mode::Native, 1).unwrap();
        // Show cached rendering through finish with synthetic responses.
        let latest_a = json!({
            "tenant":"demo","channel":"a","seq":0,
            "rows":[
                {"id":3,"revision":1,"author":"Ada","text":"a-3"},
                {"id":4,"revision":1,"author":"Ada","text":"a-4"}
            ],"next":"older"
        });
        let Step::Fetch(spec) = engine.prepare(Action::A).unwrap() else {
            panic!("a should fetch");
        };
        let reply = engine.finish(&spec, latest_a.clone());
        assert!(reply.ok);
        assert_eq!(reply.anchor, Some(3));
        assert_eq!(reply.focus, FOCUS_BODY);

        let Step::Fetch(spec) = engine.prepare(Action::Older).unwrap() else {
            panic!("older should fetch");
        };
        let older = json!({
            "tenant":"demo","channel":"a","seq":0,
            "rows":[
                {"id":1,"revision":1,"author":"Ada","text":"a-1"},
                {"id":2,"revision":1,"author":"Ada","text":"a-2"}
            ],"next":null
        });
        let reply = engine.finish(&spec, older);
        assert!(reply.ok);
        assert_eq!(reply.anchor, Some(3));
        assert_eq!(reply.focus, FOCUS_BODY);
        assert_eq!(reply.snapshot.as_ref().unwrap().rows.len(), 4);

        let Step::Fetch(spec) = engine.prepare(Action::Events).unwrap() else {
            panic!("events should fetch");
        };
        let events = json!({
            "tenant":"demo","channel":"a",
            "events":[
                {"seq":1,"kind":"edit","row":{"id":3,"revision":2,"author":"Ada","text":"a-3-edited"}},
                {"seq":2,"kind":"delete","id":4},
                {"seq":3,"kind":"add","row":{"id":5,"revision":1,"author":"Ada","text":"a-5"}}
            ]
        });
        let reply = engine.finish(&spec, events);
        assert!(reply.ok);
        assert_eq!(reply.anchor, Some(3));
        assert_eq!(reply.focus, FOCUS_BODY);
        let snap = reply.snapshot.unwrap();
        assert_eq!(snap.seq, 3);
        let ids: Vec<u64> = snap.rows.iter().map(|row| row.id).collect();
        assert_eq!(ids, vec![1, 2, 3, 5]);
        assert_eq!(snap.rows[2].text, "a-3-edited");

        // Older is exhausted.
        let Step::Ready { reply, update_ui } = engine.prepare(Action::Older).unwrap() else {
            panic!("older should be rejected without a request");
        };
        assert!(!reply.ok);
        assert!(!update_ui);
        assert!(reply.error.unwrap().contains("no older"));

        // Handoff drops the visible view without a request and restore
        // revalidates by opening the previously visible channel again.
        let Step::Ready { reply, .. } = engine.prepare(Action::Handoff).unwrap() else {
            panic!("handoff must not issue a request");
        };
        assert!(reply.ok && reply.handoff);
        assert!(reply.snapshot.is_none());
        let Step::Fetch(spec) = engine.prepare(Action::Restore).unwrap() else {
            panic!("restore from handoff must revalidate");
        };
        assert!(matches!(spec.op, PendingOp::Restore { .. }));
        assert_eq!(spec.target.request_uri(), "/history?channel=a");
        let reply = engine.finish(&spec, latest_a);
        assert!(reply.ok && !reply.handoff);

        // Disable clears state and refuses further reads until restore.
        let Step::Ready { reply, .. } = engine.prepare(Action::Disable).unwrap() else {
            panic!("disable must not issue a request");
        };
        assert!(reply.ok && reply.handoff && reply.snapshot.is_none());
        assert!(engine.current_snapshot().is_none());
        let Step::Ready { reply, .. } = engine.prepare(Action::A).unwrap() else {
            panic!("disabled action must not issue a request");
        };
        assert!(!reply.ok && reply.handoff);
        let Step::Ready { reply, .. } = engine.prepare(Action::Restore).unwrap() else {
            panic!("restore from disable must not issue a request");
        };
        assert!(reply.ok && !reply.handoff && reply.snapshot.is_none());
    }

    #[test]
    fn source_escapes_untrusted_text_for_ui() {
        assert_eq!(intent_pilot_view::inert("a\u{202e}b\nc"), "a\\u{202e}b\\nc");
    }
}
