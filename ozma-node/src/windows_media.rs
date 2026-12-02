// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Windows Global System Media Transport Controls (GSMTC) adapter.
//!
//! GSMTC is independent of the Core Audio graph. Players may publish no
//! session, incomplete metadata, or only a subset of transport controls. This
//! adapter does not provide artwork, timeline seeking, or app-to-route binding.
//! Session IDs are snapshot-scoped because GSMTC exposes no durable session ID;
//! callers should refresh inventory before sending a command.

use std::collections::HashMap;
use std::thread;

use ozma_audio::{
    AudioMediaCommandResult, AudioMediaSession, MediaPlaybackState, MediaTransportAction,
    MediaTransportCapabilities,
};
use windows::Media::Control::{
    GlobalSystemMediaTransportControlsSession, GlobalSystemMediaTransportControlsSessionManager,
    GlobalSystemMediaTransportControlsSessionPlaybackStatus,
};
use windows::Win32::System::WinRT::{RoInitialize, RoUninitialize, RO_INIT_MULTITHREADED};

/// Asynchronous, stateless access to the current Windows media sessions.
///
/// Every request runs on a blocking worker with its own WinRT MTA apartment.
/// No WinRT objects are shared across calls or Tokio threads.
#[derive(Clone, Copy, Debug, Default)]
pub struct GsmTcService;

impl GsmTcService {
    /// Enumerate cooperating media sessions and the controls each advertises.
    pub async fn sessions(&self) -> Result<Vec<AudioMediaSession>, String> {
        run_in_winrt_worker(|| {
            let manager = manager()?;
            let current_app = manager
                .GetCurrentSession()
                .ok()
                .and_then(|session| session.SourceAppUserModelId().ok())
                .map(|id| id.to_string_lossy());
            let sessions = manager
                .GetSessions()
                .map_err(|error| format!("GSMTC session enumeration failed: {error}"))?;
            let count = sessions
                .Size()
                .map_err(|error| format!("GSMTC session count failed: {error}"))?;
            let mut occurrences = HashMap::<String, usize>::new();
            let mut snapshots = Vec::with_capacity(count as usize);
            for index in 0..count {
                let session = sessions
                    .GetAt(index)
                    .map_err(|error| format!("GSMTC session {index} could not be read: {error}"))?;
                let snapshot =
                    snapshot_session(&session, &mut occurrences, current_app.as_deref())?;
                snapshots.push(snapshot);
            }
            Ok(snapshots)
        })
        .await
    }

    /// Send a command to a currently enumerated session.
    ///
    /// `accepted` is the boolean returned by Windows. It indicates request
    /// acceptance, not proof that playback state subsequently changed.
    pub async fn command(
        &self,
        session_id: String,
        action: MediaTransportAction,
    ) -> Result<AudioMediaCommandResult, String> {
        run_in_winrt_worker(move || {
            let manager = manager()?;
            let sessions = manager
                .GetSessions()
                .map_err(|error| format!("GSMTC session enumeration failed: {error}"))?;
            let count = sessions
                .Size()
                .map_err(|error| format!("GSMTC session count failed: {error}"))?;
            let mut occurrences = HashMap::<String, usize>::new();
            let mut selected = None;
            for index in 0..count {
                let session = sessions
                    .GetAt(index)
                    .map_err(|error| format!("GSMTC session {index} could not be read: {error}"))?;
                let snapshot = snapshot_session(&session, &mut occurrences, None)?;
                if snapshot.id == session_id {
                    selected = Some((session, snapshot));
                    break;
                }
            }
            let Some((session, snapshot)) = selected else {
                return Err(format!(
                    "GSMTC session `{session_id}` is no longer available"
                ));
            };
            if !snapshot.capabilities_available {
                return Err(
                    "Windows could not determine the target session's command support".to_owned(),
                );
            }
            let capabilities = snapshot.capabilities;
            let supported = match action {
                MediaTransportAction::Play => capabilities.play,
                MediaTransportAction::Pause => capabilities.pause,
                MediaTransportAction::TogglePlayPause => capabilities.toggle_play_pause,
                MediaTransportAction::Next => capabilities.next,
                MediaTransportAction::Previous => capabilities.previous,
            };
            if !supported {
                return Ok(AudioMediaCommandResult {
                    action,
                    supported: false,
                    accepted: false,
                    detail: Some("the target session does not advertise this command".to_owned()),
                });
            }
            let accepted = send_command(&session, action)?;
            Ok(AudioMediaCommandResult {
                action,
                supported: true,
                accepted,
                detail: (!accepted).then(|| "Windows did not accept the command".to_owned()),
            })
        })
        .await
    }
}

