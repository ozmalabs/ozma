// SPDX-License-Identifier: AGPL-3.0-only
//! Transport and channel vocabulary. A session has typed channels; a
//! transport is an adapter that carries them.

use std::fmt;

use serde::{Deserialize, Serialize};

use crate::ids::{SessionId, TrackId};

/// A way to reach a node or carry a session.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TransportMode {
    /// Native QUIC/WebTransport on one UDP port.
    Quic,
    /// Raw RTP/UDP, including the Moonlight-compatible path.
    Udp,
    /// RTSP over TCP with `$` interleaved framing.
    TcpInterleaved,
    /// Local Unix domain socket plus a stdio proxy.
    UnixSocket,
    /// SSH subsystem or port-forwarded stream.
    Ssh,
    /// HLS/LL-HLS/MJPEG fallback.
    Hls,
    /// WireGuard relay when direct connectivity fails.
    Relay,
    /// In-process fake for tests and local bring-up.
    Loopback,
}

/// How a candidate path reaches the node.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TransportCandidateKind {
    /// Directly reachable node address.
    Host,
    /// Node address observed by a STUN server.
    ServerReflexive,
    /// Node address reached through a TURN relay.
    Relay,
}

/// A TURN allocation a client may use to reach a node through a relay.
///
/// The credential is short-lived and scoped to one session. It is serialized
/// only in the session offer and must never be logged or emitted in events;
/// [`fmt::Debug`] redacts it.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TurnRelay {
    pub server: String,
    pub realm: String,
    pub nonce: String,
    pub username: String,
    /// Short-lived credential. Never log or include in events.
    pub credential: String,
    pub transport: TransportMode,
    pub ttl_seconds: u64,
    /// Peer relay IPs to authorize on the listener's allocation.
    ///
    /// Runtime-only signalling: populated by the controller when a peer
    /// allocates on a different TURN server. JSON peers that omit it default to
    /// an empty list; the protobuf/SDK contract does not carry it yet.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub permission_ips: Vec<String>,
}

impl fmt::Debug for TurnRelay {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TurnRelay")
            .field("server", &self.server)
            .field("realm", &self.realm)
            .field("nonce", &self.nonce)
            .field("username", &self.username)
            .field("credential", &"<redacted>")
            .field("transport", &self.transport)
            .field("ttl_seconds", &self.ttl_seconds)
            .field("permission_ips", &self.permission_ips)
            .finish()
    }
}

/// One path a client may use to reach a node.
///
/// Candidates are ordered by descending priority by the sender, but clients
/// measure and select independently. `expires_at` is an absolute Unix time in
/// milliseconds.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TransportCandidate {
    pub kind: TransportCandidateKind,
    pub mode: TransportMode,
    pub endpoint: String,
    #[serde(default)]
    pub priority: u32,
    #[serde(default)]
    pub expires_at: u64,
    #[serde(default)]
    pub certificate_fingerprint: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub relay: Option<TurnRelay>,
}

/// Logical channel carried inside a session.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChannelKind {
    Control,
    Input,
    Video,
    Audio,
    Mic,
    Telemetry,
    Bulk,
    /// Client -> node encoded camera video. Carries H.264 access units using
    /// the same fragmentation header as the node -> client video channels.
    Camera,
    /// Reliable, ordered display traffic: definitions, definition patches,
    /// scene commits, data updates, and action descriptors/invocations.
    Display,
}

/// Encoding selected for the rest of a session after negotiation.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WireFormat {
    /// Legacy JSON control path and REST/debug compatibility.
    Json,
    /// Canonical protobuf encoding.
    Protobuf,
}

impl Default for WireFormat {
    /// JSON is the compatibility default, so a peer that predates wire-format
    /// negotiation and omits the field is understood as JSON.
    fn default() -> Self {
        Self::Json
    }
}

impl WireFormat {
    /// Stable string used on the wire and in diagnostics.
    pub const fn wire_name(self) -> &'static str {
        match self {
            Self::Json => "json",
            Self::Protobuf => "protobuf",
        }
    }

    /// Parse a stable wire name produced by [`WireFormat::wire_name`].
    pub fn from_wire_name(name: &str) -> Option<Self> {
        match name {
            "json" => Some(Self::Json),
            "protobuf" => Some(Self::Protobuf),
            _ => None,
        }
    }

    /// Deterministically select the encoding both peers support.
    ///
    /// Protobuf is preferred over JSON regardless of the order of either
    /// list, so negotiation is symmetric. Returns `None` when the peers have
    /// no format in common.
    pub fn negotiate(local: &[WireFormat], remote: &[WireFormat]) -> Option<WireFormat> {
        [WireFormat::Protobuf, WireFormat::Json]
            .into_iter()
            .find(|candidate| local.contains(candidate) && remote.contains(candidate))
    }
}

