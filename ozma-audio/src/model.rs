// SPDX-License-Identifier: AGPL-3.0-only
//! Backend-neutral audio graph values.
//!
//! These DTOs separate durable Ozma IDs from transient IDs assigned by an
//! operating-system audio backend. They describe observed state and desired
//! route intent; they do not create or mutate an audio graph.

use serde::{Deserialize, Serialize};

/// A snapshot of one or more audio backends in the Ozma graph.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct AudioGraph {
    /// Version of this serialized graph contract.
    pub schema_version: u16,
    /// Backends that contribute objects to this graph and their health.
    pub backends: Vec<AudioBackendState>,
    /// Discovered physical, virtual, and network audio endpoints.
    pub endpoints: Vec<AudioEndpoint>,
    /// Discovered application streams.
    pub streams: Vec<AudioStream>,
    /// Discovered media-control sessions, independent of audio graph routes.
    #[serde(default)]
    pub media_sessions: Vec<AudioMediaSession>,
    /// Desired routes and their current runtime realization.
    pub routes: Vec<AudioRoute>,
    /// System defaults and Ozma's policy for handling default changes.
    pub defaults: AudioDefaultDevices,
    /// Endpoint/default changes observed between graph snapshots, when supported.
    #[serde(default)]
    pub changes: AudioGraphChanges,
    /// True when the snapshot was bounded and some objects were omitted.
    pub truncated: bool,
}

/// Changes noticed by comparing successive graph snapshots in one process.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AudioGraphChanges {
    /// False until a prior snapshot exists for comparison.
    #[serde(default)]
    pub observed: bool,
    /// Stable endpoint IDs first seen since the previous snapshot.
    #[serde(default)]
    pub endpoints_added: Vec<String>,
    /// Stable endpoint IDs absent since the previous snapshot.
    #[serde(default)]
    pub endpoints_removed: Vec<String>,
    /// Stable endpoint IDs whose active/inactive state changed.
    #[serde(default)]
    pub endpoint_states_changed: Vec<String>,
    /// The OS-reported input or output default changed since the prior snapshot.
    #[serde(default)]
    pub system_defaults_changed: bool,
    /// MMDevice endpoint notifications received since the prior graph read.
    /// This is separate from the snapshot-to-snapshot fields above.
    #[serde(default)]
    pub notifications: AudioEndpointNotificationStatus,
}

/// Availability and bounded event journal for native endpoint notifications.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AudioEndpointNotificationStatus {
    #[serde(default)]
    pub status: AudioEndpointNotificationAvailability,
    pub detail: Option<String>,
    /// Cumulative callbacks omitted because the bounded journal was full.
    pub dropped_events: u64,
    /// Recent callbacks since the previous graph snapshot, oldest first.
    pub events: Vec<AudioEndpointNotificationEvent>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AudioEndpointNotificationAvailability {
    Starting,
    Available,
    #[default]
    Unavailable,
}

/// A native MMDevice lifecycle/default event, kept separate from polling diffs.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AudioEndpointNotificationEvent {
    pub kind: AudioEndpointNotificationKind,
    /// Stable namespaced endpoint ID when Windows supplied one.
    pub endpoint_id: Option<String>,
    pub direction: Option<AudioDirection>,
    pub role: Option<AudioDeviceRole>,
    pub active: Option<bool>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AudioEndpointNotificationKind {
    DeviceAdded,
    DeviceRemoved,
    StateChanged,
    DefaultChanged,
}

/// Health and broad capabilities of one graph adapter.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AudioBackendState {
    /// Stable, namespaced backend ID such as `windows.wasapi`.
    pub id: String,
    /// Human-facing backend name.
    pub name: String,
    /// Backend health and availability.
    pub runtime: AudioRuntime,
    /// Operations this backend can provide in general.
    pub capabilities: AudioCapabilities,
}

/// A durable Ozma endpoint backed by a runtime audio object when available.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AudioEndpoint {
    /// Stable Ozma identity. Never use a backend's transient object index here.
    pub id: String,
    /// User-facing endpoint name.
    pub name: String,
    /// Physical, virtual, or network endpoint kind.
    pub kind: AudioEndpointKind,
    /// Signal direction supported by this endpoint.
    pub direction: AudioDirection,
    /// Whether the operating system currently reports this endpoint active.
    #[serde(default)]
    pub active: bool,
    /// Core Audio roles that currently select this endpoint as a system default.
    #[serde(default)]
    pub default_roles: Vec<AudioDeviceRole>,
    /// Native channel configuration read from the endpoint topology when exposed.
    #[serde(default)]
    pub native_channel_configuration: Option<AudioNativeChannelConfiguration>,
    /// Current shared-mode mix format returned by the Windows endpoint, when
    /// the backend can read it. This is not a list of all supported formats.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shared_mode_mix_format: Option<AudioEndpointMixFormat>,
    /// Current Core Audio endpoint peak meter when the backend exposes it.
    /// This is a snapshot observation, not route realization or acoustic output.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub meter: Option<AudioEndpointMeter>,
    /// Operations exposed by the active backend for this endpoint.
    pub capabilities: AudioCapabilities,
    /// Current backend object and realization state, if present.
    pub runtime: AudioRuntime,
}

