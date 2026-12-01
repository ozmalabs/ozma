// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Bridge client for integrating external network KVM/USB appliances
//! (`PiKVM`, `NanoKVM`, `TinyPilot`, and `uStreamer`).

use std::collections::BTreeSet;
use std::sync::Mutex;
use std::time::Duration;

use async_trait::async_trait;
use futures_util::StreamExt;
use ozma_input::{
    codes as input_codes, pointer_button_bit, AbsolutePoint, HeldInput, InputSink, SubmitReport,
};
use ozma_power::{PowerBackend, PowerError, PowerState};
use ozma_protocol::input::{InputEvent, KeyModifiers, PointerButton};
use ozma_protocol::{ApiError, InputCapability};
use reqwest::{header, Client, RequestBuilder, StatusCode};
use serde::{Deserialize, Serialize};
use serde_json::json;
use thiserror::Error;
use tokio::sync::mpsc;
use tracing::warn;

const DEFAULT_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_KVM_ERROR_BODY_BYTES: usize = 16 * 1024;

// ── Errors ───────────────────────────────────────────────────────────────────

/// Typed errors returned by [`ExternalKvmClient`].
#[derive(Debug, Error)]
pub enum KvmBridgeError {
    /// Configuration failed validation (for example empty or non-HTTP(S) `base_url`).
    #[error("invalid KVM bridge configuration: {0}")]
    InvalidConfig(String),

    /// Failed to construct the underlying `reqwest` HTTP client.
    #[error("failed to build KVM bridge HTTP client: {0}")]
    ClientBuild(String),

    /// The requested operation is not supported by the configured KVM appliance.
    #[error("operation '{operation}' is not supported by {kind:?}")]
    Unsupported {
        kind: ExternalKvmKind,
        operation: &'static str,
    },

    /// Transport or connection failure (DNS, TCP connect refused, timeout).
    #[error("KVM endpoint {url} unreachable: {source}")]
    Unreachable {
        url: String,
        #[source]
        source: reqwest::Error,
    },

    /// The KVM appliance returned a non-2xx HTTP status.
    #[error("KVM endpoint {endpoint} returned HTTP {status}: {body}")]
    HttpStatus {
        endpoint: String,
        status: u16,
        body: String,
    },

    /// The KVM appliance returned a malformed or unreadable response body.
    #[error("invalid KVM response from {endpoint}: {reason}")]
    InvalidResponse { endpoint: String, reason: String },
}

impl KvmBridgeError {
    /// Stable machine-readable error code for controller diagnostics.
    pub fn code(&self) -> &'static str {
        match self {
            Self::InvalidConfig(_) => "kvm-bridge.invalid-config",
            Self::ClientBuild(_) => "kvm-bridge.client-build",
            Self::Unsupported { .. } => "kvm-bridge.unsupported",
            Self::Unreachable { .. } => "kvm-bridge.unreachable",
            Self::HttpStatus { .. } => "kvm-bridge.http-status",
            Self::InvalidResponse { .. } => "kvm-bridge.invalid-response",
        }
    }

    /// Whether the failure indicates the remote KVM appliance could not be reached.
    pub fn is_unreachable(&self) -> bool {
        matches!(self, Self::Unreachable { .. })
    }
}

// ── Types ────────────────────────────────────────────────────────────────────

/// Supported external network KVM / video-capture appliances.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, clap::ValueEnum)]
#[serde(rename_all = "snake_case")]
pub enum ExternalKvmKind {
    /// PiKVM (`kvmd`) HTTP API.
    #[value(name = "pikvm")]
    PiKvm,
    /// Sipeed NanoKVM HTTP API.
    #[value(name = "nanokvm")]
    NanoKvm,
    /// TinyPilot HTTP API.
    #[value(name = "tinypilot")]
    TinyPilot,
    /// Standalone uStreamer MJPEG/snapshot HTTP server (video-only).
    #[value(name = "ustreamer")]
    UStreamer,
}

impl ExternalKvmKind {
    /// Whether this appliance kind supports HID keyboard/mouse injection.
    pub const fn supports_hid(self) -> bool {
        !matches!(self, Self::UStreamer)
    }

    /// Whether this appliance kind supports ATX power/reset control.
    pub const fn supports_atx(self) -> bool {
        matches!(self, Self::PiKvm | Self::NanoKvm)
    }
}

/// ATX power button action for appliances with power control.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AtxAction {
    /// Short power button press.
    Power,
    /// Long power button press (force off).
    PowerLong,
    /// Reset button press.
    Reset,
}

impl AtxAction {
    fn as_str(self) -> &'static str {
        match self {
            Self::Power => "power",
            Self::PowerLong => "power_long",
            Self::Reset => "reset",
        }
    }
}

/// Captured framebuffer snapshot from an external KVM appliance.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KvmSnapshot {
    /// Raw image payload bytes (typically JPEG or PNG).
    pub bytes: Vec<u8>,
    /// MIME content type reported by the appliance.
    pub content_type: String,
}

/// Configuration for [`ExternalKvmClient`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KvmBridgeConfig {
    /// Appliance kind determining endpoint paths and payload formats.
    pub kind: ExternalKvmKind,
    /// Base HTTP(S) URL of the appliance (e.g. `https://pikvm.local`).
    pub base_url: String,
    /// Optional username for HTTP Basic authentication.
    pub username: Option<String>,
    /// Optional password for HTTP Basic authentication.
    pub password: Option<String>,
    /// Optional bearer token for token-based authentication.
    pub token: Option<String>,
    /// Per-request timeout.
    pub timeout: Duration,
}

impl Default for KvmBridgeConfig {
    fn default() -> Self {
        Self {
            kind: ExternalKvmKind::PiKvm,
            base_url: String::new(),
            username: None,
            password: None,
            token: None,
            timeout: DEFAULT_TIMEOUT,
        }
    }
}

