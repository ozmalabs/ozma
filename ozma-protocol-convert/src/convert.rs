// SPDX-License-Identifier: AGPL-3.0-only
//! Conversions between the hand-written domain model in [`ozma_protocol`] and
//! the generated `ozma.v1` protobuf types.
//!
//! Every function is total over the domain enum: all [`ControlMessage`]
//! variants, all [`SessionEvent`] variants, and every [`InputEvent`] variant
//! have an encoding. Mappings that cannot round-trip losslessly are documented
//! on the function that performs them.
//!
//! ## Lossy mappings
//!
//! - [`session_to_proto`] emits the proto *prepared session* view: the id,
//!   timestamps, and revision survive, while the domain session's spec,
//!   permissions, participants, consent, state, and error do not.
//!   [`session_from_proto`] therefore reconstructs a placeholder session with a
//!   synthesized empty spec, state `Created`, and no permissions. The proto
//!   `node_id`, `channels`, and `transport` fields have no domain counterpart
//!   and are ignored.
//! - [`hello_ack_to_proto`] has no way to express a selected display
//!   [`DisplayProfile`] in the proto capability list. A `Video` profile becomes
//!   empty capabilities, a `Scene` profile becomes one `scene_versions` entry,
//!   and the initial scene snapshot is dropped. Decoding a profile from
//!   capabilities fabricates an empty revision-zero snapshot. `HelloAck` is
//!   JSON-only on the wire, so this projection is only used by tests and
//!   tooling.
//! - [`session_event_to_proto`] emits the dedicated `session_ended` variant for
//!   the domain [`SessionEvent::Ended`], preserving the [`EndReason`].
//! - [`scene_commit_to_proto`] keeps only image placements, encoded as
//!   `SceneOp::upsert` nodes with id `1 + node_id`. `NodeMove`, `Remove`,
//!   `base_revision`, `definition_id`, and non-image content are ignored on
//!   decode.

use ozma_protocol::display::{
    DisplayEvent, DisplayMode, DisplayPlacement, DisplayTopology, DpmsState, HdrCapability,
    HdrMode, Rotation, VirtualDisplaySpec,
};
use ozma_protocol::display_method::{DisplayMethod, Interaction, MethodLocation, RenderingTier};
use ozma_protocol::error::{codes, ApiError};
use ozma_protocol::ids::{ClientId, DisplayId, SessionId, TrackId};
use ozma_protocol::input::{InputEvent, KeyModifiers, PointerButton, TouchPhase};
use ozma_protocol::permission::{Permission, PermissionSet};
use ozma_protocol::scene::{
    DisplayCapabilities, DisplayProfile, ImagePlacement, SceneCommit, SceneSnapshot, VideoSurface,
};
use ozma_protocol::session::{
    ConsentRequest, EndReason, Session, SessionEvent, SessionSpec, SessionState,
};
use ozma_protocol::transport::{
    TransportCandidate, TransportCandidateKind, TransportMode, TurnRelay, WireFormat,
};
use ozma_protocol::version::ProtocolVersion;
use ozma_protocol::ControlMessage;
use ozma_protocol_proto::v1 as pb;

/// Protobuf node id offset for image placements. The video surface keeps node
/// id zero, matching the display-channel scene mapping.
pub const IMAGE_NODE_ID_OFFSET: u64 = 1;

/// Scale factor in parts per million used for emitted image transforms.
pub const IMAGE_SCALE_PPM: i32 = 1_000_000;

fn invalid(message: impl Into<String>) -> ApiError {
    ApiError::new(codes::INVALID_REQUEST, message)
}

fn internal(message: impl Into<String>) -> ApiError {
    ApiError::new(codes::INTERNAL, message)
}

fn enum_value<T>(value: i32, what: &str) -> Result<T, ApiError>
where
    T: TryFrom<i32>,
{
    T::try_from(value).map_err(|_| {
        invalid(format!(
            "unknown {what} value {value} in a protobuf message"
        ))
    })
}

// ---------------------------------------------------------------------------
// Scalar and enum mappings
// ---------------------------------------------------------------------------

/// Map the domain wire format to its proto enum value.
pub fn wire_format_to_proto(format: WireFormat) -> pb::WireFormat {
    match format {
        WireFormat::Json => pb::WireFormat::Json,
        WireFormat::Protobuf => pb::WireFormat::Protobuf,
    }
}

/// Map a proto wire format to the domain enum. `UNSPECIFIED` and unknown values
/// select the legacy JSON path.
pub fn wire_format_from_proto(value: i32) -> WireFormat {
    match pb::WireFormat::try_from(value) {
        Ok(pb::WireFormat::Protobuf) => WireFormat::Protobuf,
        Ok(pb::WireFormat::Json) | Ok(pb::WireFormat::Unspecified) | Err(_) => WireFormat::Json,
    }
}

/// Map a domain transport mode to its proto enum value.
pub fn transport_mode_to_proto(mode: TransportMode) -> pb::TransportMode {
    match mode {
        TransportMode::Quic => pb::TransportMode::Quic,
        TransportMode::Udp => pb::TransportMode::Udp,
        TransportMode::TcpInterleaved => pb::TransportMode::TcpInterleaved,
        TransportMode::UnixSocket => pb::TransportMode::UnixSocket,
        TransportMode::Ssh => pb::TransportMode::Ssh,
        TransportMode::Hls => pb::TransportMode::Hls,
        TransportMode::Relay => pb::TransportMode::Relay,
        TransportMode::Loopback => pb::TransportMode::Loopback,
    }
}

/// Map a proto transport mode to the domain enum. `UNSPECIFIED` and unknown
/// values are rejected because the domain model has no unspecified mode.
pub fn transport_mode_from_proto(value: i32) -> Result<TransportMode, ApiError> {
    Ok(
        match enum_value::<pb::TransportMode>(value, "TransportMode")? {
            pb::TransportMode::Unspecified => {
                return Err(invalid(
                    "TransportMode.UNSPECIFIED is not a usable transport mode",
                ))
            }
            pb::TransportMode::Quic => TransportMode::Quic,
            pb::TransportMode::Udp => TransportMode::Udp,
            pb::TransportMode::TcpInterleaved => TransportMode::TcpInterleaved,
            pb::TransportMode::UnixSocket => TransportMode::UnixSocket,
            pb::TransportMode::Ssh => TransportMode::Ssh,
            pb::TransportMode::Hls => TransportMode::Hls,
            pb::TransportMode::Relay => TransportMode::Relay,
            pb::TransportMode::Loopback => TransportMode::Loopback,
        },
    )
}

/// Map a candidate kind to its proto enum value.
pub fn transport_candidate_kind_to_proto(
    kind: TransportCandidateKind,
) -> pb::TransportCandidateKind {
    match kind {
        TransportCandidateKind::Host => pb::TransportCandidateKind::Host,
        TransportCandidateKind::ServerReflexive => pb::TransportCandidateKind::ServerReflexive,
        TransportCandidateKind::Relay => pb::TransportCandidateKind::Relay,
    }
}

/// Map a proto candidate kind to the domain enum. `UNSPECIFIED` and unknown
/// values are rejected.
pub fn transport_candidate_kind_from_proto(value: i32) -> Result<TransportCandidateKind, ApiError> {
    Ok(
        match enum_value::<pb::TransportCandidateKind>(value, "TransportCandidateKind")? {
            pb::TransportCandidateKind::Unspecified => {
                return Err(invalid(
                    "TransportCandidateKind.UNSPECIFIED is not a usable candidate kind",
                ))
            }
            pb::TransportCandidateKind::Host => TransportCandidateKind::Host,
            pb::TransportCandidateKind::ServerReflexive => TransportCandidateKind::ServerReflexive,
            pb::TransportCandidateKind::Relay => TransportCandidateKind::Relay,
        },
    )
}

/// Convert a TURN allocation to its proto form.
///
/// The credential is copied because the client needs it to authenticate the
/// allocation. Never log the result; [`TurnRelay`] redacts it in `Debug`.
pub fn turn_relay_to_proto(relay: &TurnRelay) -> pb::TurnRelay {
    pb::TurnRelay {
        server: relay.server.clone(),
        realm: relay.realm.clone(),
        nonce: relay.nonce.clone(),
        username: relay.username.clone(),
        credential: relay.credential.clone(),
        transport: transport_mode_to_proto(relay.transport) as i32,
        ttl_seconds: relay.ttl_seconds,
    }
}