/// One endpoint's current shared-mode mix format.
///
/// For Windows this mirrors the useful fields from
/// `IAudioClient::GetMixFormat`. It describes the current shared-mode engine
/// format only; it does not enumerate formats accepted by the endpoint.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AudioEndpointMixFormat {
    pub format_tag: u16,
    pub channels: u16,
    pub sample_rate_hz: u32,
    pub bits_per_sample: u16,
    pub block_align: u16,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub valid_bits_per_sample: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub channel_mask: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sub_format_guid: Option<String>,
}

impl AudioEndpointMixFormat {
    /// Whether this known PCM format can be fed to a shared-mode WASAPI
    /// renderer using `AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM` without changing
    /// the declared channel layout. Sample rate and PCM encoding may differ;
    /// channel count and speaker positions must agree.
    pub fn supports_shared_mode_autoconvert_from(&self, input: &Self) -> bool {
        fn canonical_mask(format: &AudioEndpointMixFormat) -> Option<u32> {
            if let Some(mask) = format.channel_mask {
                if mask != 0 {
                    if mask & !0x0003_ffff != 0 || mask.count_ones() != u32::from(format.channels) {
                        return None;
                    }
                    return Some(mask);
                }
            }
            match format.channels {
                1 => Some(0x4), // front center
                2 => Some(0x3), // front left + front right
                _ => None,
            }
        }

        fn known_pcm(format: &AudioEndpointMixFormat) -> bool {
            if !(8_000..=192_000).contains(&format.sample_rate_hz)
                || !(1..=8).contains(&format.channels)
                || format.block_align == 0
            {
                return false;
            }
            let bits_supported = match format.format_tag {
                1 => matches!(format.bits_per_sample, 16 | 24 | 32),
                3 => format.bits_per_sample == 32,
                0xfffe => {
                    format.valid_bits_per_sample == Some(format.bits_per_sample)
                        && matches!(
                            (format.sub_format_guid.as_deref(), format.bits_per_sample),
                            (Some("00000001-0000-0010-8000-00aa00389b71"), 16 | 24 | 32)
                                | (Some("00000003-0000-0010-8000-00aa00389b71"), 32)
                        )
                }
                _ => false,
            };
            bits_supported
                && format.channels.checked_mul(format.bits_per_sample / 8)
                    == Some(format.block_align)
                && canonical_mask(format).is_some()
        }

        known_pcm(self)
            && known_pcm(input)
            && self.channels == input.channels
            && canonical_mask(self) == canonical_mask(input)
    }

    /// Parse the fixed WAVEFORMATEX prefix and, when present, the standard
    /// WAVEFORMATEXTENSIBLE fields from Windows' native little-endian layout.
    /// Unknown extension payload is ignored. Malformed/truncated input is
    /// rejected instead of being reported as an endpoint format.
    pub fn from_wave_format_bytes(bytes: &[u8]) -> Option<Self> {
        fn read_u16(bytes: &[u8], offset: usize) -> Option<u16> {
            Some(u16::from_le_bytes(
                bytes.get(offset..offset + 2)?.try_into().ok()?,
            ))
        }
        fn read_u32(bytes: &[u8], offset: usize) -> Option<u32> {
            Some(u32::from_le_bytes(
                bytes.get(offset..offset + 4)?.try_into().ok()?,
            ))
        }

        const WAVE_FORMAT_EXTENSIBLE: u16 = 0xfffe;
        const WAVEFORMATEX_BYTES: usize = 18;
        const EXTENSIBLE_BYTES: usize = 40;

        if bytes.len() < WAVEFORMATEX_BYTES {
            return None;
        }
        let format_tag = read_u16(bytes, 0)?;
        let extension_bytes = read_u16(bytes, 16)? as usize;
        let (valid_bits_per_sample, channel_mask, sub_format_guid) = if format_tag
            == WAVE_FORMAT_EXTENSIBLE
        {
            if extension_bytes < 22 || bytes.len() < EXTENSIBLE_BYTES {
                return None;
            }
            let guid = &bytes[24..40];
            let data1 = u32::from_le_bytes(guid[0..4].try_into().ok()?);
            let data2 = u16::from_le_bytes(guid[4..6].try_into().ok()?);
            let data3 = u16::from_le_bytes(guid[6..8].try_into().ok()?);
            let data4 = &guid[8..16];
            (
                    Some(read_u16(bytes, 18)?),
                    Some(read_u32(bytes, 20)?),
                    Some(format!(
                        "{data1:08x}-{data2:04x}-{data3:04x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
                        data4[0], data4[1], data4[2], data4[3], data4[4], data4[5], data4[6], data4[7]
                    )),
                )
        } else {
            (None, None, None)
        };

        Some(Self {
            format_tag,
            channels: read_u16(bytes, 2)?,
            sample_rate_hz: read_u32(bytes, 4)?,
            bits_per_sample: read_u16(bytes, 14)?,
            block_align: read_u16(bytes, 12)?,
            valid_bits_per_sample,
            channel_mask,
            sub_format_guid,
        })
    }
}