impl KvmBridgeConfig {
    /// Validate configuration fields without performing network I/O.
    pub fn validate(&self) -> Result<(), KvmBridgeError> {
        let trimmed = self.base_url.trim();
        if trimmed.is_empty() {
            return Err(KvmBridgeError::InvalidConfig(
                "base_url must not be empty".to_owned(),
            ));
        }

        let lower = trimmed.to_ascii_lowercase();
        let rest = if let Some(after) = lower.strip_prefix("https://") {
            after
        } else if let Some(after) = lower.strip_prefix("http://") {
            after
        } else {
            return Err(KvmBridgeError::InvalidConfig(format!(
                "base_url must use http:// or https:// scheme: {trimmed}"
            )));
        };

        if rest.trim_start_matches('/').is_empty() {
            return Err(KvmBridgeError::InvalidConfig(format!(
                "base_url is missing a host: {trimmed}"
            )));
        }

        if self.timeout.is_zero() {
            return Err(KvmBridgeError::InvalidConfig(
                "timeout must be greater than zero".to_owned(),
            ));
        }

        Ok(())
    }
}

// ── Client ───────────────────────────────────────────────────────────────────

/// Async HTTP client for controlling an external `PiKVM`, `NanoKVM`,
/// `TinyPilot`, or `uStreamer` appliance.
#[derive(Debug, Clone)]
pub struct ExternalKvmClient {
    cfg: KvmBridgeConfig,
    base_url: String,
    http: Client,
}

impl ExternalKvmClient {
    /// Validate `cfg` and construct a new [`ExternalKvmClient`].
    pub fn new(cfg: KvmBridgeConfig) -> Result<Self, KvmBridgeError> {
        cfg.validate()?;
        let base_url = cfg.base_url.trim().trim_end_matches('/').to_owned();
        let http = Client::builder()
            .timeout(cfg.timeout)
            .build()
            .map_err(|e| KvmBridgeError::ClientBuild(e.to_string()))?;

        Ok(Self {
            cfg,
            base_url,
            http,
        })
    }

    /// Return the client's configuration.
    pub fn config(&self) -> &KvmBridgeConfig {
        &self.cfg
    }

    /// Whether the configured appliance supports HID input injection.
    pub fn supports_hid(&self) -> bool {
        self.cfg.kind.supports_hid()
    }

    /// Whether the configured appliance supports ATX power control.
    pub fn supports_atx(&self) -> bool {
        self.cfg.kind.supports_atx()
    }

    /// Fetch a JPEG snapshot from the KVM appliance for `/display/snapshot`.
    pub async fn fetch_jpeg_snapshot(&self) -> Result<Vec<u8>, KvmBridgeError> {
        let snap = self.fetch_snapshot().await?;
        let is_jpeg_ct = snap
            .content_type
            .to_ascii_lowercase()
            .starts_with("image/jpeg");
        let is_jpeg_magic = snap.bytes.starts_with(&[0xFF, 0xD8]);
        if is_jpeg_ct || is_jpeg_magic {
            Ok(snap.bytes)
        } else {
            Err(KvmBridgeError::InvalidResponse {
                endpoint: "fetch_jpeg_snapshot".to_owned(),
                reason: format!(
                    "expected image/jpeg snapshot, got content-type '{}'",
                    snap.content_type
                ),
            })
        }
    }

    /// Fetch a single video snapshot frame from the KVM appliance.
    pub async fn fetch_snapshot(&self) -> Result<KvmSnapshot, KvmBridgeError> {
        let path = match self.cfg.kind {
            ExternalKvmKind::PiKvm => "/api/streamer/snapshot",
            ExternalKvmKind::NanoKvm => "/api/vm/screen",
            ExternalKvmKind::TinyPilot | ExternalKvmKind::UStreamer => "/snapshot",
        };
        let url = format!("{}{path}", self.base_url);
        let resp = self
            .send_checked(self.apply_auth(self.http.get(&url)), path, &url)
            .await?;

        let content_type = resp
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("application/octet-stream")
            .to_owned();

        let bytes = resp
            .bytes()
            .await
            .map_err(|e| KvmBridgeError::InvalidResponse {
                endpoint: path.to_owned(),
                reason: e.to_string(),
            })?
            .to_vec();

        Ok(KvmSnapshot {
            bytes,
            content_type,
        })
    }

    /// Send a keyboard press (`state = true`) or release (`state = false`) event.
    pub async fn send_key(&self, key: &str, state: bool) -> Result<(), KvmBridgeError> {
        match self.cfg.kind {
            ExternalKvmKind::PiKvm => {
                let path = "/api/hid/events/send_key";
                let url = format!("{}{path}", self.base_url);
                let state_str = if state { "true" } else { "false" };
                let req = self
                    .apply_auth(self.http.post(&url))
                    .query(&[("key", key), ("state", state_str)]);
                self.send_checked(req, path, &url).await?;
                Ok(())
            }
            ExternalKvmKind::NanoKvm | ExternalKvmKind::TinyPilot => {
                let path = "/api/hid/key";
                let url = format!("{}{path}", self.base_url);
                let req = self
                    .apply_auth(self.http.post(&url))
                    .json(&json!({ "key": key, "state": state }));
                self.send_checked(req, path, &url).await?;
                Ok(())
            }
            ExternalKvmKind::UStreamer => Err(KvmBridgeError::Unsupported {
                kind: ExternalKvmKind::UStreamer,
                operation: "send_key",
            }),
        }
    }

    /// Send an absolute or relative pointer move event to `(x, y)`.
    pub async fn send_mouse_move(&self, x: i32, y: i32) -> Result<(), KvmBridgeError> {
        match self.cfg.kind {
            ExternalKvmKind::PiKvm => {
                let path = "/api/hid/events/send_mouse_move";
                let url = format!("{}{path}", self.base_url);
                let req = self
                    .apply_auth(self.http.post(&url))
                    .query(&[("to_x", x), ("to_y", y)]);
                self.send_checked(req, path, &url).await?;
                Ok(())
            }
            ExternalKvmKind::NanoKvm | ExternalKvmKind::TinyPilot => {
                let path = "/api/hid/mouse";
                let url = format!("{}{path}", self.base_url);
                let req = self
                    .apply_auth(self.http.post(&url))
                    .json(&json!({ "x": x, "y": y }));
                self.send_checked(req, path, &url).await?;
                Ok(())
            }
            ExternalKvmKind::UStreamer => Err(KvmBridgeError::Unsupported {
                kind: ExternalKvmKind::UStreamer,
                operation: "send_mouse_move",
            }),
        }
    }