/// Convert a proto TURN allocation to the domain model, rejecting an
/// unspecified or unknown transport mode.
pub fn turn_relay_from_proto(relay: &pb::TurnRelay) -> Result<TurnRelay, ApiError> {
    Ok(TurnRelay {
        server: relay.server.clone(),
        realm: relay.realm.clone(),
        nonce: relay.nonce.clone(),
        username: relay.username.clone(),
        credential: relay.credential.clone(),
        transport: transport_mode_from_proto(relay.transport)?,
        ttl_seconds: relay.ttl_seconds,
        // Runtime-only signalling; the SDK/protobuf contract has no field yet.
        permission_ips: Vec::new(),
    })
}

/// Convert one candidate path to its proto form.
pub fn transport_candidate_to_proto(candidate: &TransportCandidate) -> pb::TransportCandidate {
    pb::TransportCandidate {
        kind: transport_candidate_kind_to_proto(candidate.kind) as i32,
        mode: transport_mode_to_proto(candidate.mode) as i32,
        endpoint: candidate.endpoint.clone(),
        priority: candidate.priority,
        expires_at: candidate.expires_at,
        certificate_fingerprint: candidate.certificate_fingerprint.clone(),
        relay: candidate.relay.as_ref().map(turn_relay_to_proto),
    }
}

/// Convert a proto candidate path to the domain model, rejecting unspecified
/// or unknown enums and preserving optional fields.
pub fn transport_candidate_from_proto(
    candidate: &pb::TransportCandidate,
) -> Result<TransportCandidate, ApiError> {
    Ok(TransportCandidate {
        kind: transport_candidate_kind_from_proto(candidate.kind)?,
        mode: transport_mode_from_proto(candidate.mode)?,
        endpoint: candidate.endpoint.clone(),
        priority: candidate.priority,
        expires_at: candidate.expires_at,
        certificate_fingerprint: candidate.certificate_fingerprint.clone(),
        relay: candidate
            .relay
            .as_ref()
            .map(turn_relay_from_proto)
            .transpose()?,
    })
}

/// Map a domain session state to its proto enum value.
pub fn session_state_to_proto(state: SessionState) -> pb::SessionState {
    match state {
        SessionState::Created => pb::SessionState::Created,
        SessionState::Offered => pb::SessionState::Offered,
        SessionState::PendingConsent => pb::SessionState::PendingConsent,
        SessionState::Preparing => pb::SessionState::Preparing,
        SessionState::Ready => pb::SessionState::Ready,
        SessionState::Streaming => pb::SessionState::Streaming,
        SessionState::Degraded => pb::SessionState::Degraded,
        SessionState::Draining => pb::SessionState::Draining,
        SessionState::Ended => pb::SessionState::Ended,
        SessionState::Rejected => pb::SessionState::Rejected,
        SessionState::TimedOut => pb::SessionState::TimedOut,
        SessionState::Failed => pb::SessionState::Failed,
    }
}

fn session_state_from_proto(value: i32) -> Result<SessionState, ApiError> {
    Ok(
        match enum_value::<pb::SessionState>(value, "SessionState")? {
            pb::SessionState::Created => SessionState::Created,
            pb::SessionState::Offered => SessionState::Offered,
            pb::SessionState::PendingConsent => SessionState::PendingConsent,
            pb::SessionState::Preparing => SessionState::Preparing,
            pb::SessionState::Ready => SessionState::Ready,
            pb::SessionState::Streaming => SessionState::Streaming,
            pb::SessionState::Degraded => SessionState::Degraded,
            pb::SessionState::Draining => SessionState::Draining,
            pb::SessionState::Ended => SessionState::Ended,
            pb::SessionState::Rejected => SessionState::Rejected,
            pb::SessionState::TimedOut => SessionState::TimedOut,
            pb::SessionState::Failed => SessionState::Failed,
            pb::SessionState::Unspecified => {
                return Err(invalid("SessionState is unspecified in a protobuf message"))
            }
        },
    )
}

/// Map a domain end reason to its proto enum value.
pub fn end_reason_to_proto(reason: EndReason) -> pb::EndReason {
    match reason {
        EndReason::ClientDisconnected => pb::EndReason::ClientDisconnected,
        EndReason::IdleTimeout => pb::EndReason::IdleTimeout,
        EndReason::ConsentDenied => pb::EndReason::ConsentDenied,
        EndReason::ConsentTimedOut => pb::EndReason::ConsentTimedOut,
        EndReason::CaptureLost => pb::EndReason::CaptureLost,
        EndReason::EncoderFailed => pb::EndReason::EncoderFailed,
        EndReason::TransportLost => pb::EndReason::TransportLost,
        EndReason::DisplayRemoved => pb::EndReason::DisplayRemoved,
        EndReason::Superseded => pb::EndReason::Superseded,
        EndReason::LocalUnlock => pb::EndReason::LocalUnlock,
        EndReason::AdminTerminated => pb::EndReason::AdminTerminated,
        EndReason::Rejected => pb::EndReason::Rejected,
        EndReason::Failed => pb::EndReason::Failed,
    }
}

fn end_reason_from_proto(value: i32) -> Result<EndReason, ApiError> {
    Ok(match enum_value::<pb::EndReason>(value, "EndReason")? {
        pb::EndReason::ClientDisconnected => EndReason::ClientDisconnected,
        pb::EndReason::IdleTimeout => EndReason::IdleTimeout,
        pb::EndReason::ConsentDenied => EndReason::ConsentDenied,
        pb::EndReason::ConsentTimedOut => EndReason::ConsentTimedOut,
        pb::EndReason::CaptureLost => EndReason::CaptureLost,
        pb::EndReason::EncoderFailed => EndReason::EncoderFailed,
        pb::EndReason::TransportLost => EndReason::TransportLost,
        pb::EndReason::DisplayRemoved => EndReason::DisplayRemoved,
        pb::EndReason::Superseded => EndReason::Superseded,
        pb::EndReason::LocalUnlock => EndReason::LocalUnlock,
        pb::EndReason::AdminTerminated => EndReason::AdminTerminated,
        pb::EndReason::Rejected => EndReason::Rejected,
        pb::EndReason::Failed => EndReason::Failed,
        pb::EndReason::Unspecified => {
            return Err(invalid("EndReason is unspecified in a protobuf message"))
        }
    })
}

fn permission_to_proto(permission: Permission) -> pb::Permission {
    match permission {
        Permission::View => pb::Permission::View,
        Permission::Control => pb::Permission::Control,
        Permission::Audio => pb::Permission::Audio,
        Permission::Mic => pb::Permission::Mic,
        Permission::ClipboardRead => pb::Permission::ClipboardRead,
        Permission::ClipboardWrite => pb::Permission::ClipboardWrite,
        Permission::FileTransfer => pb::Permission::FileTransfer,
        Permission::Usb => pb::Permission::Usb,
        Permission::Power => pb::Permission::Power,
        Permission::Commands => pb::Permission::Commands,
        Permission::DisplayAttach => pb::Permission::DisplayAttach,
        Permission::Admin => pb::Permission::Admin,
    }
}

fn permission_from_proto(value: i32) -> Result<Option<Permission>, ApiError> {
    Ok(match enum_value::<pb::Permission>(value, "Permission")? {
        pb::Permission::View => Some(Permission::View),
        pb::Permission::Control => Some(Permission::Control),
        pb::Permission::Audio => Some(Permission::Audio),
        pb::Permission::Mic => Some(Permission::Mic),
        pb::Permission::ClipboardRead => Some(Permission::ClipboardRead),
        pb::Permission::ClipboardWrite => Some(Permission::ClipboardWrite),
        pb::Permission::FileTransfer => Some(Permission::FileTransfer),
        pb::Permission::Usb => Some(Permission::Usb),
        pb::Permission::Power => Some(Permission::Power),
        pb::Permission::Commands => Some(Permission::Commands),
        pb::Permission::DisplayAttach => Some(Permission::DisplayAttach),
        pb::Permission::Admin => Some(Permission::Admin),
        pb::Permission::Unspecified => None,
    })
}

fn permission_set_to_proto(set: &PermissionSet) -> pb::PermissionSet {
    pb::PermissionSet {
        permissions: set
            .iter()
            .map(|permission| permission_to_proto(permission) as i32)
            .collect(),
    }
}

fn permission_set_from_proto(set: &pb::PermissionSet) -> Result<PermissionSet, ApiError> {
    let mut permissions = PermissionSet::empty();
    for value in &set.permissions {
        if let Some(permission) = permission_from_proto(*value)? {
            permissions.insert(permission);
        }
    }
    Ok(permissions)
}