/// Availability of one endpoint meter read in the current graph snapshot.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AudioEndpointMeterStatus {
    Available,
    Unsupported,
    Unavailable,
}

/// Normalized endpoint peak values from one Core Audio metering period.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AudioEndpointMeter {
    pub status: AudioEndpointMeterStatus,
    /// Overall normalized peak in 0.0..=1.0. Present only when available.
    pub overall_peak: Option<f32>,
    /// Per-channel normalized peaks, in backend channel order, capped at 8.
    pub channel_peaks: Vec<f32>,
    /// Whether the endpoint reports a hardware peak meter. `false` means
    /// Core Audio's software meter is used where supported.
    pub hardware_meter_supported: Option<bool>,
    /// Short reason when this snapshot could not provide a reading.
    pub detail: Option<String>,
}

impl AudioEndpointMeter {
    pub const MAX_CHANNELS: usize = 8;

    pub fn available(
        overall_peak: f32,
        channel_peaks: Vec<f32>,
        hardware_meter_supported: Option<bool>,
    ) -> Result<Self, &'static str> {
        if !valid_peak(overall_peak) {
            return Err("overall peak must be finite and within 0.0..=1.0");
        }
        if channel_peaks.is_empty() || channel_peaks.len() > Self::MAX_CHANNELS {
            return Err("meter channel count must be between 1 and 8");
        }
        if channel_peaks.iter().any(|peak| !valid_peak(*peak)) {
            return Err("channel peaks must be finite and within 0.0..=1.0");
        }
        Ok(Self {
            status: AudioEndpointMeterStatus::Available,
            overall_peak: Some(overall_peak),
            channel_peaks,
            hardware_meter_supported,
            detail: None,
        })
    }

    pub fn unsupported(detail: &'static str) -> Self {
        Self::without_sample(AudioEndpointMeterStatus::Unsupported, detail)
    }

    pub fn unavailable(detail: &'static str) -> Self {
        Self::without_sample(AudioEndpointMeterStatus::Unavailable, detail)
    }

    fn without_sample(status: AudioEndpointMeterStatus, detail: &'static str) -> Self {
        Self {
            status,
            overall_peak: None,
            channel_peaks: Vec::new(),
            hardware_meter_supported: None,
            detail: Some(detail.to_owned()),
        }
    }
}

fn valid_peak(peak: f32) -> bool {
    peak.is_finite() && (0.0..=1.0).contains(&peak)
}

#[cfg(test)]
mod endpoint_meter_tests {
    use super::{AudioEndpointMeter, AudioEndpointMeterStatus};

    #[test]
    fn endpoint_meter_accepts_only_bounded_normalized_channel_values() {
        let meter = AudioEndpointMeter::available(0.75, vec![0.25, 0.75], Some(false))
            .expect("valid software meter");
        assert_eq!(meter.status, AudioEndpointMeterStatus::Available);
        assert_eq!(meter.overall_peak, Some(0.75));
        assert_eq!(meter.channel_peaks, [0.25, 0.75]);
        assert_eq!(meter.hardware_meter_supported, Some(false));

        assert!(AudioEndpointMeter::available(f32::NAN, vec![0.0], None).is_err());
        assert!(AudioEndpointMeter::available(1.01, vec![0.0], None).is_err());
        assert!(AudioEndpointMeter::available(0.0, vec![], None).is_err());
        assert!(AudioEndpointMeter::available(0.0, vec![0.0; 9], None).is_err());
        assert!(AudioEndpointMeter::available(0.0, vec![f32::INFINITY], None).is_err());
    }

    #[test]
    fn unsupported_and_unavailable_meters_never_look_like_silence() {
        for meter in [
            AudioEndpointMeter::unsupported("no meter interface"),
            AudioEndpointMeter::unavailable("read failed"),
        ] {
            assert_ne!(meter.status, AudioEndpointMeterStatus::Available);
            assert_eq!(meter.overall_peak, None);
            assert!(meter.channel_peaks.is_empty());
            assert!(meter.detail.is_some());
        }
    }
}

/// OS role associated with a system default audio endpoint.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AudioDeviceRole {
    Console,
    Multimedia,
    Communications,
}

/// Speaker configuration reported by a native endpoint control.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AudioNativeChannelConfiguration {
    /// Native speaker-position bitmask, preserved even for unknown bits.
    pub channel_mask: u32,
    /// Recognized speaker positions in ascending mask-bit/channel order.
    pub speakers: Vec<AudioSpeakerPosition>,
    /// Bits not mapped to the current backend-neutral speaker labels.
    pub unknown_bits: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AudioSpeakerPosition {
    FrontLeft,
    FrontRight,
    FrontCenter,
    LowFrequency,
    BackLeft,
    BackRight,
    FrontLeftOfCenter,
    FrontRightOfCenter,
    BackCenter,
    SideLeft,
    SideRight,
    TopCenter,
    TopFrontLeft,
    TopFrontCenter,
    TopFrontRight,
    TopBackLeft,
    TopBackCenter,
    TopBackRight,
}