    /// Send a mouse button press (`state = true`) or release (`state = false`) event.
    pub async fn send_mouse_button(&self, button: &str, state: bool) -> Result<(), KvmBridgeError> {
        match self.cfg.kind {
            ExternalKvmKind::PiKvm => {
                let path = "/api/hid/events/send_mouse_button";
                let url = format!("{}{path}", self.base_url);
                let state_str = if state { "true" } else { "false" };
                let req = self
                    .apply_auth(self.http.post(&url))
                    .query(&[("button", button), ("state", state_str)]);
                self.send_checked(req, path, &url).await?;
                Ok(())
            }
            ExternalKvmKind::NanoKvm | ExternalKvmKind::TinyPilot => {
                let path = "/api/hid/mouse_button";
                let url = format!("{}{path}", self.base_url);
                let req = self
                    .apply_auth(self.http.post(&url))
                    .json(&json!({ "button": button, "state": state }));
                self.send_checked(req, path, &url).await?;
                Ok(())
            }
            ExternalKvmKind::UStreamer => Err(KvmBridgeError::Unsupported {
                kind: ExternalKvmKind::UStreamer,
                operation: "send_mouse_button",
            }),
        }
    }

    /// Trigger an ATX power or reset button click on the target host.
    pub async fn atx_click(&self, action: AtxAction) -> Result<(), KvmBridgeError> {
        match self.cfg.kind {
            ExternalKvmKind::PiKvm => {
                let path = "/api/atx/click";
                let url = format!("{}{path}", self.base_url);
                let req = self
                    .apply_auth(self.http.post(&url))
                    .query(&[("button", action.as_str())]);
                self.send_checked(req, path, &url).await?;
                Ok(())
            }
            ExternalKvmKind::NanoKvm => {
                let path = "/api/vm/power";
                let url = format!("{}{path}", self.base_url);
                let req = self
                    .apply_auth(self.http.post(&url))
                    .json(&json!({ "action": action.as_str() }));
                self.send_checked(req, path, &url).await?;
                Ok(())
            }
            kind @ (ExternalKvmKind::TinyPilot | ExternalKvmKind::UStreamer) => {
                Err(KvmBridgeError::Unsupported {
                    kind,
                    operation: "atx_click",
                })
            }
        }
    }

    fn apply_auth(&self, req: RequestBuilder) -> RequestBuilder {
        if let Some(token) = self.cfg.token.as_deref().filter(|t| !t.is_empty()) {
            req.bearer_auth(token)
        } else if let Some(user) = self.cfg.username.as_deref().filter(|u| !u.is_empty()) {
            req.basic_auth(user, self.cfg.password.as_deref())
        } else {
            req
        }
    }

    async fn send_checked(
        &self,
        req: RequestBuilder,
        endpoint: &str,
        url: &str,
    ) -> Result<reqwest::Response, KvmBridgeError> {
        let resp = req.send().await.map_err(|e| KvmBridgeError::Unreachable {
            url: url.to_owned(),
            source: e,
        })?;

        let status: StatusCode = resp.status();
        if !status.is_success() {
            let body = bounded_error_body(resp).await;
            return Err(KvmBridgeError::HttpStatus {
                endpoint: endpoint.to_owned(),
                status: status.as_u16(),
                body,
            });
        }

        Ok(resp)
    }
}

async fn bounded_error_body(response: reqwest::Response) -> String {
    let mut bytes = Vec::with_capacity(MAX_KVM_ERROR_BODY_BYTES.min(4096));
    let mut truncated = response
        .content_length()
        .is_some_and(|length| length > MAX_KVM_ERROR_BODY_BYTES as u64);
    let mut stream = response.bytes_stream();
    while let Some(chunk) = stream.next().await {
        let Ok(chunk) = chunk else {
            truncated = true;
            break;
        };
        let remaining = MAX_KVM_ERROR_BODY_BYTES.saturating_sub(bytes.len());
        if chunk.len() > remaining {
            bytes.extend_from_slice(&chunk[..remaining]);
            truncated = true;
            break;
        }
        bytes.extend_from_slice(&chunk);
    }
    let text = String::from_utf8_lossy(&bytes);
    if truncated {
        format!("{text} [response body truncated at {MAX_KVM_ERROR_BODY_BYTES} bytes]")
    } else {
        text.into_owned()
    }
}

// ── Input Sink ───────────────────────────────────────────────────────────────

const MODIFIER_USAGE_START: u8 = 0xE0;
const MODIFIER_USAGE_END: u8 = 0xE7;

