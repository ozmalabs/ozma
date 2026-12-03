// SPDX-License-Identifier: AGPL-3.0-only
//! Candidate and TURN relay conversion tests.

use ozma_protocol::transport::{
    TransportCandidate, TransportCandidateKind, TransportMode, TurnRelay,
};
use ozma_protocol_convert::{
    transport_candidate_from_proto, transport_candidate_kind_from_proto,
    transport_candidate_kind_to_proto, transport_candidate_to_proto, transport_mode_from_proto,
    transport_mode_to_proto, turn_relay_from_proto, turn_relay_to_proto,
};
use ozma_protocol_proto::v1 as pb;

fn relay() -> TurnRelay {
    TurnRelay {
        server: "relay.example:3478".to_string(),
        realm: "ozma".to_string(),
        nonce: "nonce-1".to_string(),
        username: "session-1".to_string(),
        credential: "short-lived-secret".to_string(),
        transport: TransportMode::Relay,
        ttl_seconds: 300,
        permission_ips: Vec::new(),
    }
}

#[test]
fn relay_permission_ips_are_runtime_only() {
    let mut relay = relay();
    relay.permission_ips = vec!["127.0.0.3".to_string()];
    let proto = turn_relay_to_proto(&relay);
    let back = turn_relay_from_proto(&proto).unwrap();
    assert!(back.permission_ips.is_empty());
}

#[test]
fn transport_modes_roundtrip() {
    for mode in [
        TransportMode::Quic,
        TransportMode::Udp,
        TransportMode::TcpInterleaved,
        TransportMode::UnixSocket,
        TransportMode::Ssh,
        TransportMode::Hls,
        TransportMode::Relay,
        TransportMode::Loopback,
    ] {
        let proto = transport_mode_to_proto(mode);
        assert_eq!(transport_mode_from_proto(proto as i32).unwrap(), mode);
    }
    assert!(transport_mode_from_proto(pb::TransportMode::Unspecified as i32).is_err());
    assert!(transport_mode_from_proto(999).is_err());
}

#[test]
fn candidate_kinds_roundtrip() {
    for kind in [
        TransportCandidateKind::Host,
        TransportCandidateKind::ServerReflexive,
        TransportCandidateKind::Relay,
    ] {
        let proto = transport_candidate_kind_to_proto(kind);
        assert_eq!(
            transport_candidate_kind_from_proto(proto as i32).unwrap(),
            kind
        );
    }
    assert!(
        transport_candidate_kind_from_proto(pb::TransportCandidateKind::Unspecified as i32)
            .is_err()
    );
    assert!(transport_candidate_kind_from_proto(999).is_err());
}

#[test]
fn candidate_with_relay_roundtrips() {
    let candidate = TransportCandidate {
        kind: TransportCandidateKind::Relay,
        mode: TransportMode::Relay,
        endpoint: "turn://relay.example:3478".to_string(),
        priority: 10,
        expires_at: 1_700_000_300_000,
        certificate_fingerprint: None,
        relay: Some(relay()),
    };

    let proto = transport_candidate_to_proto(&candidate);
    assert_eq!(proto.kind, pb::TransportCandidateKind::Relay as i32);
    assert_eq!(proto.mode, pb::TransportMode::Relay as i32);
    let decoded = transport_candidate_from_proto(&proto).unwrap();
    assert_eq!(decoded, candidate);
}

#[test]
fn candidate_without_optional_fields_roundtrips() {
    let candidate = TransportCandidate {
        kind: TransportCandidateKind::Host,
        mode: TransportMode::Quic,
        endpoint: "192.0.2.10:4433".to_string(),
        priority: 100,
        expires_at: 1_700_000_060_000,
        certificate_fingerprint: None,
        relay: None,
    };

    let proto = transport_candidate_to_proto(&candidate);
    assert!(proto.certificate_fingerprint.is_none());
    assert!(proto.relay.is_none());
    assert_eq!(transport_candidate_from_proto(&proto).unwrap(), candidate);
}

#[test]
fn relay_roundtrips_and_redacts_its_credential_in_debug() {
    let relay = relay();
    let proto = turn_relay_to_proto(&relay);
    assert_eq!(proto.credential, relay.credential);
    assert_eq!(turn_relay_from_proto(&proto).unwrap(), relay);

    let debug = format!("{relay:?}");
    assert!(debug.contains("<redacted>"));
    assert!(!debug.contains(&relay.credential));
    assert!(!debug.contains("short-lived-secret"));

    let candidate = TransportCandidate {
        kind: TransportCandidateKind::Relay,
        mode: TransportMode::Relay,
        endpoint: "turn://relay.example:3478".to_string(),
        priority: 10,
        expires_at: 1_700_000_300_000,
        certificate_fingerprint: None,
        relay: Some(relay),
    };
    assert!(!format!("{candidate:?}").contains("short-lived-secret"));
}