/// Metadata and currently advertised transport support for one media session.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AudioMediaSession {
    /// Ephemeral backend session ID, suitable for addressing a current session.
    pub id: String,
    /// Application identity supplied by the operating system, when available.
    pub application_id: Option<String>,
    /// Current graph stream IDs matched by exact application identity.
    /// Empty means no exact match; these IDs are transient graph references.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub matched_stream_ids: Vec<String>,
    pub title: Option<String>,
    pub artist: Option<String>,
    pub album: Option<String>,
    /// Whether the backend advertises album/session artwork. The image is
    /// fetched separately so graph snapshots remain small and bounded.
    #[serde(default)]
    pub artwork_available: bool,
    /// Current and seekable position bounds when GSMTC provides a coherent timeline.
    #[serde(default)]
    pub timeline: Option<AudioMediaTimeline>,
    pub playback_state: MediaPlaybackState,
    pub capabilities: MediaTransportCapabilities,
    /// False means Windows could not query control support for this session.
    pub capabilities_available: bool,
    /// Whether GSMTC identifies this as the current media session.
    pub is_current: bool,
}

/// Bounded, separately fetched media artwork encoded for the authenticated
/// controller API. Image bytes are excluded from `AudioGraph` snapshots.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AudioMediaArtwork {
    pub content_type: String,
    pub data_base64: String,
    pub byte_length: usize,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MediaPlaybackState {
    Closed,
    Opened,
    Changing,
    Stopped,
    Playing,
    Paused,
    #[default]
    Unknown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MediaTransportAction {
    Play,
    Pause,
    TogglePlayPause,
    Next,
    Previous,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AudioMediaTimeline {
    /// Timeline start in milliseconds.
    pub start_ms: i64,
    /// Timeline end in milliseconds.
    pub end_ms: i64,
    /// Observed position in milliseconds.
    pub position_ms: i64,
    /// Earliest position Windows permits seeking to, in milliseconds.
    pub min_seek_ms: i64,
    /// Latest position Windows permits seeking to, in milliseconds.
    pub max_seek_ms: i64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct MediaTransportCapabilities {
    pub play: bool,
    pub pause: bool,
    pub toggle_play_pause: bool,
    pub next: bool,
    pub previous: bool,
    pub seek: bool,
}

/// Result of a GSMTC seek request. `target_position_ms` is the clamped target
/// passed to Windows, not a readback of the resulting playback position.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AudioMediaSeekResult {
    pub supported: bool,
    pub accepted: bool,
    pub requested_position_ms: i64,
    pub target_position_ms: Option<i64>,
    pub detail: Option<String>,
}

/// Result returned by the backend after requesting a transport operation.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AudioMediaCommandResult {
    pub action: MediaTransportAction,
    /// False means the target session did not advertise this operation.
    pub supported: bool,
    /// OS-reported acceptance of the request; this does not guarantee playback changed.
    pub accepted: bool,
    pub detail: Option<String>,
}

/// A durable Ozma identity for an application's audio stream.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AudioStream {
    /// Stable Ozma identity for this application stream role.
    pub id: String,
    /// Stable application identity, such as a package ID or executable rule.
    pub application_id: String,
    /// Exact Windows package application identity when the stream belongs to
    /// a packaged process. This is transient inventory metadata; `application_id`
    /// remains the durable route selector.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub application_user_model_id: Option<String>,
    /// Transient operating-system process ID, when exposed by the backend.
    /// This may be reused after the process exits and must not be persisted as
    /// an application identity or used as a durable Plumb matcher.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub process_id: Option<u32>,
    /// User-facing application or stream name.
    pub name: String,
    /// Signal direction relative to the application.
    pub direction: AudioDirection,
    /// Endpoint currently carrying this stream, if any.
    pub endpoint_id: Option<String>,
    /// Operations exposed for this stream by the active backend.
    pub capabilities: AudioCapabilities,
    /// Current backend stream and realization state, if present.
    pub runtime: AudioRuntime,
}

/// Whether `value` has the bounded `PackageFamilyName!ApplicationId` shape
/// returned by Windows for a packaged process. The actual process handle must
/// still be queried before this selector is used for process operations.
pub fn is_valid_package_application_user_model_id(value: &str) -> bool {
    if value.encode_utf16().count() > 2048
        || value.trim() != value
        || value.chars().any(char::is_control)
    {
        return false;
    }
    let Some((package_family, application_id)) = value.split_once('!') else {
        return false;
    };
    !package_family.is_empty() && !application_id.is_empty() && !application_id.contains('!')
}