#[derive(Debug)]
enum KvmInputOp {
    Key { name: &'static str, state: bool },
    MouseMove { x: i32, y: i32 },
    MouseButton { name: &'static str, state: bool },
}

#[derive(Clone, Debug, Default)]
struct ExternalKvmInputState {
    keys: BTreeSet<u8>,
    explicit_modifiers: u8,
    client_modifiers: u8,
    buttons: u8,
    pointer: Option<AbsolutePoint>,
}

impl ExternalKvmInputState {
    fn modifiers(&self) -> u8 {
        self.explicit_modifiers | self.client_modifiers
    }

    fn snapshot(&self) -> HeldInput {
        HeldInput {
            keys: self.keys.clone(),
            modifiers: self.modifiers(),
            buttons: self.buttons,
            contacts: BTreeSet::new(),
            pen_down: false,
            pointer: self.pointer,
        }
    }

    fn plan_key(
        &mut self,
        code: u32,
        down: bool,
        modifiers: KeyModifiers,
    ) -> Result<Vec<KvmInputOp>, ApiError> {
        let usage = u8::try_from(code).ok().filter(|&u| u != 0).ok_or_else(|| {
            ApiError::new(
                input_codes::INVALID_REQUEST,
                format!("Key code {code} is not a HID usage id; expected 1..=255"),
            )
        })?;
        let key_name = hid_usage_to_web_key(usage).ok_or_else(|| {
            ApiError::new(
                input_codes::UNSUPPORTED,
                format!("HID usage 0x{usage:02X} has no external KVM key mapping"),
            )
        })?;

        let mut ops = Vec::new();
        if (MODIFIER_USAGE_START..=MODIFIER_USAGE_END).contains(&usage) {
            let bit = 1u8 << (usage - MODIFIER_USAGE_START);
            let was_down = self.modifiers() & bit != 0;
            if down {
                self.explicit_modifiers |= bit;
            } else {
                self.explicit_modifiers &= !bit;
                self.client_modifiers &= !bit;
            }
            let is_down = self.modifiers() & bit != 0;
            if was_down != is_down {
                ops.push(KvmInputOp::Key {
                    name: key_name,
                    state: is_down,
                });
            }
            return Ok(ops);
        }

        let prev_mods = self.modifiers();
        self.client_modifiers = modifiers.0;
        let next_mods = self.modifiers();
        let mod_diff = prev_mods ^ next_mods;
        for bit in 0..8u8 {
            if mod_diff & (1 << bit) != 0 {
                if let Some(mod_name) = hid_usage_to_web_key(MODIFIER_USAGE_START + bit) {
                    ops.push(KvmInputOp::Key {
                        name: mod_name,
                        state: next_mods & (1 << bit) != 0,
                    });
                }
            }
        }

        let changed = if down {
            self.keys.insert(usage)
        } else {
            self.keys.remove(&usage)
        };
        if changed {
            ops.push(KvmInputOp::Key {
                name: key_name,
                state: down,
            });
        }

        Ok(ops)
    }

    fn plan_button(&mut self, button: PointerButton, down: bool) -> Vec<KvmInputOp> {
        let bit = pointer_button_bit(button);
        let was_down = self.buttons & bit != 0;
        if down {
            self.buttons |= bit;
        } else {
            self.buttons &= !bit;
        }
        if was_down == down {
            return Vec::new();
        }
        vec![KvmInputOp::MouseButton {
            name: pointer_button_name(button),
            state: down,
        }]
    }

    fn plan_release_all(&mut self) -> Vec<KvmInputOp> {
        let mut ops = Vec::new();
        for usage in std::mem::take(&mut self.keys) {
            if let Some(name) = hid_usage_to_web_key(usage) {
                ops.push(KvmInputOp::Key { name, state: false });
            }
        }
        let mods = self.modifiers();
        self.explicit_modifiers = 0;
        self.client_modifiers = 0;
        for bit in 0..8u8 {
            if mods & (1 << bit) != 0 {
                if let Some(name) = hid_usage_to_web_key(MODIFIER_USAGE_START + bit) {
                    ops.push(KvmInputOp::Key { name, state: false });
                }
            }
        }
        let buttons = std::mem::take(&mut self.buttons);
        for (button, name) in [
            (PointerButton::Left, "left"),
            (PointerButton::Middle, "middle"),
            (PointerButton::Right, "right"),
            (PointerButton::Back, "back"),
            (PointerButton::Forward, "forward"),
        ] {
            if buttons & pointer_button_bit(button) != 0 {
                ops.push(KvmInputOp::MouseButton { name, state: false });
            }
        }
        ops
    }
}

/// [`InputSink`] adapter forwarding HID events to an [`ExternalKvmClient`].
pub struct ExternalKvmInputSink {
    client: ExternalKvmClient,
    tx: mpsc::UnboundedSender<KvmInputOp>,
    state: Mutex<ExternalKvmInputState>,
}

impl ExternalKvmInputSink {
    /// Create a new [`ExternalKvmInputSink`] backed by `client`.
    ///
    /// When constructed inside a Tokio runtime, spawns a background worker
    /// task that preserves FIFO ordering of HTTP HID requests.
    pub fn new(client: ExternalKvmClient) -> Self {
        let (tx, mut rx) = mpsc::unbounded_channel::<KvmInputOp>();
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            let worker_client = client.clone();
            handle.spawn(async move {
                while let Some(op) = rx.recv().await {
                    let res = match op {
                        KvmInputOp::Key { name, state } => {
                            worker_client.send_key(name, state).await
                        }
                        KvmInputOp::MouseMove { x, y } => worker_client.send_mouse_move(x, y).await,
                        KvmInputOp::MouseButton { name, state } => {
                            worker_client.send_mouse_button(name, state).await
                        }
                    };
                    if let Err(err) = res {
                        warn!(error = %err, "External KVM HID request failed");
                    }
                }
            });
        }

        Self {
            client,
            tx,
            state: Mutex::new(ExternalKvmInputState::default()),
        }
    }

    /// Advertised [`InputCapability`] for this appliance kind.
    ///
    /// Video-only appliances such as `uStreamer` return all-false capabilities.
    pub fn input_capability(&self) -> InputCapability {
        if !self.client.supports_hid() {
            return InputCapability::default();
        }
        InputCapability {
            keyboard: true,
            mouse_absolute: true,
            mouse_relative: false,
            release_all: true,
            ..InputCapability::default()
        }
    }

    fn send_ops(&self, ops: Vec<KvmInputOp>) -> Result<(), ApiError> {
        for op in ops {
            self.tx.send(op).map_err(|_| {
                ApiError::new(
                    input_codes::INPUT_UNAVAILABLE,
                    "External KVM input worker is closed",
                )
            })?;
        }
        Ok(())
    }
}

impl InputSink for ExternalKvmInputSink {
    fn submit_report(&self, event: &InputEvent) -> Result<SubmitReport, ApiError> {
        if !self.client.supports_hid() {
            if matches!(event, InputEvent::ReleaseAll) {
                let mut state = self
                    .state
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                let _ = state.plan_release_all();
                return Ok(SubmitReport::noop());
            }
            return Err(ApiError::new(
                input_codes::UNSUPPORTED,
                format!("{:?} does not support HID input", self.client.config().kind),
            ));
        }

        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let mut next = guard.clone();

        let ops = match event {
            InputEvent::Key {
                code,
                down,
                modifiers,
            } => next.plan_key(*code, *down, *modifiers)?,
            InputEvent::PointerAbsolute { x, y, .. } => {
                next.pointer = Some(AbsolutePoint {
                    x: (*x).clamp(0, u16::MAX as i32) as u16,
                    y: (*y).clamp(0, u16::MAX as i32) as u16,
                });
                vec![KvmInputOp::MouseMove { x: *x, y: *y }]
            }
            InputEvent::Button { button, down } => next.plan_button(*button, *down),
            InputEvent::ReleaseAll => {
                let ops = next.plan_release_all();
                *guard = next;
                let count = ops.len();
                let _ = self.send_ops(ops);
                return Ok(SubmitReport {
                    reports_written: count,
                    state_changed: count > 0,
                });
            }
            other => {
                return Err(ApiError::new(
                    input_codes::UNSUPPORTED,
                    format!("External KVM sink does not support event: {other:?}"),
                ));
            }
        };

        let count = ops.len();
        self.send_ops(ops)?;
        *guard = next;
        Ok(SubmitReport {
            reports_written: count,
            state_changed: count > 0,
        })
    }