/// Scheduling priority. Realtime channels must never be starved by video.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChannelPriority {
    Realtime,
    High,
    Normal,
    Low,
    Bulk,
}

/// One channel in a transport descriptor.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChannelDescriptor {
    pub id: u8,
    pub kind: ChannelKind,
    pub priority: ChannelPriority,
    pub reliable: bool,
    #[serde(default)]
    pub track_id: Option<TrackId>,
    #[serde(default = "default_max_payload")]
    pub max_payload: u16,
}

fn default_max_payload() -> u16 {
    1200
}

/// A reachable transport endpoint for a prepared session.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TransportDescriptor {
    pub mode: TransportMode,
    #[serde(default)]
    pub endpoint: Option<String>,
    #[serde(default)]
    pub secure: bool,
    #[serde(default)]
    pub alpn: Option<String>,
    #[serde(default)]
    pub certificate_fingerprint: Option<String>,
    #[serde(default)]
    pub channels: Vec<ChannelDescriptor>,
    /// Host, server-reflexive and relay paths for this transport. Older peers
    /// omit the field and fall back to `endpoint`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub candidates: Vec<TransportCandidate>,
}

/// How a client obtains the native transport endpoint and the certificate it
/// must pin. The certificate is base64 DER so the response is plain JSON.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TransportInfo {
    pub endpoint: String,
    pub fingerprint: String,
    pub certificate_der_base64: String,
}