impl AudioStream {
    /// Match only an exact durable application identity or exact Windows
    /// package AUMID. Process IDs, display names, and partial identities are
    /// never considered.
    pub fn matches_application_identity(&self, application_id: &str) -> bool {
        self.application_id == application_id
            || self.application_user_model_id.as_deref() == Some(application_id)
    }

    /// Match a media session only by exact operating-system application
    /// identity. A packaged-process AUMID is an additional transient identity;
    /// display names and process IDs are intentionally not considered.
    pub fn matches_media_session_identity(&self, session: &AudioMediaSession) -> bool {
        let Some(session_id) = session.application_id.as_deref() else {
            return false;
        };
        self.matches_application_identity(session_id)
    }
}

/// A durable connection intent between two Ozma endpoints or streams.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AudioRoute {
    /// Stable Ozma identity for the route.
    pub id: String,
    /// Stable Ozma ID of the source endpoint or stream.
    pub source_id: String,
    /// Stable Ozma ID of the destination endpoint or stream.
    pub destination_id: String,
    /// Whether Ozma should currently realize this route.
    pub enabled: bool,
    /// Current realization status.
    pub status: AudioRouteStatus,
    /// Backend link or route object, when one exists.
    pub runtime: AudioRuntime,
}

/// Endpoint operations supported by the active backend.
///
/// A false value means the operation is not supported for this object; it
/// does not imply that the operation is globally unavailable on the host.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AudioCapabilities {
    /// The object can provide captured audio.
    pub capture: bool,
    /// The object can accept rendered audio.
    pub playback: bool,
    /// Ozma can change its graph connection or destination.
    pub routing: bool,
    /// Ozma can read or set its volume.
    pub volume: bool,
    /// Ozma can read or set its mute state.
    pub mute: bool,
    /// The endpoint can expose or change its native channel configuration.
    pub channel_configuration: bool,
    /// A cooperating application exposes media transport controls.
    pub media_controls: bool,
}

/// System defaults and Ozma's handling policy for endpoint changes.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AudioDefaultDevices {
    /// Whether Ozma follows current system defaults or preserves user routes.
    pub policy: AudioDefaultPolicy,
    /// Current system render endpoint's stable Ozma ID, when known.
    pub system_output_id: Option<String>,
    /// Current system capture endpoint's stable Ozma ID, when known.
    pub system_input_id: Option<String>,
    /// Ozma's selected physical or virtual render target, when pinned.
    #[serde(default)]
    pub selected_output_id: Option<String>,
    /// Ozma's selected capture target, when pinned.
    #[serde(default)]
    pub selected_input_id: Option<String>,
    /// Whether the selected output exists in the endpoint inventory.
    #[serde(default)]
    pub selected_output_present: Option<bool>,
    /// Whether the selected output is currently active, when present.
    #[serde(default)]
    pub selected_output_active: Option<bool>,
    /// State of the selected policy against the current system defaults.
    pub status: AudioDefaultStatus,
}

/// Policy for system default endpoint changes, including hot-plug events.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AudioDefaultPolicy {
    /// Follow the operating system's current default endpoints.
    #[default]
    FollowSystem,
    /// Keep the selected Ozma targets and existing application routes.
    KeepSelectedRoutes,
}

/// Whether the default-device policy currently has its intended effect.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AudioDefaultStatus {
    /// Ozma is following the system defaults.
    #[default]
    FollowingSystem,
    /// Pinned selections are active and available.
    Pinned,
    /// The OS default changed while Ozma is preserving pinned routes.
    SystemChanged,
    /// A pinned endpoint is absent or unavailable.
    PinnedUnavailable,
    /// Policy is recorded, but this backend has not enforced it.
    NotApplied,
    /// A system-default change was observed, but the backend did not enforce policy.
    ObservedSystemChange,
}

/// Derive a truthful status for observed default-device policy evidence.
///
/// `system_defaults_changed` must come from comparing observed OS defaults,
/// and `policy_applied` must only be true when the backend has verified the
/// selected routing policy is in effect. This function only classifies
/// evidence; it does not change Windows defaults or move application streams.
pub fn reconcile_audio_default_status(
    defaults: &AudioDefaultDevices,
    system_defaults_changed: bool,
    policy_applied: bool,
) -> AudioDefaultStatus {
    if defaults.policy == AudioDefaultPolicy::KeepSelectedRoutes
        && defaults.selected_output_id.is_some()
        && matches!(defaults.selected_output_present, Some(false))
    {
        return AudioDefaultStatus::PinnedUnavailable;
    }

    if defaults.policy == AudioDefaultPolicy::KeepSelectedRoutes
        && defaults.selected_output_id.is_some()
        && defaults.selected_output_active == Some(false)
    {
        return AudioDefaultStatus::PinnedUnavailable;
    }

    if policy_applied {
        return match defaults.policy {
            AudioDefaultPolicy::FollowSystem => AudioDefaultStatus::FollowingSystem,
            AudioDefaultPolicy::KeepSelectedRoutes
                if defaults.selected_output_id.is_some() && system_defaults_changed =>
            {
                AudioDefaultStatus::SystemChanged
            }
            AudioDefaultPolicy::KeepSelectedRoutes if defaults.selected_output_id.is_some() => {
                AudioDefaultStatus::Pinned
            }
            AudioDefaultPolicy::KeepSelectedRoutes => AudioDefaultStatus::NotApplied,
        };
    }

    if system_defaults_changed {
        AudioDefaultStatus::ObservedSystemChange
    } else {
        AudioDefaultStatus::NotApplied
    }
}