    fn release_all(&self) -> Result<(), ApiError> {
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let ops = guard.plan_release_all();
        if !self.client.supports_hid() || ops.is_empty() {
            return Ok(());
        }
        self.send_ops(ops)
    }

    fn held(&self) -> HeldInput {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .snapshot()
    }
}

// ── Power Backend ────────────────────────────────────────────────────────────

/// [`PowerBackend`] adapter mapping Ozma power actions to external KVM ATX
/// button clicks (`Power` / `PowerLong` / `Reset`).
#[derive(Debug, Clone)]
pub struct ExternalKvmPower {
    client: ExternalKvmClient,
}

impl ExternalKvmPower {
    /// Create a new [`ExternalKvmPower`] backed by `client`.
    pub fn new(client: ExternalKvmClient) -> Self {
        Self { client }
    }

    async fn click(&self, action: AtxAction) -> Result<(), PowerError> {
        self.client.atx_click(action).await.map_err(map_power_error)
    }
}

#[async_trait]
impl PowerBackend for ExternalKvmPower {
    async fn query_status(&mut self) -> Result<PowerState, PowerError> {
        if !self.client.supports_atx() {
            return Err(PowerError::Unsupported(format!(
                "{:?} does not support ATX power control",
                self.client.config().kind
            )));
        }
        Ok(PowerState::unknown())
    }

    async fn cont(&mut self) -> Result<(), PowerError> {
        self.click(AtxAction::Power).await
    }

    async fn system_powerdown(&mut self) -> Result<(), PowerError> {
        self.click(AtxAction::Power).await
    }

    async fn system_reset(&mut self) -> Result<(), PowerError> {
        self.click(AtxAction::Reset).await
    }

    async fn stop(&mut self) -> Result<(), PowerError> {
        self.click(AtxAction::PowerLong).await
    }
}

fn map_power_error(err: KvmBridgeError) -> PowerError {
    match err {
        KvmBridgeError::Unsupported { operation, .. } => PowerError::Unsupported(operation.into()),
        KvmBridgeError::HttpStatus {
            endpoint,
            status,
            body,
        } => PowerError::CommandFailed {
            command: endpoint,
            status: i32::from(status),
            stderr: body,
        },
        other => PowerError::CommandFailed {
            command: "atx_click".to_owned(),
            status: -1,
            stderr: other.to_string(),
        },
    }
}

fn pointer_button_name(button: PointerButton) -> &'static str {
    match button {
        PointerButton::Left => "left",
        PointerButton::Middle => "middle",
        PointerButton::Right => "right",
        PointerButton::Back => "back",
        PointerButton::Forward => "forward",
    }
}