fn hdr_mode_to_proto(mode: HdrMode) -> pb::HdrMode {
    match mode {
        HdrMode::None => pb::HdrMode::None,
        HdrMode::Hdr10 => pb::HdrMode::Hdr10,
        HdrMode::Hdr10Plus => pb::HdrMode::Hdr10Plus,
        HdrMode::DolbyVision => pb::HdrMode::DolbyVision,
    }
}

fn hdr_mode_from_proto(value: i32) -> Result<HdrMode, ApiError> {
    Ok(match enum_value::<pb::HdrMode>(value, "HdrMode")? {
        pb::HdrMode::None | pb::HdrMode::Unspecified => HdrMode::None,
        pb::HdrMode::Hdr10 => HdrMode::Hdr10,
        pb::HdrMode::Hdr10Plus => HdrMode::Hdr10Plus,
        pb::HdrMode::DolbyVision => HdrMode::DolbyVision,
    })
}

fn rotation_to_proto(rotation: Rotation) -> pb::Rotation {
    match rotation {
        Rotation::Deg0 => pb::Rotation::Deg0,
        Rotation::Deg90 => pb::Rotation::Deg90,
        Rotation::Deg180 => pb::Rotation::Deg180,
        Rotation::Deg270 => pb::Rotation::Deg270,
    }
}

fn rotation_from_proto(value: i32) -> Result<Rotation, ApiError> {
    Ok(match enum_value::<pb::Rotation>(value, "Rotation")? {
        pb::Rotation::Deg0 | pb::Rotation::Unspecified => Rotation::Deg0,
        pb::Rotation::Deg90 => Rotation::Deg90,
        pb::Rotation::Deg180 => Rotation::Deg180,
        pb::Rotation::Deg270 => Rotation::Deg270,
    })
}

fn dpms_state_to_proto(state: DpmsState) -> pb::DpmsState {
    match state {
        DpmsState::On => pb::DpmsState::On,
        DpmsState::Standby => pb::DpmsState::Standby,
        DpmsState::Suspend => pb::DpmsState::Suspend,
        DpmsState::Off => pb::DpmsState::Off,
    }
}

fn dpms_state_from_proto(value: i32) -> Result<DpmsState, ApiError> {
    Ok(match enum_value::<pb::DpmsState>(value, "DpmsState")? {
        pb::DpmsState::On | pb::DpmsState::Unspecified => DpmsState::On,
        pb::DpmsState::Standby => DpmsState::Standby,
        pb::DpmsState::Suspend => DpmsState::Suspend,
        pb::DpmsState::Off => DpmsState::Off,
    })
}

fn rendering_tier_to_proto(tier: RenderingTier) -> pb::RenderingTier {
    match tier {
        RenderingTier::PixelSink => pb::RenderingTier::PixelSink,
        RenderingTier::RenderedUi => pb::RenderingTier::RenderedUi,
        RenderingTier::NativeWidgets => pb::RenderingTier::NativeWidgets,
        RenderingTier::DataDriven => pb::RenderingTier::DataDriven,
    }
}

fn rendering_tier_from_proto(value: i32) -> Result<RenderingTier, ApiError> {
    Ok(
        match enum_value::<pb::RenderingTier>(value, "RenderingTier")? {
            pb::RenderingTier::PixelSink => RenderingTier::PixelSink,
            pb::RenderingTier::RenderedUi => RenderingTier::RenderedUi,
            pb::RenderingTier::NativeWidgets => RenderingTier::NativeWidgets,
            pb::RenderingTier::DataDriven => RenderingTier::DataDriven,
            pb::RenderingTier::Unspecified => {
                return Err(invalid(
                    "RenderingTier is unspecified in a protobuf message",
                ))
            }
        },
    )
}

fn method_location_to_proto(location: MethodLocation) -> pb::MethodLocation {
    match location {
        MethodLocation::Device => pb::MethodLocation::Device,
        MethodLocation::GraphService => pb::MethodLocation::GraphService,
        MethodLocation::Either => pb::MethodLocation::Either,
    }
}

fn method_location_from_proto(value: i32) -> Result<MethodLocation, ApiError> {
    Ok(
        match enum_value::<pb::MethodLocation>(value, "MethodLocation")? {
            pb::MethodLocation::Device => MethodLocation::Device,
            pb::MethodLocation::GraphService => MethodLocation::GraphService,
            pb::MethodLocation::Either => MethodLocation::Either,
            pb::MethodLocation::Unspecified => {
                return Err(invalid(
                    "MethodLocation is unspecified in a protobuf message",
                ))
            }
        },
    )
}

fn interaction_to_proto(interaction: Interaction) -> pb::Interaction {
    match interaction {
        Interaction::Pointer => pb::Interaction::Pointer,
        Interaction::Touch => pb::Interaction::Touch,
        Interaction::Keyboard => pb::Interaction::Keyboard,
        Interaction::Buttons => pb::Interaction::Buttons,
        Interaction::Gamepad => pb::Interaction::Gamepad,
        Interaction::Pen => pb::Interaction::Pen,
        Interaction::Focus => pb::Interaction::Focus,
    }
}

fn interaction_from_proto(value: i32) -> Result<Interaction, ApiError> {
    Ok(match enum_value::<pb::Interaction>(value, "Interaction")? {
        pb::Interaction::Pointer => Interaction::Pointer,
        pb::Interaction::Touch => Interaction::Touch,
        pb::Interaction::Keyboard => Interaction::Keyboard,
        pb::Interaction::Buttons => Interaction::Buttons,
        pb::Interaction::Gamepad => Interaction::Gamepad,
        pb::Interaction::Pen => Interaction::Pen,
        pb::Interaction::Focus => Interaction::Focus,
        pb::Interaction::Unspecified => {
            return Err(invalid("Interaction is unspecified in a protobuf message"))
        }
    })
}

// ---------------------------------------------------------------------------
// Errors
// ---------------------------------------------------------------------------

/// Encode an [`ApiError`] as its proto message.
///
/// The domain `details` JSON value travels as `details_json`; the domain
/// `remediation` travels in the proto `detail` string. The proto
/// `retry_after_micros` field has no domain counterpart and is not emitted.
pub fn api_error_to_proto(error: &ApiError) -> Result<pb::ApiError, ApiError> {
    let details_json = match &*error.details {
        serde_json::Value::Null => None,
        value => Some(
            serde_json::to_vec(value)
                .map_err(|error| internal(format!("encoding error details: {error}")))?,
        ),
    };
    Ok(pb::ApiError {
        code: error.code.clone(),
        message: error.message.clone(),
        detail: error.remediation.clone(),
        details_json,
        retryable: error.retryable,
        retry_after_micros: None,
    })
}

/// Decode a proto [`pb::ApiError`] into the domain error.
///
/// `detail` becomes `remediation`. `retry_after_micros` is dropped because the
/// domain error has no retry-delay field. Malformed `details_json` is reported
/// as a typed `invalid_request` error rather than being ignored.
pub fn api_error_from_proto(error: &pb::ApiError) -> Result<ApiError, ApiError> {
    let details = match error.details_json.as_deref() {
        None => serde_json::Value::Null,
        Some([]) => serde_json::Value::Null,
        Some(bytes) => serde_json::from_slice(bytes).map_err(|parse| {
            invalid(format!("ApiError.details_json is not valid JSON: {parse}"))
        })?,
    };
    Ok(ApiError {
        code: error.code.clone(),
        message: error.message.clone(),
        details: Box::new(details),
        remediation: error.detail.clone(),
        retryable: error.retryable,
    })
}

// ---------------------------------------------------------------------------
// Session, consent, and session events
// ---------------------------------------------------------------------------

/// Project a domain session onto the proto prepared-session view.
///
/// See the module documentation for the fields that do not survive.
pub fn session_to_proto(session: &Session) -> pb::Session {
    pb::Session {
        id: session.id.as_str().to_owned(),
        node_id: String::new(),
        // The domain `created_at` is seconds since the epoch; the proto field
        // is named `_micros`. The numeric value is copied unchanged so this
        // projection stays consistent with the domain model.
        created_at_micros: session.created_at,
        expires_at_micros: None,
        revision: Some(session.updated_at),
        channels: Vec::new(),
        transport: None,
    }
}