/// Broad endpoint class independent of the backend's naming convention.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AudioEndpointKind {
    /// The backend cannot reliably classify the endpoint yet.
    Unknown,
    Physical,
    Virtual,
    Network,
}

/// Audio signal direction relative to an endpoint or application.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AudioDirection {
    /// The endpoint or application provides audio to the graph.
    Source,
    /// The endpoint or application consumes audio from the graph.
    Sink,
    Bidirectional,
}

/// Current state of a desired route.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AudioRouteStatus {
    /// Route is configured and active in a backend.
    Active,
    /// A required source, destination, or backend object is not present.
    #[default]
    Absent,
    /// Backend has not finished applying the route.
    Pending,
    /// Backend could not realize the route.
    Unavailable,
    /// This backend does not implement the requested route behavior.
    Unsupported,
}

/// Current runtime realization of a durable Ozma object.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AudioRuntime {
    /// Current presence and health of the runtime object.
    pub status: AudioRuntimeStatus,
    /// Namespaced backend identifier, for example windows.wasapi.
    pub backend: Option<String>,
    /// Transient backend object ID; never use as the durable Ozma ID.
    pub backend_object_id: Option<String>,
    /// Human-readable detail for unavailable, degraded, or unsupported state.
    pub detail: Option<String>,
}

/// Presence and health of an endpoint, stream, or backend route.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AudioRuntimeStatus {
    /// The configured object has no current backend realization.
    #[default]
    Absent,
    /// The backend has discovered the object but it is not carrying audio.
    Discovered,
    /// The object is currently active.
    Active,
    /// The object is present but idle.
    Idle,
    /// The backend could not create or maintain the object.
    Unavailable,
    /// The object is only partially functioning.
    Degraded,
    /// The backend does not support the requested object or operation.
    Unsupported,
}

#[cfg(test)]
mod media_artwork_tests {
    use super::AudioMediaSession;

    #[test]
    fn older_media_session_snapshots_default_to_no_artwork() {
        let mut value = serde_json::to_value(AudioMediaSession::default()).unwrap();
        value.as_object_mut().unwrap().remove("artwork_available");

        let decoded: AudioMediaSession = serde_json::from_value(value).unwrap();
        assert!(!decoded.artwork_available);
    }
}

#[cfg(test)]
mod media_stream_identity_tests {
    use super::{
        is_valid_package_application_user_model_id, AudioDirection, AudioMediaSession, AudioStream,
    };

    fn packaged_stream() -> AudioStream {
        AudioStream {
            id: "stream:1".into(),
            application_id: "exe:c:\\apps\\player.exe".into(),
            application_user_model_id: Some("Vendor.Player_123!Player".into()),
            process_id: Some(123),
            name: "Player".into(),
            direction: AudioDirection::Source,
            endpoint_id: None,
            capabilities: Default::default(),
            runtime: Default::default(),
        }
    }

    #[test]
    fn packaged_media_identity_matches_exact_aumid_only() {
        let stream = packaged_stream();
        assert!(stream.matches_application_identity("Vendor.Player_123!Player"));
        assert!(!stream.matches_application_identity("Vendor.Player_123!Play"));
        assert!(!stream.matches_application_identity("vendor.player_123!Player"));
        let media = AudioMediaSession {
            application_id: Some("Vendor.Player_123!Player".into()),
            ..Default::default()
        };
        assert!(stream.matches_media_session_identity(&media));

        let different_package = AudioMediaSession {
            application_id: Some("Vendor.Player_456!Player".into()),
            ..Default::default()
        };
        assert!(!stream.matches_media_session_identity(&different_package));
    }

    #[test]
    fn package_aumid_selector_requires_bounded_exact_shape() {
        assert!(is_valid_package_application_user_model_id(
            "Vendor.Player_123!Player"
        ));
        assert!(!is_valid_package_application_user_model_id(
            "Vendor.Player_123"
        ));
        assert!(!is_valid_package_application_user_model_id("!Player"));
        assert!(!is_valid_package_application_user_model_id("Vendor!"));
        assert!(!is_valid_package_application_user_model_id(
            "Vendor!!Player"
        ));
        assert!(!is_valid_package_application_user_model_id(
            " Vendor!Player"
        ));
        assert!(!is_valid_package_application_user_model_id(
            "Vendor!Player\n"
        ));
        assert!(!is_valid_package_application_user_model_id(&format!(
            "{}!Player",
            "a".repeat(2048)
        )));
    }

