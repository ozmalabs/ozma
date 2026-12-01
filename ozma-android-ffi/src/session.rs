// SPDX-License-Identifier: AGPL-3.0-only
//! Session state wrapper around `ozma-client-core` for the Android FFI layer.

use ozma_client_core::{VideoAssembler, VideoAssemblyError, VideoFrame};
use ozma_protocol::input::InputEvent;
use ozma_transport::CloseReason;
use serde::{Deserialize, Serialize};

use crate::input::{BiosMacro, InputTranslator, MobileKeyEvent, MobileTouchEvent, PointerMode};

/// Lifecycle phase of an Android Ozma KVM/display session.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionPhase {
    Idle,
    Connecting,
    Active,
    Closed,
    Failed,
}

/// Configuration used to initialize an [`AndroidSession`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AndroidSessionConfig {
    pub endpoint: String,
    pub target_width: u32,
    pub target_height: u32,
    #[serde(default)]
    pub pointer_mode: PointerMode,
    #[serde(default)]
    pub display_id: Option<String>,
}

/// Serializable status snapshot exposed to Kotlin/UI.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionSnapshot {
    pub endpoint: String,
    pub phase: SessionPhase,
    pub pointer_mode: PointerMode,
    pub target_width: u32,
    pub target_height: u32,
    pub frames_assembled: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
}

/// Stateful session wrapper combining `ozma-client-core` media reassembly
/// and mobile input translation.
pub struct AndroidSession {
    config: AndroidSessionConfig,
    phase: SessionPhase,
    translator: InputTranslator,
    video_assembler: VideoAssembler,
    frames_assembled: u64,
    last_error: Option<String>,
    close_reason: Option<CloseReason>,
}

impl AndroidSession {
    /// Creates a new idle [`AndroidSession`] from the given configuration.
    pub fn new(config: AndroidSessionConfig) -> Self {
        let mut translator = InputTranslator::new(
            config.pointer_mode,
            config.target_width,
            config.target_height,
        );
        if let Some(ref display_id) = config.display_id {
            translator = translator.with_display_id(display_id.clone());
        }

        Self {
            config,
            phase: SessionPhase::Idle,
            translator,
            video_assembler: VideoAssembler::default(),
            frames_assembled: 0,
            last_error: None,
            close_reason: None,
        }
    }

    pub fn phase(&self) -> SessionPhase {
        self.phase
    }

    pub fn close_reason(&self) -> Option<&CloseReason> {
        self.close_reason.as_ref()
    }

    pub fn set_pointer_mode(&mut self, mode: PointerMode) {
        self.config.pointer_mode = mode;
        self.translator.mode = mode;
    }

    pub fn set_display_dimensions(&mut self, width: u32, height: u32) {
        self.config.target_width = width;
        self.config.target_height = height;
        self.translator.target_width = width;
        self.translator.target_height = height;
    }

    pub fn mark_connecting(&mut self) {
        self.phase = SessionPhase::Connecting;
        self.last_error = None;
    }

    pub fn mark_active(&mut self) {
        self.phase = SessionPhase::Active;
        self.last_error = None;
    }

    pub fn mark_closed(&mut self, reason: CloseReason) {
        self.phase = SessionPhase::Closed;
        self.close_reason = Some(reason);
    }

    pub fn mark_failed(&mut self, error: impl Into<String>) {
        self.phase = SessionPhase::Failed;
        self.last_error = Some(error.into());
    }

    pub fn translate_touch(&self, event: &MobileTouchEvent) -> Vec<InputEvent> {
        if self.phase == SessionPhase::Closed || self.phase == SessionPhase::Failed {
            return Vec::new();
        }
        self.translator.translate_touch(event)
    }

    pub fn translate_key(&mut self, event: &MobileKeyEvent) -> Option<InputEvent> {
        if self.phase == SessionPhase::Closed || self.phase == SessionPhase::Failed {
            return None;
        }
        self.translator.translate_key(event)
    }

    pub fn translate_macro(&self, macro_kind: BiosMacro) -> Vec<InputEvent> {
        if self.phase == SessionPhase::Closed || self.phase == SessionPhase::Failed {
            return Vec::new();
        }
        self.translator.translate_macro(macro_kind)
    }

    /// Feeds one unreliable video datagram into `ozma_client_core::VideoAssembler`.
    pub fn push_video_datagram(
        &mut self,
        datagram: &[u8],
    ) -> Result<Option<VideoFrame>, VideoAssemblyError> {
        let frame = self.video_assembler.push(datagram)?;
        if frame.is_some() {
            self.frames_assembled = self.frames_assembled.saturating_add(1);
        }
        Ok(frame)
    }

    pub fn frames_assembled(&self) -> u64 {
        self.frames_assembled
    }

    pub fn snapshot(&self) -> SessionSnapshot {
        SessionSnapshot {
            endpoint: self.config.endpoint.clone(),
            phase: self.phase,
            pointer_mode: self.config.pointer_mode,
            target_width: self.config.target_width,
            target_height: self.config.target_height,
            frames_assembled: self.frames_assembled,
            last_error: self.last_error.clone(),
        }
    }
}

/// Builds a multi-threaded Tokio runtime suitable for driving `ozma-transport`
/// QUIC sessions on Android.
pub fn build_tokio_runtime() -> std::io::Result<tokio::runtime::Runtime> {
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .thread_name("ozma-android-net")
        .build()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::input::TouchAction;

    #[test]
    fn session_lifecycle_and_mode_switching() {
        let mut session = AndroidSession::new(AndroidSessionConfig {
            endpoint: "10.200.1.5:7443".to_string(),
            target_width: 1920,
            target_height: 1080,
            pointer_mode: PointerMode::DirectTouch,
            display_id: Some("main".to_string()),
        });

        assert_eq!(session.phase(), SessionPhase::Idle);
        session.mark_connecting();
        assert_eq!(session.phase(), SessionPhase::Connecting);
        session.mark_active();
        assert_eq!(session.phase(), SessionPhase::Active);

        let touch = MobileTouchEvent {
            action: TouchAction::Down,
            x: 0.5,
            y: 0.5,
            pointer_count: 1,
            button: None,
        };
        assert_eq!(session.translate_touch(&touch).len(), 2);

        session.set_pointer_mode(PointerMode::ViewOnly);
        assert!(session.translate_touch(&touch).is_empty());

        session.mark_closed(CloseReason::LocalShutdown);
        assert_eq!(session.phase(), SessionPhase::Closed);
        assert_eq!(session.snapshot().frames_assembled, 0);
    }
}