/// Reconstruct a placeholder domain session from the proto prepared-session
/// view.
///
/// The proto message does not carry a session spec, permissions, participants,
/// consent, state, or error, so those are synthesized empty. `revision` becomes
/// `updated_at`; `created_at_micros` becomes `created_at`.
pub fn session_from_proto(session: &pb::Session) -> Session {
    let spec = SessionSpec {
        client_id: ClientId::new(String::new()),
        principal: String::new(),
        tracks: Vec::new(),
        audio: Default::default(),
        input: Default::default(),
        privacy: Default::default(),
        transport: Default::default(),
        quality: None,
        ttl_seconds: 0,
    };
    let mut domain = Session::new(
        SessionId::new(session.id.clone()),
        spec,
        PermissionSet::empty(),
        session.created_at_micros,
    );
    if let Some(revision) = session.revision {
        domain.updated_at = revision;
    }
    domain
}

fn consent_request_to_proto(request: &ConsentRequest) -> pb::ConsentRequest {
    pb::ConsentRequest {
        session_id: request.session_id.as_str().to_owned(),
        client_id: request.client_id.as_str().to_owned(),
        principal: request.principal.clone(),
        requested: Some(permission_set_to_proto(&request.requested)),
        created_at: request.created_at,
        expires_at: request.expires_at,
    }
}

fn consent_request_from_proto(request: &pb::ConsentRequest) -> Result<ConsentRequest, ApiError> {
    Ok(ConsentRequest {
        session_id: SessionId::new(request.session_id.clone()),
        client_id: ClientId::new(request.client_id.clone()),
        principal: request.principal.clone(),
        requested: match request.requested.as_ref() {
            Some(set) => permission_set_from_proto(set)?,
            None => PermissionSet::empty(),
        },
        created_at: request.created_at,
        expires_at: request.expires_at,
    })
}

/// Encode a [`SessionEvent`] as its proto message.
///
/// `Ended` has no proto variant; it becomes `state_changed` with state `ENDED`
/// and the reason is dropped. See the module documentation.
pub fn session_event_to_proto(event: &SessionEvent) -> Result<pb::SessionEvent, ApiError> {
    let message = match event {
        SessionEvent::StateChanged { session_id, state } => {
            pb::session_event::Event::StateChanged(pb::SessionStateChanged {
                session_id: session_id.as_str().to_owned(),
                state: session_state_to_proto(*state) as i32,
            })
        }
        SessionEvent::ConsentRequested { request } => {
            pb::session_event::Event::ConsentRequested(pb::SessionConsentRequested {
                request: Some(consent_request_to_proto(request)),
            })
        }
        SessionEvent::ConsentDecided {
            session_id,
            approved,
            by,
        } => pb::session_event::Event::ConsentDecided(pb::SessionConsentDecided {
            session_id: session_id.as_str().to_owned(),
            approved: *approved,
            by: by.clone(),
        }),
        SessionEvent::TrackStarted {
            session_id,
            track_id,
        } => pb::session_event::Event::TrackStarted(pb::SessionTrackStarted {
            session_id: session_id.as_str().to_owned(),
            track_id: track_id.as_str().to_owned(),
        }),
        SessionEvent::TrackStopped {
            session_id,
            track_id,
            reason,
        } => pb::session_event::Event::TrackStopped(pb::SessionTrackStopped {
            session_id: session_id.as_str().to_owned(),
            track_id: track_id.as_str().to_owned(),
            reason: end_reason_to_proto(*reason) as i32,
        }),
        SessionEvent::InputReleased { session_id, reason } => {
            pb::session_event::Event::InputReleased(pb::SessionInputReleased {
                session_id: session_id.as_str().to_owned(),
                reason: end_reason_to_proto(*reason) as i32,
            })
        }
        SessionEvent::DisplayChanged { session_id, event } => {
            pb::session_event::Event::DisplayChanged(pb::SessionDisplayChanged {
                session_id: session_id.as_str().to_owned(),
                event: Some(display_event_to_proto(event)?),
            })
        }
        SessionEvent::Error { session_id, error } => {
            pb::session_event::Event::Error(pb::SessionError {
                session_id: session_id.as_str().to_owned(),
                error: Some(api_error_to_proto(error)?),
            })
        }
        SessionEvent::Ended { session_id, reason } => {
            pb::session_event::Event::SessionEnded(pb::SessionEnded {
                session_id: session_id.as_str().to_owned(),
                reason: end_reason_to_proto(*reason) as i32,
            })
        }
    };
    Ok(pb::SessionEvent {
        event: Some(message),
    })
}

/// Decode a proto [`pb::SessionEvent`] into the domain event.
pub fn session_event_from_proto(event: &pb::SessionEvent) -> Result<SessionEvent, ApiError> {
    let message = event
        .event
        .as_ref()
        .ok_or_else(|| invalid("SessionEvent has no event"))?;
    Ok(match message {
        pb::session_event::Event::StateChanged(changed) => SessionEvent::StateChanged {
            session_id: SessionId::new(changed.session_id.clone()),
            state: session_state_from_proto(changed.state)?,
        },
        pb::session_event::Event::ConsentRequested(requested) => {
            let request = requested
                .request
                .as_ref()
                .ok_or_else(|| invalid("SessionConsentRequested has no request"))?;
            SessionEvent::ConsentRequested {
                request: consent_request_from_proto(request)?,
            }
        }
        pb::session_event::Event::ConsentDecided(decided) => SessionEvent::ConsentDecided {
            session_id: SessionId::new(decided.session_id.clone()),
            approved: decided.approved,
            by: decided.by.clone(),
        },
        pb::session_event::Event::TrackStarted(started) => SessionEvent::TrackStarted {
            session_id: SessionId::new(started.session_id.clone()),
            track_id: TrackId::new(started.track_id.clone()),
        },
        pb::session_event::Event::TrackStopped(stopped) => SessionEvent::TrackStopped {
            session_id: SessionId::new(stopped.session_id.clone()),
            track_id: TrackId::new(stopped.track_id.clone()),
            reason: end_reason_from_proto(stopped.reason)?,
        },
        pb::session_event::Event::InputReleased(released) => SessionEvent::InputReleased {
            session_id: SessionId::new(released.session_id.clone()),
            reason: end_reason_from_proto(released.reason)?,
        },
        pb::session_event::Event::DisplayChanged(changed) => {
            let event = changed
                .event
                .as_ref()
                .ok_or_else(|| invalid("SessionDisplayChanged has no display event"))?;
            SessionEvent::DisplayChanged {
                session_id: SessionId::new(changed.session_id.clone()),
                event: display_event_from_proto(event)?,
            }
        }
        pb::session_event::Event::SessionEnded(ended) => SessionEvent::Ended {
            session_id: SessionId::new(ended.session_id.clone()),
            reason: end_reason_from_proto(ended.reason)?,
        },
        pb::session_event::Event::Error(error) => {
            let api = error
                .error
                .as_ref()
                .ok_or_else(|| invalid("SessionError has no ApiError"))?;
            SessionEvent::Error {
                session_id: SessionId::new(error.session_id.clone()),
                error: api_error_from_proto(api)?,
            }
        }
    })
}

// ---------------------------------------------------------------------------
// Display events and capabilities
// ---------------------------------------------------------------------------

fn hdr_capability_to_proto(capability: &HdrCapability) -> pb::HdrCapability {
    pb::HdrCapability {
        modes: capability
            .modes
            .iter()
            .map(|mode| hdr_mode_to_proto(*mode) as i32)
            .collect(),
        max_luminance_nits: capability.max_luminance_nits,
        min_luminance_millinit: capability.min_luminance_millinit,
    }
}

fn hdr_capability_from_proto(capability: &pb::HdrCapability) -> Result<HdrCapability, ApiError> {
    Ok(HdrCapability {
        modes: capability
            .modes
            .iter()
            .map(|value| hdr_mode_from_proto(*value))
            .collect::<Result<Vec<_>, _>>()?,
        max_luminance_nits: capability.max_luminance_nits,
        min_luminance_millinit: capability.min_luminance_millinit,
    })
}

fn display_mode_to_proto(mode: &DisplayMode) -> pb::DisplayMode {
    pb::DisplayMode {
        width: mode.width,
        height: mode.height,
        refresh_hz: mode.refresh_hz,
        hdr: hdr_mode_to_proto(mode.hdr) as i32,
        reduced_blanking: mode.reduced_blanking,
    }
}