/// Map a USB HID Keyboard/Keypad (page 0x07) usage ID to a Web KeyboardEvent
/// `code` string understood by PiKVM, NanoKVM, and TinyPilot.
fn hid_usage_to_web_key(usage: u8) -> Option<&'static str> {
    let key = match usage {
        0x04 => "KeyA",
        0x05 => "KeyB",
        0x06 => "KeyC",
        0x07 => "KeyD",
        0x08 => "KeyE",
        0x09 => "KeyF",
        0x0A => "KeyG",
        0x0B => "KeyH",
        0x0C => "KeyI",
        0x0D => "KeyJ",
        0x0E => "KeyK",
        0x0F => "KeyL",
        0x10 => "KeyM",
        0x11 => "KeyN",
        0x12 => "KeyO",
        0x13 => "KeyP",
        0x14 => "KeyQ",
        0x15 => "KeyR",
        0x16 => "KeyS",
        0x17 => "KeyT",
        0x18 => "KeyU",
        0x19 => "KeyV",
        0x1A => "KeyW",
        0x1B => "KeyX",
        0x1C => "KeyY",
        0x1D => "KeyZ",
        0x1E => "Digit1",
        0x1F => "Digit2",
        0x20 => "Digit3",
        0x21 => "Digit4",
        0x22 => "Digit5",
        0x23 => "Digit6",
        0x24 => "Digit7",
        0x25 => "Digit8",
        0x26 => "Digit9",
        0x27 => "Digit0",
        0x28 => "Enter",
        0x29 => "Escape",
        0x2A => "Backspace",
        0x2B => "Tab",
        0x2C => "Space",
        0x2D => "Minus",
        0x2E => "Equal",
        0x2F => "BracketLeft",
        0x30 => "BracketRight",
        0x31 | 0x32 => "Backslash",
        0x33 => "Semicolon",
        0x34 => "Quote",
        0x35 => "Backquote",
        0x36 => "Comma",
        0x37 => "Period",
        0x38 => "Slash",
        0x39 => "CapsLock",
        0x3A => "F1",
        0x3B => "F2",
        0x3C => "F3",
        0x3D => "F4",
        0x3E => "F5",
        0x3F => "F6",
        0x40 => "F7",
        0x41 => "F8",
        0x42 => "F9",
        0x43 => "F10",
        0x44 => "F11",
        0x45 => "F12",
        0x46 => "PrintScreen",
        0x47 => "ScrollLock",
        0x48 => "Pause",
        0x49 => "Insert",
        0x4A => "Home",
        0x4B => "PageUp",
        0x4C => "Delete",
        0x4D => "End",
        0x4E => "PageDown",
        0x4F => "ArrowRight",
        0x50 => "ArrowLeft",
        0x51 => "ArrowDown",
        0x52 => "ArrowUp",
        0x53 => "NumLock",
        0x54 => "NumpadDivide",
        0x55 => "NumpadMultiply",
        0x56 => "NumpadSubtract",
        0x57 => "NumpadAdd",
        0x58 => "NumpadEnter",
        0x59 => "Numpad1",
        0x5A => "Numpad2",
        0x5B => "Numpad3",
        0x5C => "Numpad4",
        0x5D => "Numpad5",
        0x5E => "Numpad6",
        0x5F => "Numpad7",
        0x60 => "Numpad8",
        0x61 => "Numpad9",
        0x62 => "Numpad0",
        0x63 => "NumpadDecimal",
        0x65 => "ContextMenu",
        0xE0 => "ControlLeft",
        0xE1 => "ShiftLeft",
        0xE2 => "AltLeft",
        0xE3 => "MetaLeft",
        0xE4 => "ControlRight",
        0xE5 => "ShiftRight",
        0xE6 => "AltRight",
        0xE7 => "MetaRight",
        _ => return None,
    };
    Some(key)
}