    #[test]
    fn media_identity_does_not_fall_back_to_name_or_process_id() {
        let stream = packaged_stream();
        let missing_identity = AudioMediaSession {
            title: Some("Player".into()),
            ..Default::default()
        };
        assert!(!stream.matches_media_session_identity(&missing_identity));

        let executable_is_not_a_packaged_aumid = AudioMediaSession {
            application_id: Some("exe:c:\\apps\\player.exe".into()),
            ..Default::default()
        };
        assert!(stream.matches_media_session_identity(&executable_is_not_a_packaged_aumid));
    }

    #[test]
    fn older_stream_snapshots_default_to_no_packaged_identity() {
        let mut value = serde_json::to_value(packaged_stream()).unwrap();
        value
            .as_object_mut()
            .unwrap()
            .remove("application_user_model_id");

        let decoded: AudioStream = serde_json::from_value(value).unwrap();
        assert!(decoded.application_user_model_id.is_none());
    }
}

#[cfg(test)]
mod default_policy_status_tests {
    use super::{
        reconcile_audio_default_status, AudioDefaultDevices, AudioDefaultPolicy, AudioDefaultStatus,
    };

    fn pinned_defaults() -> AudioDefaultDevices {
        AudioDefaultDevices {
            policy: AudioDefaultPolicy::KeepSelectedRoutes,
            selected_output_id: Some("endpoint:stable-speakers".into()),
            selected_output_present: Some(true),
            selected_output_active: Some(true),
            ..AudioDefaultDevices::default()
        }
    }

    #[test]
    fn following_system_is_reported_only_when_backend_confirms_policy() {
        let defaults = AudioDefaultDevices::default();
        assert_eq!(
            reconcile_audio_default_status(&defaults, false, false),
            AudioDefaultStatus::NotApplied
        );
        assert_eq!(
            reconcile_audio_default_status(&defaults, true, false),
            AudioDefaultStatus::ObservedSystemChange
        );
        assert_eq!(
            reconcile_audio_default_status(&defaults, true, true),
            AudioDefaultStatus::FollowingSystem
        );
    }

    #[test]
    fn selected_route_reports_unavailable_before_applied_or_changed_state() {
        let mut defaults = pinned_defaults();
        defaults.selected_output_present = Some(false);
        assert_eq!(
            reconcile_audio_default_status(&defaults, true, true),
            AudioDefaultStatus::PinnedUnavailable
        );

        defaults.selected_output_present = Some(true);
        defaults.selected_output_active = Some(false);
        assert_eq!(
            reconcile_audio_default_status(&defaults, false, true),
            AudioDefaultStatus::PinnedUnavailable
        );
    }

    #[test]
    fn pinned_status_requires_a_selected_endpoint_and_applied_evidence() {
        let defaults = pinned_defaults();
        assert_eq!(
            reconcile_audio_default_status(&defaults, false, true),
            AudioDefaultStatus::Pinned
        );
        assert_eq!(
            reconcile_audio_default_status(&defaults, true, true),
            AudioDefaultStatus::SystemChanged
        );
        assert_eq!(
            reconcile_audio_default_status(&defaults, true, false),
            AudioDefaultStatus::ObservedSystemChange
        );
        let mut no_selection = defaults;
        no_selection.selected_output_id = None;
        assert_eq!(
            reconcile_audio_default_status(&no_selection, false, true),
            AudioDefaultStatus::NotApplied
        );
    }
}

#[cfg(test)]
mod endpoint_mix_format_tests {
    use super::AudioEndpointMixFormat;

    fn extensible_format(
        channels: u16,
        sample_rate_hz: u32,
        bits_per_sample: u16,
        channel_mask: u32,
        sub_format_guid: &str,
    ) -> AudioEndpointMixFormat {
        AudioEndpointMixFormat {
            format_tag: 0xfffe,
            channels,
            sample_rate_hz,
            bits_per_sample,
            block_align: channels * (bits_per_sample / 8),
            valid_bits_per_sample: Some(bits_per_sample),
            channel_mask: Some(channel_mask),
            sub_format_guid: Some(sub_format_guid.to_owned()),
        }
    }

    #[test]
    fn shared_mode_conversion_accepts_rate_and_pcm_encoding_changes() {
        let capture = extensible_format(2, 48_000, 16, 0x3, "00000001-0000-0010-8000-00aa00389b71");
        let endpoint =
            extensible_format(2, 44_100, 32, 0x3, "00000003-0000-0010-8000-00aa00389b71");

        assert!(endpoint.supports_shared_mode_autoconvert_from(&capture));
    }