fn display_mode_from_proto(mode: &pb::DisplayMode) -> Result<DisplayMode, ApiError> {
    Ok(DisplayMode {
        width: mode.width,
        height: mode.height,
        refresh_hz: mode.refresh_hz,
        hdr: hdr_mode_from_proto(mode.hdr)?,
        reduced_blanking: mode.reduced_blanking,
    })
}

fn virtual_display_spec_to_proto(
    display: &VirtualDisplaySpec,
) -> Result<pb::VirtualDisplaySpec, ApiError> {
    Ok(pb::VirtualDisplaySpec {
        id: display.id.as_str().to_owned(),
        session_id: display.session_id.as_ref().map(|id| id.as_str().to_owned()),
        client_id: display.client_id.as_ref().map(|id| id.as_str().to_owned()),
        name: display.name.clone(),
        edid_serial: display.edid_serial.clone(),
        physical_width_mm: display.physical_mm.0,
        physical_height_mm: display.physical_mm.1,
        modes: display.modes.iter().map(display_mode_to_proto).collect(),
        preferred: Some(display_mode_to_proto(&display.preferred)),
        hdr: Some(hdr_capability_to_proto(&display.hdr)),
        rotation: rotation_to_proto(display.rotation) as i32,
        scale_percent: u32::from(display.scale_percent),
        audio: display.audio,
    })
}

fn virtual_display_spec_from_proto(
    display: &pb::VirtualDisplaySpec,
) -> Result<VirtualDisplaySpec, ApiError> {
    let preferred = match display.preferred.as_ref() {
        Some(mode) => display_mode_from_proto(mode)?,
        None => DisplayMode::new(0, 0, 0),
    };
    Ok(VirtualDisplaySpec {
        id: DisplayId::new(display.id.clone()),
        session_id: display.session_id.clone().map(SessionId::new),
        client_id: display.client_id.clone().map(ClientId::new),
        name: display.name.clone(),
        edid_serial: display.edid_serial.clone(),
        physical_mm: (display.physical_width_mm, display.physical_height_mm),
        modes: display
            .modes
            .iter()
            .map(display_mode_from_proto)
            .collect::<Result<Vec<_>, _>>()?,
        preferred,
        hdr: match display.hdr.as_ref() {
            Some(capability) => hdr_capability_from_proto(capability)?,
            None => HdrCapability::none(),
        },
        rotation: rotation_from_proto(display.rotation)?,
        scale_percent: u16::try_from(display.scale_percent).map_err(|_| {
            invalid(format!(
                "VirtualDisplaySpec.scale_percent {} does not fit u16",
                display.scale_percent
            ))
        })?,
        audio: display.audio,
    })
}

fn display_placement_to_proto(
    placement: &DisplayPlacement,
) -> Result<pb::DisplayPlacement, ApiError> {
    Ok(pb::DisplayPlacement {
        display_id: placement.display_id.as_str().to_owned(),
        x: placement.x,
        y: placement.y,
        width: placement.width,
        height: placement.height,
        scale_percent: u32::from(placement.scale_percent),
        rotation: rotation_to_proto(placement.rotation) as i32,
        primary: placement.primary,
    })
}

fn display_placement_from_proto(
    placement: &pb::DisplayPlacement,
) -> Result<DisplayPlacement, ApiError> {
    Ok(DisplayPlacement {
        display_id: DisplayId::new(placement.display_id.clone()),
        x: placement.x,
        y: placement.y,
        width: placement.width,
        height: placement.height,
        scale_percent: u16::try_from(placement.scale_percent).map_err(|_| {
            invalid(format!(
                "DisplayPlacement.scale_percent {} does not fit u16",
                placement.scale_percent
            ))
        })?,
        rotation: rotation_from_proto(placement.rotation)?,
        primary: placement.primary,
    })
}

fn display_topology_to_proto(topology: &DisplayTopology) -> Result<pb::DisplayTopology, ApiError> {
    Ok(pb::DisplayTopology {
        displays: topology
            .displays
            .iter()
            .map(display_placement_to_proto)
            .collect::<Result<Vec<_>, _>>()?,
    })
}

fn display_topology_from_proto(
    topology: &pb::DisplayTopology,
) -> Result<DisplayTopology, ApiError> {
    Ok(DisplayTopology {
        displays: topology
            .displays
            .iter()
            .map(display_placement_from_proto)
            .collect::<Result<Vec<_>, _>>()?,
    })
}

/// Encode a [`DisplayEvent`] as its proto message.
pub fn display_event_to_proto(event: &DisplayEvent) -> Result<pb::DisplayEvent, ApiError> {
    let message = match event {
        DisplayEvent::Added { display } => {
            pb::display_event::Event::Added(virtual_display_spec_to_proto(display)?)
        }
        DisplayEvent::Removed { display_id } => {
            pb::display_event::Event::Removed(display_id.as_str().to_owned())
        }
        DisplayEvent::ModeChanged { display_id, mode } => {
            pb::display_event::Event::ModeChanged(pb::DisplayModeChanged {
                display_id: display_id.as_str().to_owned(),
                mode: Some(display_mode_to_proto(mode)),
            })
        }
        DisplayEvent::TopologyChanged { topology } => {
            pb::display_event::Event::TopologyChanged(display_topology_to_proto(topology)?)
        }
        DisplayEvent::DpmsChanged { display_id, state } => {
            pb::display_event::Event::DpmsChanged(pb::DisplayDpmsChanged {
                display_id: display_id.as_str().to_owned(),
                state: dpms_state_to_proto(*state) as i32,
            })
        }
        DisplayEvent::Error { display_id, error } => {
            pb::display_event::Event::Error(pb::DisplayError {
                display_id: display_id.as_ref().map(|id| id.as_str().to_owned()),
                error: Some(api_error_to_proto(error)?),
            })
        }
    };
    Ok(pb::DisplayEvent {
        event: Some(message),
    })
}

/// Decode a proto [`pb::DisplayEvent`] into the domain event.
pub fn display_event_from_proto(event: &pb::DisplayEvent) -> Result<DisplayEvent, ApiError> {
    let message = event
        .event
        .as_ref()
        .ok_or_else(|| invalid("DisplayEvent has no event"))?;
    Ok(match message {
        pb::display_event::Event::Added(display) => DisplayEvent::Added {
            display: virtual_display_spec_from_proto(display)?,
        },
        pb::display_event::Event::Removed(display_id) => DisplayEvent::Removed {
            display_id: DisplayId::new(display_id.clone()),
        },
        pb::display_event::Event::ModeChanged(changed) => {
            let mode = changed
                .mode
                .as_ref()
                .ok_or_else(|| invalid("DisplayModeChanged has no mode"))?;
            DisplayEvent::ModeChanged {
                display_id: DisplayId::new(changed.display_id.clone()),
                mode: display_mode_from_proto(mode)?,
            }
        }
        pb::display_event::Event::TopologyChanged(topology) => DisplayEvent::TopologyChanged {
            topology: display_topology_from_proto(topology)?,
        },
        pb::display_event::Event::DpmsChanged(changed) => DisplayEvent::DpmsChanged {
            display_id: DisplayId::new(changed.display_id.clone()),
            state: dpms_state_from_proto(changed.state)?,
        },
        pb::display_event::Event::Error(error) => {
            let api = error
                .error
                .as_ref()
                .ok_or_else(|| invalid("DisplayError has no ApiError"))?;
            DisplayEvent::Error {
                display_id: error.display_id.clone().map(DisplayId::new),
                error: api_error_from_proto(api)?,
            }
        }
    })
}

fn display_method_to_proto(method: &DisplayMethod) -> Result<pb::DisplayMethod, ApiError> {
    Ok(pb::DisplayMethod {
        id: method.id.clone(),
        accepts: method.accepts.clone(),
        schemas: method.schemas.clone(),
        location: method_location_to_proto(method.location) as i32,
        outputs: method.outputs.clone(),
        interactions: method
            .interactions
            .iter()
            .map(|interaction| interaction_to_proto(*interaction) as i32)
            .collect(),
        configuration_schema: method.configuration_schema.clone(),
    })
}

fn display_method_from_proto(method: &pb::DisplayMethod) -> Result<DisplayMethod, ApiError> {
    Ok(DisplayMethod {
        id: method.id.clone(),
        accepts: method.accepts.clone(),
        schemas: method.schemas.clone(),
        location: method_location_from_proto(method.location)?,
        outputs: method.outputs.clone(),
        interactions: method
            .interactions
            .iter()
            .map(|value| interaction_from_proto(*value))
            .collect::<Result<Vec<_>, _>>()?,
        configuration_schema: method.configuration_schema.clone(),
    })
}