// ── Tests ────────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;
    use tokio::sync::mpsc;

    struct MockResponse {
        status_line: &'static str,
        content_type: &'static str,
        body: Vec<u8>,
    }

    async fn spawn_mock_kvm_server(
        responses: Vec<MockResponse>,
    ) -> (String, mpsc::Receiver<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (tx, rx) = mpsc::channel(16);

        tokio::spawn(async move {
            for resp in responses {
                let Ok((mut socket, _)) = listener.accept().await else {
                    break;
                };
                let mut buf = vec![0u8; 8192];
                let n = socket.read(&mut buf).await.unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]).into_owned();
                let _ = tx.send(req).await;

                let header = format!(
                    "HTTP/1.1 {}\r\nContent-Type: {}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    resp.status_line,
                    resp.content_type,
                    resp.body.len()
                );
                let _ = socket.write_all(header.as_bytes()).await;
                let _ = socket.write_all(&resp.body).await;
                let _ = socket.shutdown().await;
            }
        });

        (format!("http://{addr}"), rx)
    }

    fn ok_json(body: &[u8]) -> MockResponse {
        MockResponse {
            status_line: "200 OK",
            content_type: "application/json",
            body: body.to_vec(),
        }
    }

    #[test]
    fn invalid_config_urls_are_rejected() {
        for bad in ["", "   ", "ftp://kvm.local", "kvm.local", "https://"] {
            let cfg = KvmBridgeConfig {
                base_url: bad.to_owned(),
                ..Default::default()
            };
            let err = ExternalKvmClient::new(cfg).unwrap_err();
            assert!(
                matches!(err, KvmBridgeError::InvalidConfig(_)),
                "expected InvalidConfig for {bad:?}, got {err:?}"
            );
            assert_eq!(err.code(), "kvm-bridge.invalid-config");
        }
    }

    #[tokio::test]
    async fn pikvm_snapshot_hid_and_atx() {
        let fake_jpeg = vec![0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x10];
        let (base_url, mut requests) = spawn_mock_kvm_server(vec![
            MockResponse {
                status_line: "200 OK",
                content_type: "image/jpeg",
                body: fake_jpeg.clone(),
            },
            ok_json(br#"{"ok":true}"#),
            ok_json(br#"{"ok":true}"#),
            ok_json(br#"{"ok":true}"#),
        ])
        .await;

        let client = ExternalKvmClient::new(KvmBridgeConfig {
            kind: ExternalKvmKind::PiKvm,
            base_url,
            token: Some("pikvm-secret".to_owned()),
            ..Default::default()
        })
        .unwrap();

        let snap = client.fetch_snapshot().await.unwrap();
        assert_eq!(snap.bytes, fake_jpeg);
        assert_eq!(snap.content_type, "image/jpeg");
        let req1 = requests.recv().await.unwrap();
        assert!(req1.starts_with("GET /api/streamer/snapshot HTTP/1.1"));
        assert!(
            req1.contains("authorization: Bearer pikvm-secret")
                || req1.contains("Authorization: Bearer pikvm-secret")
        );

        client.send_key("KeyA", true).await.unwrap();
        let req2 = requests.recv().await.unwrap();
        assert!(req2.starts_with("POST /api/hid/events/send_key?key=KeyA&state=true HTTP/1.1"));

        client.send_mouse_move(120, -45).await.unwrap();
        let req3 = requests.recv().await.unwrap();
        assert!(req3.starts_with("POST /api/hid/events/send_mouse_move?to_x=120&to_y=-45 HTTP/1.1"));

        client.atx_click(AtxAction::PowerLong).await.unwrap();
        let req4 = requests.recv().await.unwrap();
        assert!(req4.starts_with("POST /api/atx/click?button=power_long HTTP/1.1"));
    }

    #[tokio::test]
    async fn nanokvm_snapshot_and_hid() {
        let fake_png = vec![0x89, 0x50, 0x4E, 0x47];
        let (base_url, mut requests) = spawn_mock_kvm_server(vec![
            MockResponse {
                status_line: "200 OK",
                content_type: "image/png",
                body: fake_png.clone(),
            },
            ok_json(br#"{"code":0}"#),
            ok_json(br#"{"code":0}"#),
            ok_json(br#"{"code":0}"#),
        ])
        .await;

        let client = ExternalKvmClient::new(KvmBridgeConfig {
            kind: ExternalKvmKind::NanoKvm,
            base_url,
            username: Some("admin".to_owned()),
            password: Some("admin".to_owned()),
            ..Default::default()
        })
        .unwrap();

        let snap = client.fetch_snapshot().await.unwrap();
        assert_eq!(snap.bytes, fake_png);
        assert_eq!(snap.content_type, "image/png");
        let req1 = requests.recv().await.unwrap();
        assert!(req1.starts_with("GET /api/vm/screen HTTP/1.1"));

        client.send_key("Enter", false).await.unwrap();
        let req2 = requests.recv().await.unwrap();
        assert!(req2.starts_with("POST /api/hid/key HTTP/1.1"));
        assert!(req2.contains(r#""key":"Enter""#));
        assert!(req2.contains(r#""state":false"#));

        client.send_mouse_move(640, 360).await.unwrap();
        let req3 = requests.recv().await.unwrap();
        assert!(req3.starts_with("POST /api/hid/mouse HTTP/1.1"));
        assert!(req3.contains(r#""x":640"#));
        assert!(req3.contains(r#""y":360"#));

        client.atx_click(AtxAction::Reset).await.unwrap();
        let req4 = requests.recv().await.unwrap();
        assert!(req4.starts_with("POST /api/vm/power HTTP/1.1"));
        assert!(req4.contains(r#""action":"reset""#));
    }

    #[tokio::test]
    async fn ustreamer_snapshot_succeeds_and_hid_is_unsupported() {
        let frame = vec![0xFF, 0xD8, 0xFF, 0xD9];
        let (base_url, mut requests) = spawn_mock_kvm_server(vec![MockResponse {
            status_line: "200 OK",
            content_type: "image/jpeg",
            body: frame.clone(),
        }])
        .await;

        let client = ExternalKvmClient::new(KvmBridgeConfig {
            kind: ExternalKvmKind::UStreamer,
            base_url,
            ..Default::default()
        })
        .unwrap();

        let snap = client.fetch_snapshot().await.unwrap();
        assert_eq!(snap.bytes, frame);
        let req = requests.recv().await.unwrap();
        assert!(req.starts_with("GET /snapshot HTTP/1.1"));

        let key_err = client.send_key("Space", true).await.unwrap_err();
        assert!(matches!(
            key_err,
            KvmBridgeError::Unsupported {
                kind: ExternalKvmKind::UStreamer,
                operation: "send_key"
            }
        ));
        assert_eq!(key_err.code(), "kvm-bridge.unsupported");

        let mouse_err = client.send_mouse_move(10, 20).await.unwrap_err();
        assert!(matches!(
            mouse_err,
            KvmBridgeError::Unsupported {
                kind: ExternalKvmKind::UStreamer,
                operation: "send_mouse_move"
            }
        ));

        let atx_err = client.atx_click(AtxAction::Power).await.unwrap_err();
        assert!(matches!(
            atx_err,
            KvmBridgeError::Unsupported {
                kind: ExternalKvmKind::UStreamer,
                operation: "atx_click"
            }
        ));
    }

    #[tokio::test]
    async fn non_2xx_and_unreachable_return_typed_errors() {
        let oversized_body = vec![b'x'; MAX_KVM_ERROR_BODY_BYTES + 1024];
        let (base_url, _requests) = spawn_mock_kvm_server(vec![MockResponse {
            status_line: "502 Bad Gateway",
            content_type: "text/plain",
            body: oversized_body,
        }])
        .await;

        let client = ExternalKvmClient::new(KvmBridgeConfig {
            kind: ExternalKvmKind::TinyPilot,
            base_url,
            ..Default::default()
        })
        .unwrap();

        let status_err = client.fetch_snapshot().await.unwrap_err();
        match &status_err {
            KvmBridgeError::HttpStatus {
                status: 502, body, ..
            } => {
                assert!(body.contains("response body truncated"));
                assert!(body.len() < MAX_KVM_ERROR_BODY_BYTES + 128);
            }
            other => panic!("unexpected error: {other:?}"),
        }
        assert_eq!(status_err.code(), "kvm-bridge.http-status");

        // Bind and immediately drop a TcpListener so the port is guaranteed unused.
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let unused_addr = listener.local_addr().unwrap();
        drop(listener);

        let unreachable_client = ExternalKvmClient::new(KvmBridgeConfig {
            kind: ExternalKvmKind::PiKvm,
            base_url: format!("http://{unused_addr}"),
            timeout: Duration::from_secs(2),
            ..Default::default()
        })
        .unwrap();

        let err = unreachable_client.fetch_snapshot().await.unwrap_err();
        assert!(err.is_unreachable(), "expected unreachable, got {err:?}");
        assert_eq!(err.code(), "kvm-bridge.unreachable");
    }

    #[tokio::test]
    async fn external_kvm_input_sink_forwards_key_pointer_button_and_release_all() {
        let (base_url, mut requests) = spawn_mock_kvm_server(vec![
            ok_json(br#"{"ok":true}"#),
            ok_json(br#"{"ok":true}"#),
            ok_json(br#"{"ok":true}"#),
            ok_json(br#"{"ok":true}"#),
            ok_json(br#"{"ok":true}"#),
        ])
        .await;

        let client = ExternalKvmClient::new(KvmBridgeConfig {
            kind: ExternalKvmKind::PiKvm,
            base_url,
            ..Default::default()
        })
        .unwrap();
        let sink = ExternalKvmInputSink::new(client);

        let cap = sink.input_capability();
        assert!(cap.keyboard);
        assert!(cap.mouse_absolute);
        assert!(!cap.mouse_relative);
        assert!(cap.release_all);

        sink.submit(&InputEvent::Key {
            code: 0x04,
            down: true,
            modifiers: KeyModifiers::default(),
        })
        .unwrap();
        assert!(sink.held().has_key(0x04));

        sink.submit(&InputEvent::PointerAbsolute {
            display_id: None,
            x: 100,
            y: 200,
        })
        .unwrap();
        assert_eq!(sink.held().pointer, Some(AbsolutePoint { x: 100, y: 200 }));

        sink.submit(&InputEvent::Button {
            button: PointerButton::Left,
            down: true,
        })
        .unwrap();
        assert!(sink.held().has_button(PointerButton::Left));

        sink.release_all().unwrap();
        assert!(sink.held().is_empty());

        let r1 = tokio::time::timeout(Duration::from_secs(2), requests.recv())
            .await
            .unwrap()
            .unwrap();
        assert!(r1.starts_with("POST /api/hid/events/send_key?key=KeyA&state=true HTTP/1.1"));

        let r2 = tokio::time::timeout(Duration::from_secs(2), requests.recv())
            .await
            .unwrap()
            .unwrap();
        assert!(r2.starts_with("POST /api/hid/events/send_mouse_move?to_x=100&to_y=200 HTTP/1.1"));

        let r3 = tokio::time::timeout(Duration::from_secs(2), requests.recv())
            .await
            .unwrap()
            .unwrap();
        assert!(r3
            .starts_with("POST /api/hid/events/send_mouse_button?button=left&state=true HTTP/1.1"));

        // release_all emits key-up for KeyA and button-up for left
        let mut release_reqs = [
            tokio::time::timeout(Duration::from_secs(2), requests.recv())
                .await
                .unwrap()
                .unwrap(),
            tokio::time::timeout(Duration::from_secs(2), requests.recv())
                .await
                .unwrap()
                .unwrap(),
        ];
        release_reqs.sort();
        assert!(release_reqs
            .iter()
            .any(|r| r.starts_with("POST /api/hid/events/send_key?key=KeyA&state=false HTTP/1.1")));
        assert!(release_reqs.iter().any(|r| r.starts_with(
            "POST /api/hid/events/send_mouse_button?button=left&state=false HTTP/1.1"
        )));
    }

    #[tokio::test]
    async fn ustreamer_input_sink_reports_no_hid_and_rejects_events() {
        let client = ExternalKvmClient::new(KvmBridgeConfig {
            kind: ExternalKvmKind::UStreamer,
            base_url: "http://127.0.0.1:9001".to_owned(),
            ..Default::default()
        })
        .unwrap();
        let sink = ExternalKvmInputSink::new(client);

        assert_eq!(sink.input_capability(), InputCapability::default());
        let err = sink
            .submit(&InputEvent::Key {
                code: 0x04,
                down: true,
                modifiers: KeyModifiers::default(),
            })
            .unwrap_err();
        assert_eq!(err.code, input_codes::UNSUPPORTED);
        // release_all remains safe and idempotent.
        sink.release_all().unwrap();
    }

    #[tokio::test]
    async fn external_kvm_power_maps_actions_to_atx_clicks() {
        let (base_url, mut requests) = spawn_mock_kvm_server(vec![
            ok_json(br#"{"ok":true}"#),
            ok_json(br#"{"ok":true}"#),
            ok_json(br#"{"ok":true}"#),
            ok_json(br#"{"ok":true}"#),
        ])
        .await;

        let client = ExternalKvmClient::new(KvmBridgeConfig {
            kind: ExternalKvmKind::PiKvm,
            base_url,
            ..Default::default()
        })
        .unwrap();
        let mut power = ExternalKvmPower::new(client);

        assert_eq!(power.query_status().await.unwrap(), PowerState::unknown());

        power.cont().await.unwrap();
        assert!(requests
            .recv()
            .await
            .unwrap()
            .starts_with("POST /api/atx/click?button=power HTTP/1.1"));

        power.system_powerdown().await.unwrap();
        assert!(requests
            .recv()
            .await
            .unwrap()
            .starts_with("POST /api/atx/click?button=power HTTP/1.1"));

        power.stop().await.unwrap();
        assert!(requests
            .recv()
            .await
            .unwrap()
            .starts_with("POST /api/atx/click?button=power_long HTTP/1.1"));

        power.system_reset().await.unwrap();
        assert!(requests
            .recv()
            .await
            .unwrap()
            .starts_with("POST /api/atx/click?button=reset HTTP/1.1"));

        let ustreamer_client = ExternalKvmClient::new(KvmBridgeConfig {
            kind: ExternalKvmKind::UStreamer,
            base_url: "http://127.0.0.1:9002".to_owned(),
            ..Default::default()
        })
        .unwrap();
        let mut ustreamer_power = ExternalKvmPower::new(ustreamer_client);
        let err = ustreamer_power.query_status().await.unwrap_err();
        assert!(matches!(err, PowerError::Unsupported(_)));
    }

    #[tokio::test]
    async fn fetch_jpeg_snapshot_validates_jpeg_and_rejects_png() {
        let fake_jpeg = vec![0xFF, 0xD8, 0xFF, 0xE0];
        let fake_png = vec![0x89, 0x50, 0x4E, 0x47];
        let (base_url, _requests) = spawn_mock_kvm_server(vec![
            MockResponse {
                status_line: "200 OK",
                content_type: "image/jpeg",
                body: fake_jpeg.clone(),
            },
            MockResponse {
                status_line: "200 OK",
                content_type: "image/png",
                body: fake_png,
            },
        ])
        .await;

        let client = ExternalKvmClient::new(KvmBridgeConfig {
            kind: ExternalKvmKind::PiKvm,
            base_url,
            ..Default::default()
        })
        .unwrap();

        assert_eq!(client.fetch_jpeg_snapshot().await.unwrap(), fake_jpeg);
        let err = client.fetch_jpeg_snapshot().await.unwrap_err();
        assert_eq!(err.code(), "kvm-bridge.invalid-response");
    }
}