    #[test]
    fn shared_mode_conversion_rejects_unknown_pcm_and_layout_changes() {
        let capture = extensible_format(2, 48_000, 16, 0x3, "00000001-0000-0010-8000-00aa00389b71");
        let surround =
            extensible_format(6, 48_000, 16, 0x3f, "00000001-0000-0010-8000-00aa00389b71");
        assert!(!surround.supports_shared_mode_autoconvert_from(&capture));

        let reordered =
            extensible_format(2, 48_000, 16, 0xc, "00000001-0000-0010-8000-00aa00389b71");
        assert!(!reordered.supports_shared_mode_autoconvert_from(&capture));

        let unknown = extensible_format(2, 48_000, 16, 0x3, "deadbeef-0000-0000-0000-000000000000");
        assert!(!unknown.supports_shared_mode_autoconvert_from(&capture));
    }

    #[test]
    fn shared_mode_conversion_infers_only_mono_and_stereo_default_masks() {
        let capture = AudioEndpointMixFormat {
            format_tag: 1,
            channels: 2,
            sample_rate_hz: 48_000,
            bits_per_sample: 16,
            block_align: 4,
            valid_bits_per_sample: None,
            channel_mask: None,
            sub_format_guid: None,
        };
        let endpoint =
            extensible_format(2, 44_100, 32, 0x3, "00000003-0000-0010-8000-00aa00389b71");
        assert!(endpoint.supports_shared_mode_autoconvert_from(&capture));

        let unknown_six_channel_layout = AudioEndpointMixFormat {
            channels: 6,
            channel_mask: None,
            block_align: 12,
            ..capture
        };
        assert!(
            !unknown_six_channel_layout.supports_shared_mode_autoconvert_from(&surround_format())
        );
    }

    fn surround_format() -> AudioEndpointMixFormat {
        extensible_format(6, 48_000, 16, 0x3f, "00000001-0000-0010-8000-00aa00389b71")
    }

    #[test]
    fn parses_waveformatex_shared_mode_fields() {
        let mut bytes = vec![0; 18];
        bytes[0..2].copy_from_slice(&1_u16.to_le_bytes()); // PCM
        bytes[2..4].copy_from_slice(&2_u16.to_le_bytes());
        bytes[4..8].copy_from_slice(&48_000_u32.to_le_bytes());
        bytes[8..12].copy_from_slice(&192_000_u32.to_le_bytes());
        bytes[12..14].copy_from_slice(&4_u16.to_le_bytes());
        bytes[14..16].copy_from_slice(&16_u16.to_le_bytes());
        bytes[16..18].copy_from_slice(&0_u16.to_le_bytes());

        assert_eq!(
            AudioEndpointMixFormat::from_wave_format_bytes(&bytes),
            Some(AudioEndpointMixFormat {
                format_tag: 1,
                channels: 2,
                sample_rate_hz: 48_000,
                bits_per_sample: 16,
                block_align: 4,
                valid_bits_per_sample: None,
                channel_mask: None,
                sub_format_guid: None,
            })
        );
    }

    #[test]
    fn parses_extensible_valid_bits_mask_and_subformat() {
        let mut bytes = vec![0; 40];
        bytes[0..2].copy_from_slice(&0xfffe_u16.to_le_bytes());
        bytes[2..4].copy_from_slice(&6_u16.to_le_bytes());
        bytes[4..8].copy_from_slice(&48_000_u32.to_le_bytes());
        bytes[8..12].copy_from_slice(&576_000_u32.to_le_bytes());
        bytes[12..14].copy_from_slice(&12_u16.to_le_bytes());
        bytes[14..16].copy_from_slice(&24_u16.to_le_bytes());
        bytes[16..18].copy_from_slice(&22_u16.to_le_bytes());
        bytes[18..20].copy_from_slice(&24_u16.to_le_bytes());
        bytes[20..24].copy_from_slice(&0x3f_u32.to_le_bytes());
        // KSDATAFORMAT_SUBTYPE_PCM, as a native GUID structure.
        bytes[24..28].copy_from_slice(&1_u32.to_le_bytes());
        bytes[28..30].copy_from_slice(&0_u16.to_le_bytes());
        bytes[30..32].copy_from_slice(&0x0010_u16.to_le_bytes());
        bytes[32..40].copy_from_slice(&[0x80, 0, 0, 0xaa, 0, 0x38, 0x9b, 0x71]);

        assert_eq!(
            AudioEndpointMixFormat::from_wave_format_bytes(&bytes),
            Some(AudioEndpointMixFormat {
                format_tag: 0xfffe,
                channels: 6,
                sample_rate_hz: 48_000,
                bits_per_sample: 24,
                block_align: 12,
                valid_bits_per_sample: Some(24),
                channel_mask: Some(0x3f),
                sub_format_guid: Some("00000001-0000-0010-8000-00aa00389b71".into()),
            })
        );
    }

    #[test]
    fn rejects_truncated_or_invalid_extensible_formats() {
        assert!(AudioEndpointMixFormat::from_wave_format_bytes(&[0; 17]).is_none());

        let mut truncated = vec![0; 18];
        truncated[0..2].copy_from_slice(&0xfffe_u16.to_le_bytes());
        truncated[16..18].copy_from_slice(&22_u16.to_le_bytes());
        assert!(AudioEndpointMixFormat::from_wave_format_bytes(&truncated).is_none());
    }
}