/// Encode [`DisplayCapabilities`] as the proto capability message.
pub fn display_capabilities_to_proto(
    capabilities: &DisplayCapabilities,
) -> Result<pb::DisplayCapabilities, ApiError> {
    Ok(pb::DisplayCapabilities {
        scene_versions: capabilities
            .scene_versions
            .iter()
            .map(|version| u32::from(*version))
            .collect(),
        methods: capabilities
            .methods
            .iter()
            .map(display_method_to_proto)
            .collect::<Result<Vec<_>, _>>()?,
        tiers: capabilities
            .tiers
            .iter()
            .map(|tier| rendering_tier_to_proto(*tier) as i32)
            .collect(),
        schemas: capabilities.schemas.clone(),
        max_update_rate_hz: capabilities.max_update_rate_hz,
        resource_budget_bytes: capabilities.resource_budget_bytes,
    })
}

/// Decode proto [`pb::DisplayCapabilities`] into the domain capability list.
pub fn display_capabilities_from_proto(
    capabilities: &pb::DisplayCapabilities,
) -> Result<DisplayCapabilities, ApiError> {
    Ok(DisplayCapabilities {
        scene_versions: capabilities
            .scene_versions
            .iter()
            .map(|version| {
                u16::try_from(*version).map_err(|_| {
                    invalid(format!(
                        "DisplayCapabilities.scene_versions entry {version} does not fit u16"
                    ))
                })
            })
            .collect::<Result<Vec<_>, _>>()?,
        methods: capabilities
            .methods
            .iter()
            .map(display_method_from_proto)
            .collect::<Result<Vec<_>, _>>()?,
        tiers: capabilities
            .tiers
            .iter()
            .map(|value| rendering_tier_from_proto(*value))
            .collect::<Result<Vec<_>, _>>()?,
        schemas: capabilities.schemas.clone(),
        max_update_rate_hz: capabilities.max_update_rate_hz,
        resource_budget_bytes: capabilities.resource_budget_bytes,
    })
}

fn display_profile_to_capabilities(
    profile: &DisplayProfile,
) -> Result<pb::DisplayCapabilities, ApiError> {
    match profile {
        DisplayProfile::Video => Ok(pb::DisplayCapabilities::default()),
        DisplayProfile::Scene { version, .. } => Ok(pb::DisplayCapabilities {
            scene_versions: vec![u32::from(*version)],
            ..Default::default()
        }),
    }
}

fn display_profile_from_capabilities(
    capabilities: &pb::DisplayCapabilities,
) -> Result<DisplayProfile, ApiError> {
    match capabilities.scene_versions.first() {
        None => Ok(DisplayProfile::Video),
        Some(version) => Ok(DisplayProfile::Scene {
            version: u16::try_from(*version).map_err(|_| {
                invalid(format!(
                    "HelloAck display scene version {version} does not fit u16"
                ))
            })?,
            // Capabilities cannot carry the initial scene; fabricate the
            // documented empty revision-zero snapshot.
            initial_scene: SceneSnapshot {
                revision: 0,
                full_display: VideoSurface { id: 1, channel: 0 },
            },
        }),
    }
}

// ---------------------------------------------------------------------------
// Scene commits
// ---------------------------------------------------------------------------

/// Encode a domain [`SceneCommit`] as its proto message.
///
/// Image placements become `SceneOp::upsert` nodes with id
/// `1 + ImagePlacement::node_id`. Other scene operations, the base revision,
/// and the definition id are not part of the domain commit.
pub fn scene_commit_to_proto(commit: &SceneCommit) -> Result<pb::SceneCommit, ApiError> {
    let operations = commit
        .images
        .iter()
        .enumerate()
        .map(|(index, image)| {
            let node_id = IMAGE_NODE_ID_OFFSET + u64::from(image.node_id);
            pb::SceneOp {
                node_id,
                operation: Some(pb::scene_op::Operation::Upsert(pb::SceneNode {
                    id: node_id,
                    transform: Some(pb::Transform {
                        translation_x: image.x,
                        translation_y: image.y,
                        width: image.width,
                        height: image.height,
                        scale_x_ppm: IMAGE_SCALE_PPM,
                        scale_y_ppm: IMAGE_SCALE_PPM,
                        ..Default::default()
                    }),
                    z: i32::try_from(index).unwrap_or(i32::MAX),
                    content: Some(pb::scene_node::Content::Image(pb::ResourceRef {
                        id: image.resource_id,
                        ..Default::default()
                    })),
                    ..Default::default()
                })),
            }
        })
        .collect();
    Ok(pb::SceneCommit {
        revision: commit.revision,
        operations,
        base_revision: None,
        definition_id: None,
    })
}

/// Decode a proto [`pb::SceneCommit`] into the domain commit.
///
/// Only `upsert` operations whose content is an image become placements.
/// `move`, `remove`, non-image content, `base_revision`, and `definition_id` are
/// ignored.
pub fn scene_commit_from_proto(commit: &pb::SceneCommit) -> Result<SceneCommit, ApiError> {
    let mut images = Vec::new();
    for operation in &commit.operations {
        let Some(pb::scene_op::Operation::Upsert(node)) = operation.operation.as_ref() else {
            continue;
        };
        let Some(pb::scene_node::Content::Image(image)) = node.content.as_ref() else {
            continue;
        };
        let raw_id = if node.id != 0 {
            node.id
        } else {
            operation.node_id
        };
        if raw_id < IMAGE_NODE_ID_OFFSET {
            return Err(invalid(format!(
                "SceneCommit image node id {raw_id} does not map to a u32 placement id"
            )));
        }
        let node_id = u32::try_from(raw_id - IMAGE_NODE_ID_OFFSET).map_err(|_| {
            invalid(format!(
                "SceneCommit image node id {raw_id} does not map to a u32 placement id"
            ))
        })?;
        let transform = node.transform.unwrap_or_default();
        images.push(ImagePlacement {
            node_id,
            resource_id: image.id,
            x: transform.translation_x,
            y: transform.translation_y,
            width: transform.width,
            height: transform.height,
        });
    }
    Ok(SceneCommit {
        revision: commit.revision,
        images,
    })
}

// ---------------------------------------------------------------------------
// Input events
// ---------------------------------------------------------------------------

fn pointer_button_to_proto(button: PointerButton) -> pb::PointerButton {
    match button {
        PointerButton::Left => pb::PointerButton::Left,
        PointerButton::Middle => pb::PointerButton::Middle,
        PointerButton::Right => pb::PointerButton::Right,
        PointerButton::Back => pb::PointerButton::Back,
        PointerButton::Forward => pb::PointerButton::Forward,
    }
}

fn pointer_button_from_proto(value: i32) -> Result<PointerButton, ApiError> {
    Ok(
        match enum_value::<pb::PointerButton>(value, "PointerButton")? {
            pb::PointerButton::Left => PointerButton::Left,
            pb::PointerButton::Middle => PointerButton::Middle,
            pb::PointerButton::Right => PointerButton::Right,
            pb::PointerButton::Back => PointerButton::Back,
            pb::PointerButton::Forward => PointerButton::Forward,
            pb::PointerButton::Unspecified => {
                return Err(invalid(
                    "PointerButton is unspecified in a protobuf message",
                ))
            }
        },
    )
}

fn touch_phase_to_proto(phase: TouchPhase) -> pb::TouchPhase {
    match phase {
        TouchPhase::Down => pb::TouchPhase::Down,
        TouchPhase::Move => pb::TouchPhase::Move,
        TouchPhase::Up => pb::TouchPhase::Up,
        TouchPhase::Cancel => pb::TouchPhase::Cancel,
    }
}

fn touch_phase_from_proto(value: i32) -> Result<TouchPhase, ApiError> {
    Ok(match enum_value::<pb::TouchPhase>(value, "TouchPhase")? {
        pb::TouchPhase::Down => TouchPhase::Down,
        pb::TouchPhase::Move => TouchPhase::Move,
        pb::TouchPhase::Up => TouchPhase::Up,
        pb::TouchPhase::Cancel => TouchPhase::Cancel,
        pb::TouchPhase::Unspecified => {
            return Err(invalid("TouchPhase is unspecified in a protobuf message"))
        }
    })
}