async fn run_in_winrt_worker<T, F>(operation: F) -> Result<T, String>
where
    T: Send + 'static,
    F: FnOnce() -> Result<T, String> + Send + 'static,
{
    let (result_tx, result_rx) = tokio::sync::oneshot::channel();
    thread::Builder::new()
        .name("ozma-gstmtc-mta".to_owned())
        .spawn(move || {
            let result = WinRtApartment::initialize().and_then(|_apartment| operation());
            let _ = result_tx.send(result);
        })
        .map_err(|error| format!("could not start GSMTC worker: {error}"))?;
    result_rx
        .await
        .map_err(|error| format!("GSMTC worker stopped unexpectedly: {error}"))?
}

struct WinRtApartment;

impl WinRtApartment {
    fn initialize() -> Result<Self, String> {
        unsafe { RoInitialize(RO_INIT_MULTITHREADED) }
            .map_err(|error| format!("WinRT MTA initialization failed: {error}"))?;
        Ok(Self)
    }
}

impl Drop for WinRtApartment {
    fn drop(&mut self) {
        unsafe { RoUninitialize() };
    }
}

fn manager() -> Result<GlobalSystemMediaTransportControlsSessionManager, String> {
    GlobalSystemMediaTransportControlsSessionManager::RequestAsync()
        .and_then(|operation| operation.get())
        .map_err(|error| format!("GSMTC manager request failed: {error}"))
}

fn snapshot_session(
    session: &GlobalSystemMediaTransportControlsSession,
    occurrences: &mut HashMap<String, usize>,
    current_app: Option<&str>,
) -> Result<AudioMediaSession, String> {
    let application_id = session
        .SourceAppUserModelId()
        .ok()
        .map(|id| id.to_string_lossy());
    let app_key = application_id
        .clone()
        .filter(|id| !id.is_empty())
        .unwrap_or_else(|| "unknown".to_owned());
    let ordinal = occurrences.entry(app_key.clone()).or_default();
    let session_ordinal = *ordinal;
    *ordinal += 1;
    let id = format!("windows.gstmtc:{app_key}:{session_ordinal}");

    let properties = session
        .TryGetMediaPropertiesAsync()
        .ok()
        .and_then(|operation| operation.get().ok());
    let (title, artist, album) = if let Some(properties) = properties {
        (
            properties.Title().ok().map(|value| value.to_string_lossy()),
            properties
                .Artist()
                .ok()
                .map(|value| value.to_string_lossy()),
            properties
                .AlbumTitle()
                .ok()
                .map(|value| value.to_string_lossy()),
        )
    } else {
        (None, None, None)
    };
    let playback_info = session.GetPlaybackInfo().ok();
    let playback_state = playback_info
        .as_ref()
        .and_then(|info| info.PlaybackStatus().ok())
        .map(map_playback_state)
        .unwrap_or_default();
    let controls = playback_info.as_ref().and_then(|info| info.Controls().ok());
    let capabilities_available = controls.is_some();
    let capabilities = controls
        .map(|controls| MediaTransportCapabilities {
            play: controls.IsPlayEnabled().unwrap_or(false),
            pause: controls.IsPauseEnabled().unwrap_or(false),
            toggle_play_pause: controls.IsPlayPauseToggleEnabled().unwrap_or(false),
            next: controls.IsNextEnabled().unwrap_or(false),
            previous: controls.IsPreviousEnabled().unwrap_or(false),
        })
        .unwrap_or_default();
    let is_current = application_id
        .as_deref()
        .zip(current_app)
        .is_some_and(|(app, current)| app == current);

    Ok(AudioMediaSession {
        id,
        application_id,
        title,
        artist,
        album,
        playback_state,
        capabilities,
        capabilities_available,
        is_current,
    })
}

fn map_playback_state(
    status: GlobalSystemMediaTransportControlsSessionPlaybackStatus,
) -> MediaPlaybackState {
    use GlobalSystemMediaTransportControlsSessionPlaybackStatus as Status;
    match status {
        Status::Closed => MediaPlaybackState::Closed,
        Status::Opened => MediaPlaybackState::Opened,
        Status::Changing => MediaPlaybackState::Changing,
        Status::Stopped => MediaPlaybackState::Stopped,
        Status::Playing => MediaPlaybackState::Playing,
        Status::Paused => MediaPlaybackState::Paused,
        _ => MediaPlaybackState::Unknown,
    }
}

fn send_command(
    session: &GlobalSystemMediaTransportControlsSession,
    action: MediaTransportAction,
) -> Result<bool, String> {
    let operation = match action {
        MediaTransportAction::Play => session.TryPlayAsync(),
        MediaTransportAction::Pause => session.TryPauseAsync(),
        MediaTransportAction::TogglePlayPause => session.TryTogglePlayPauseAsync(),
        MediaTransportAction::Next => session.TrySkipNextAsync(),
        MediaTransportAction::Previous => session.TrySkipPreviousAsync(),
    }
    .map_err(|error| format!("GSMTC {action:?} request failed: {error}"))?;
    operation
        .get()
        .map_err(|error| format!("GSMTC {action:?} completion failed: {error}"))
}