/// What a client receives after creating a session and before it connects
/// media. The token is scoped to the session and short-lived.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionOffer {
    pub session_id: SessionId,
    pub token: String,
    pub transports: Vec<TransportDescriptor>,
    pub expires_at: u64,
    /// Session-wide candidate list. Relay credentials here are session-scoped
    /// and must never be logged or emitted in events.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub candidates: Vec<TransportCandidate>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn camera_channel_has_a_stable_wire_name() {
        assert_eq!(
            serde_json::to_string(&ChannelKind::Camera).unwrap(),
            "\"camera\""
        );
        assert_eq!(
            serde_json::from_str::<ChannelKind>("\"mic\"").unwrap(),
            ChannelKind::Mic
        );
    }

    #[test]
    fn display_channel_has_a_stable_wire_name() {
        assert_eq!(
            serde_json::to_string(&ChannelKind::Display).unwrap(),
            "\"display\""
        );
        assert_eq!(
            serde_json::from_str::<ChannelKind>("\"display\"").unwrap(),
            ChannelKind::Display
        );
    }

    #[test]
    fn wire_format_has_stable_wire_names() {
        assert_eq!(WireFormat::Json.wire_name(), "json");
        assert_eq!(WireFormat::Protobuf.wire_name(), "protobuf");
        assert_eq!(
            serde_json::to_string(&WireFormat::Json).unwrap(),
            "\"json\""
        );
        assert_eq!(
            serde_json::to_string(&WireFormat::Protobuf).unwrap(),
            "\"protobuf\""
        );
        assert_eq!(
            serde_json::from_str::<WireFormat>("\"protobuf\"").unwrap(),
            WireFormat::Protobuf
        );
        assert_eq!(WireFormat::from_wire_name("json"), Some(WireFormat::Json));
        assert_eq!(WireFormat::from_wire_name("cbor"), None);
    }

    #[test]
    fn wire_format_defaults_to_json_for_legacy_peers() {
        assert_eq!(WireFormat::default(), WireFormat::Json);
    }

    #[test]
    fn negotiation_prefers_protobuf_then_json() {
        let both = [WireFormat::Json, WireFormat::Protobuf];
        assert_eq!(
            WireFormat::negotiate(&both, &both),
            Some(WireFormat::Protobuf)
        );
        // Local order does not matter.
        assert_eq!(
            WireFormat::negotiate(
                &[WireFormat::Protobuf, WireFormat::Json],
                &[WireFormat::Json, WireFormat::Protobuf]
            ),
            Some(WireFormat::Protobuf)
        );
        // JSON is used when it is the only shared format.
        assert_eq!(
            WireFormat::negotiate(
                &[WireFormat::Protobuf, WireFormat::Json],
                &[WireFormat::Json]
            ),
            Some(WireFormat::Json)
        );
    }

    #[test]
    fn negotiation_is_symmetric_already() {
        let local = [WireFormat::Protobuf, WireFormat::Json];
        let remote = [WireFormat::Json];
        let forward = WireFormat::negotiate(&local, &remote);
        let reverse = WireFormat::negotiate(&remote, &local);
        assert_eq!(forward, reverse);
        assert_eq!(forward, Some(WireFormat::Json));

        let only_local = [WireFormat::Protobuf];
        let only_remote = [WireFormat::Json];
        assert_eq!(
            WireFormat::negotiate(&only_local, &only_remote),
            WireFormat::negotiate(&only_remote, &only_local)
        );
        assert_eq!(WireFormat::negotiate(&only_local, &only_remote), None);
    }

    #[test]
    fn negotiation_returns_none_without_overlap() {
        assert_eq!(WireFormat::negotiate(&[WireFormat::Json], &[]), None);
        assert_eq!(WireFormat::negotiate(&[], &[WireFormat::Protobuf]), None);
        assert_eq!(WireFormat::negotiate(&[], &[]), None);
        assert_eq!(
            WireFormat::negotiate(&[WireFormat::Protobuf], &[WireFormat::Json]),
            None
        );
    }

    #[test]
    fn old_descriptor_json_without_candidates_still_parses() {
        let json = r#"{
            "mode": "quic",
            "endpoint": "192.0.2.10:4433",
            "secure": true,
            "alpn": "ozma/1",
            "certificate_fingerprint": "sha256:00",
            "channels": []
        }"#;
        let descriptor: TransportDescriptor = serde_json::from_str(json).unwrap();
        assert!(descriptor.candidates.is_empty());

        let encoded = serde_json::to_string(&descriptor).unwrap();
        assert!(!encoded.contains("candidates"));
    }

    #[test]
    fn old_offer_json_without_candidates_still_parses() {
        let json = r#"{
            "session_id": "session-1",
            "token": "token",
            "transports": [],
            "expires_at": 1700000000000
        }"#;
        let offer: SessionOffer = serde_json::from_str(json).unwrap();
        assert!(offer.candidates.is_empty());
        assert!(!serde_json::to_string(&offer)
            .unwrap()
            .contains("candidates"));
    }

    #[test]
    fn candidate_json_roundtrips_with_relay() {
        let candidate = TransportCandidate {
            kind: TransportCandidateKind::Relay,
            mode: TransportMode::Relay,
            endpoint: "turn://relay.example:3478".to_string(),
            priority: 10,
            expires_at: 1_700_000_300_000,
            certificate_fingerprint: None,
            relay: Some(TurnRelay {
                server: "relay.example:3478".to_string(),
                realm: "ozma".to_string(),
                nonce: "nonce-1".to_string(),
                username: "session-1".to_string(),
                credential: "short-lived-secret".to_string(),
                transport: TransportMode::Relay,
                ttl_seconds: 300,
                permission_ips: vec!["127.0.0.3".to_string()],
            }),
        };
        let json = serde_json::to_string(&candidate).unwrap();
        let back: TransportCandidate = serde_json::from_str(&json).unwrap();
        assert_eq!(back, candidate);
        assert_eq!(
            serde_json::to_string(&TransportCandidateKind::ServerReflexive).unwrap(),
            "\"server_reflexive\""
        );
        assert_eq!(
            serde_json::to_string(&TransportCandidateKind::Relay).unwrap(),
            "\"relay\""
        );
    }

    #[test]
    fn channel_descriptor_roundtrips() {
        let descriptor = ChannelDescriptor {
            id: 1,
            kind: ChannelKind::Video,
            priority: ChannelPriority::Normal,
            reliable: false,
            track_id: Some(TrackId::new("video0")),
            max_payload: 1200,
        };
        let json = serde_json::to_string(&descriptor).unwrap();
        let back: ChannelDescriptor = serde_json::from_str(&json).unwrap();
        assert_eq!(back, descriptor);
    }
}