/// Encode a domain [`InputEvent`] as its proto message.
pub fn input_event_to_proto(event: &InputEvent) -> Result<pb::InputEvent, ApiError> {
    let message = match event {
        InputEvent::Key {
            code,
            down,
            modifiers,
        } => pb::input_event::Event::Key(pb::InputKey {
            code: *code,
            down: *down,
            modifiers: u32::from(modifiers.0),
        }),
        InputEvent::PointerAbsolute { display_id, x, y } => {
            pb::input_event::Event::PointerAbsolute(pb::InputPointerAbsolute {
                display_id: display_id.as_ref().map(|id| id.as_str().to_owned()),
                x: *x,
                y: *y,
            })
        }
        InputEvent::PointerRelative { dx, dy } => {
            pb::input_event::Event::PointerRelative(pb::InputPointerRelative { dx: *dx, dy: *dy })
        }
        InputEvent::Button { button, down } => pb::input_event::Event::Button(pb::InputButton {
            button: pointer_button_to_proto(*button) as i32,
            down: *down,
        }),
        InputEvent::Wheel { dx, dy } => {
            pb::input_event::Event::Wheel(pb::InputWheel { dx: *dx, dy: *dy })
        }
        InputEvent::Touch {
            contact,
            phase,
            display_id,
            x,
            y,
            pressure,
        } => pb::input_event::Event::Touch(pb::InputTouch {
            contact: *contact,
            phase: touch_phase_to_proto(*phase) as i32,
            display_id: display_id.as_ref().map(|id| id.as_str().to_owned()),
            x: *x,
            y: *y,
            pressure: u32::from(*pressure),
        }),
        InputEvent::Pen {
            phase,
            display_id,
            x,
            y,
            pressure,
            tilt_x,
            tilt_y,
        } => pb::input_event::Event::Pen(pb::InputPen {
            phase: touch_phase_to_proto(*phase) as i32,
            display_id: display_id.as_ref().map(|id| id.as_str().to_owned()),
            x: *x,
            y: *y,
            pressure: u32::from(*pressure),
            tilt_x: i32::from(*tilt_x),
            tilt_y: i32::from(*tilt_y),
        }),
        InputEvent::Clipboard { text } => {
            pb::input_event::Event::Clipboard(pb::InputClipboard { text: text.clone() })
        }
        InputEvent::ReleaseAll => pb::input_event::Event::ReleaseAll(true),
    };
    Ok(pb::InputEvent {
        event: Some(message),
    })
}

/// Decode a proto [`pb::InputEvent`] into the domain event.
///
/// Values that do not fit the domain's narrower integer fields are reported as
/// typed `invalid_request` errors instead of being truncated.
pub fn input_event_from_proto(event: &pb::InputEvent) -> Result<InputEvent, ApiError> {
    let message = event
        .event
        .as_ref()
        .ok_or_else(|| invalid("InputEvent has no event"))?;
    Ok(match message {
        pb::input_event::Event::Key(key) => {
            let modifiers = u8::try_from(key.modifiers).map_err(|_| {
                invalid(format!(
                    "InputKey.modifiers {} does not fit the domain modifier byte",
                    key.modifiers
                ))
            })?;
            InputEvent::Key {
                code: key.code,
                down: key.down,
                modifiers: KeyModifiers::new(modifiers),
            }
        }
        pb::input_event::Event::PointerAbsolute(pointer) => InputEvent::PointerAbsolute {
            display_id: pointer.display_id.clone().map(DisplayId::new),
            x: pointer.x,
            y: pointer.y,
        },
        pb::input_event::Event::PointerRelative(pointer) => InputEvent::PointerRelative {
            dx: pointer.dx,
            dy: pointer.dy,
        },
        pb::input_event::Event::Button(button) => InputEvent::Button {
            button: pointer_button_from_proto(button.button)?,
            down: button.down,
        },
        pb::input_event::Event::Wheel(wheel) => InputEvent::Wheel {
            dx: wheel.dx,
            dy: wheel.dy,
        },
        pb::input_event::Event::Touch(touch) => InputEvent::Touch {
            contact: touch.contact,
            phase: touch_phase_from_proto(touch.phase)?,
            display_id: touch.display_id.clone().map(DisplayId::new),
            x: touch.x,
            y: touch.y,
            pressure: u16::try_from(touch.pressure).map_err(|_| {
                invalid(format!(
                    "InputTouch.pressure {} does not fit the domain u16",
                    touch.pressure
                ))
            })?,
        },
        pb::input_event::Event::Pen(pen) => InputEvent::Pen {
            phase: touch_phase_from_proto(pen.phase)?,
            display_id: pen.display_id.clone().map(DisplayId::new),
            x: pen.x,
            y: pen.y,
            pressure: u16::try_from(pen.pressure).map_err(|_| {
                invalid(format!(
                    "InputPen.pressure {} does not fit the domain u16",
                    pen.pressure
                ))
            })?,
            tilt_x: i16::try_from(pen.tilt_x).map_err(|_| {
                invalid(format!(
                    "InputPen.tilt_x {} does not fit the domain i16",
                    pen.tilt_x
                ))
            })?,
            tilt_y: i16::try_from(pen.tilt_y).map_err(|_| {
                invalid(format!(
                    "InputPen.tilt_y {} does not fit the domain i16",
                    pen.tilt_y
                ))
            })?,
        },
        pb::input_event::Event::Clipboard(clipboard) => InputEvent::Clipboard {
            text: clipboard.text.clone(),
        },
        // Proto3 gives the release flag presence through the oneof; both values
        // still mean "release everything" to the domain model.
        pb::input_event::Event::ReleaseAll(_) => InputEvent::ReleaseAll,
    })
}

// ---------------------------------------------------------------------------
// Handshake and control envelope
// ---------------------------------------------------------------------------

/// Encode the domain `Hello` variant as its proto message.
pub fn hello_to_proto(message: &ControlMessage) -> Result<pb::Hello, ApiError> {
    let ControlMessage::Hello {
        session_id,
        token,
        wire_formats,
        protocol,
        display,
    } = message
    else {
        return Err(internal("hello_to_proto requires ControlMessage::Hello"));
    };
    Ok(pb::Hello {
        session_id: session_id.as_str().to_owned(),
        token: token.clone(),
        protocol: protocol.map(|version| pb::ProtocolVersion {
            major: version.major.into(),
            minor: version.minor.into(),
        }),
        wire_formats: wire_formats
            .iter()
            .map(|format| wire_format_to_proto(*format) as i32)
            .collect(),
        display: match display {
            Some(capabilities) => Some(display_capabilities_to_proto(capabilities)?),
            None => None,
        },
        client_id: None,
        capabilities: Vec::new(),
        definitions: Vec::new(),
    })
}

/// Decode a proto [`pb::Hello`] into the domain `Hello` variant.
///
/// The proto `client_id`, `capabilities`, and `definitions` fields have no
/// domain counterpart and are ignored.
pub fn hello_from_proto(hello: &pb::Hello) -> Result<ControlMessage, ApiError> {
    Ok(ControlMessage::Hello {
        session_id: SessionId::new(hello.session_id.clone()),
        token: hello.token.clone(),
        wire_formats: hello
            .wire_formats
            .iter()
            .map(|value| wire_format_from_proto(*value))
            .collect(),
        protocol: hello.protocol.as_ref().map(protocol_from_proto),
        display: match hello.display.as_ref() {
            Some(capabilities) => Some(display_capabilities_from_proto(capabilities)?),
            None => None,
        },
    })
}

fn protocol_from_proto(version: &pb::ProtocolVersion) -> ProtocolVersion {
    ProtocolVersion {
        major: version.major.min(u16::MAX as u32) as u16,
        minor: version.minor.min(u16::MAX as u32) as u16,
    }
}

/// Encode the domain `HelloAck` variant as its proto message.
///
/// The display profile is projected onto capabilities; see the module
/// documentation for the loss.
pub fn hello_ack_to_proto(message: &ControlMessage) -> Result<pb::HelloAck, ApiError> {
    let ControlMessage::HelloAck {
        session,
        wire_format,
        protocol,
        display,
    } = message
    else {
        return Err(internal(
            "hello_ack_to_proto requires ControlMessage::HelloAck",
        ));
    };
    Ok(pb::HelloAck {
        session: Some(session_to_proto(session)),
        wire_format: wire_format_to_proto(*wire_format) as i32,
        display: match display {
            Some(profile) => Some(display_profile_to_capabilities(profile)?),
            None => None,
        },
        protocol: protocol.map(|version| pb::ProtocolVersion {
            major: version.major.into(),
            minor: version.minor.into(),
        }),
        server_id: None,
        definition: None,
        need_definition: false,
    })
}

/// Decode a proto [`pb::HelloAck`] into the domain `HelloAck` variant.
///
/// The session is reconstructed as a placeholder and the display profile from
/// capabilities; see [`session_from_proto`] and the module documentation.
pub fn hello_ack_from_proto(hello_ack: &pb::HelloAck) -> Result<ControlMessage, ApiError> {
    let session = hello_ack
        .session
        .as_ref()
        .ok_or_else(|| invalid("HelloAck has no session"))?;
    Ok(ControlMessage::HelloAck {
        session: session_from_proto(session),
        wire_format: wire_format_from_proto(hello_ack.wire_format),
        protocol: hello_ack.protocol.as_ref().map(protocol_from_proto),
        display: match hello_ack.display.as_ref() {
            Some(capabilities) => Some(display_profile_from_capabilities(capabilities)?),
            None => None,
        },
    })
}

/// Encode a domain [`ControlMessage`] as the proto envelope.
///
/// Display-channel-only variants have no domain counterpart, and the domain
/// `Session` variant does not exist (a bare proto `Session` is rejected on
/// decode). Every domain variant is emitted.
pub fn control_message_to_proto(message: &ControlMessage) -> Result<pb::ControlMessage, ApiError> {
    let message = match message {
        ControlMessage::Hello { .. } => {
            pb::control_message::Message::Hello(hello_to_proto(message)?)
        }
        ControlMessage::HelloAck { .. } => {
            pb::control_message::Message::HelloAck(hello_ack_to_proto(message)?)
        }
        ControlMessage::SceneCommit { commit } => {
            pb::control_message::Message::SceneCommit(scene_commit_to_proto(commit)?)
        }
        ControlMessage::Input { event } => {
            pb::control_message::Message::Input(input_event_to_proto(event)?)
        }
        ControlMessage::InputLatency {
            event,
            client_sent_micros,
            nonce,
        } => pb::control_message::Message::InputLatency(pb::InputLatency {
            event: Some(input_event_to_proto(event)?),
            client_sent_micros: *client_sent_micros,
            nonce: *nonce,
        }),
        ControlMessage::InputLatencyAck {
            nonce,
            client_sent_micros,
            server_received_micros,
            latest_frame_sequence,
        } => pb::control_message::Message::InputLatencyAck(pb::InputLatencyAck {
            nonce: *nonce,
            client_sent_micros: *client_sent_micros,
            server_received_micros: *server_received_micros,
            latest_frame_sequence: *latest_frame_sequence,
        }),
        ControlMessage::Event { event } => {
            pb::control_message::Message::Event(session_event_to_proto(event)?)
        }
        ControlMessage::Ping { nonce } => {
            pb::control_message::Message::Ping(pb::Ping { nonce: *nonce })
        }
        ControlMessage::Pong { nonce } => {
            pb::control_message::Message::Pong(pb::Pong { nonce: *nonce })
        }
        ControlMessage::Error { error } => {
            pb::control_message::Message::Error(api_error_to_proto(error)?)
        }
        ControlMessage::Bye { reason } => pb::control_message::Message::Bye(pb::Bye {
            reason: end_reason_to_proto(*reason) as i32,
        }),
        ControlMessage::CaptureStart { video, audio } => {
            pb::control_message::Message::CaptureStart(pb::CaptureStart {
                video: *video,
                audio: *audio,
            })
        }
        ControlMessage::CaptureStop { video, audio } => {
            pb::control_message::Message::CaptureStop(pb::CaptureStop {
                video: *video,
                audio: *audio,
            })
        }
        ControlMessage::CaptureState {
            video,
            audio,
            video_codec,
            width,
            height,
            error,
        } => pb::control_message::Message::CaptureState(pb::CaptureState {
            video: *video,
            audio: *audio,
            video_codec: video_codec.clone(),
            width: width.map(u32::from),
            height: height.map(u32::from),
            error: match error {
                Some(error) => Some(api_error_to_proto(error)?),
                None => None,
            },
        }),
        ControlMessage::KeyframeRequest { track } => {
            pb::control_message::Message::KeyframeRequest(pb::KeyframeRequest {
                track_id: track.as_ref().map(|track| track.as_str().to_owned()),
            })
        }
    };
    Ok(pb::ControlMessage {
        message: Some(message),
    })
}

/// Decode a proto [`pb::ControlMessage`] envelope into the domain message.
///
/// Proto variants that belong to the reliable Display channel, and the bare
/// prepared-session view, are rejected with a typed `invalid_request` error
/// instead of being silently mapped.
pub fn control_message_from_proto(
    message: &pb::ControlMessage,
) -> Result<ControlMessage, ApiError> {
    let message = message
        .message
        .as_ref()
        .ok_or_else(|| invalid("empty protobuf ControlMessage"))?;
    match message {
        pb::control_message::Message::Hello(hello) => hello_from_proto(hello),
        pb::control_message::Message::HelloAck(hello_ack) => hello_ack_from_proto(hello_ack),
        pb::control_message::Message::Session(_) => Err(invalid(
            "the protobuf Session view is not a control message; use HelloAck",
        )),
        pb::control_message::Message::Error(error) => Ok(ControlMessage::Error {
            error: api_error_from_proto(error)?,
        }),
        pb::control_message::Message::SceneCommit(commit) => Ok(ControlMessage::SceneCommit {
            commit: scene_commit_from_proto(commit)?,
        }),
        pb::control_message::Message::Input(event) => Ok(ControlMessage::Input {
            event: input_event_from_proto(event)?,
        }),
        pb::control_message::Message::InputLatency(latency) => {
            let event = latency
                .event
                .as_ref()
                .ok_or_else(|| invalid("InputLatency has no event"))?;
            Ok(ControlMessage::InputLatency {
                event: input_event_from_proto(event)?,
                client_sent_micros: latency.client_sent_micros,
                nonce: latency.nonce,
            })
        }
        pb::control_message::Message::InputLatencyAck(ack) => Ok(ControlMessage::InputLatencyAck {
            nonce: ack.nonce,
            client_sent_micros: ack.client_sent_micros,
            server_received_micros: ack.server_received_micros,
            latest_frame_sequence: ack.latest_frame_sequence,
        }),
        pb::control_message::Message::Event(event) => Ok(ControlMessage::Event {
            event: session_event_from_proto(event)?,
        }),
        pb::control_message::Message::Ping(ping) => Ok(ControlMessage::Ping { nonce: ping.nonce }),
        pb::control_message::Message::Pong(pong) => Ok(ControlMessage::Pong { nonce: pong.nonce }),
        pb::control_message::Message::Bye(bye) => Ok(ControlMessage::Bye {
            reason: end_reason_from_proto(bye.reason)?,
        }),
        pb::control_message::Message::CaptureStart(start) => Ok(ControlMessage::CaptureStart {
            video: start.video,
            audio: start.audio,
        }),
        pb::control_message::Message::CaptureStop(stop) => Ok(ControlMessage::CaptureStop {
            video: stop.video,
            audio: stop.audio,
        }),
        pb::control_message::Message::CaptureState(state) => Ok(ControlMessage::CaptureState {
            video: state.video,
            audio: state.audio,
            video_codec: state.video_codec.clone(),
            width: state
                .width
                .map(|width| {
                    u16::try_from(width).map_err(|_| {
                        invalid(format!(
                            "CaptureState.width {width} does not fit the domain u16"
                        ))
                    })
                })
                .transpose()?,
            height: state
                .height
                .map(|height| {
                    u16::try_from(height).map_err(|_| {
                        invalid(format!(
                            "CaptureState.height {height} does not fit the domain u16"
                        ))
                    })
                })
                .transpose()?,
            error: match state.error.as_ref() {
                Some(error) => Some(api_error_from_proto(error)?),
                None => None,
            },
        }),
        pb::control_message::Message::KeyframeRequest(request) => {
            Ok(ControlMessage::KeyframeRequest {
                track: request.track_id.clone().map(TrackId::new),
            })
        }
        pb::control_message::Message::DataUpdate(_)
        | pb::control_message::Message::DefinitionPatch(_)
        | pb::control_message::Message::ActionInvoke(_)
        | pb::control_message::Message::InteractionEvent(_)
        | pb::control_message::Message::Definition(_)
        | pb::control_message::Message::DefinitionRef(_) => Err(invalid(
            "this protobuf message belongs on the reliable Display channel, not the control channel",
        )),
    }
}
