//! Session candidate ordering shared by native and browser clients.
//!
//! Session offers carry host, server-reflexive and relay candidates in a
//! priority order chosen by the node. Clients still make their own selection:
//! direct paths are tried before relay paths, then by descending priority and
//! finally by endpoint so the order is deterministic. Expired candidates are
//! never attempted, but an offer without any candidate field keeps the legacy
//! single-endpoint behaviour.

use std::collections::HashSet;

use ozma_protocol::{SessionOffer, TransportCandidate, TransportCandidateKind, TransportMode};

/// True when the offer uses the candidate model.
///
/// An offer with an empty candidate list is a legacy offer and should connect
/// to `TransportDescriptor::endpoint`. An offer that lists candidates but has
/// none live must not silently fall back to the descriptor endpoint.
pub fn has_candidates(offer: &SessionOffer) -> bool {
    !offer.candidates.is_empty()
        || offer
            .transports
            .iter()
            .any(|transport| !transport.candidates.is_empty())
}

/// Merge, filter and order the candidates in an offer.
///
/// Session-wide and per-descriptor candidates are deduplicated by mode and
/// endpoint. Only QUIC and relay candidates are returned: those are the paths
/// the native client can dial. Direct host/server-reflexive candidates sort
/// before relay candidates regardless of numeric priority; within a class the
/// higher priority wins.
pub fn session_candidates(offer: &SessionOffer, now_ms: u64) -> Vec<TransportCandidate> {
    let configured = offer.candidates.iter().chain(
        offer
            .transports
            .iter()
            .flat_map(|transport| transport.candidates.iter()),
    );
    let mut seen = HashSet::new();
    let mut candidates = Vec::new();
    for candidate in configured {
        if !matches!(candidate.mode, TransportMode::Quic | TransportMode::Relay) {
            continue;
        }
        if candidate.expires_at != 0 && candidate.expires_at <= now_ms {
            continue;
        }
        if seen.insert((candidate.mode, candidate.endpoint.clone())) {
            candidates.push(candidate.clone());
        }
    }
    candidates.sort_by(|left, right| {
        is_relay(left)
            .cmp(&is_relay(right))
            .then_with(|| right.priority.cmp(&left.priority))
            .then_with(|| kind_rank(right.kind).cmp(&kind_rank(left.kind)))
            .then_with(|| left.endpoint.cmp(&right.endpoint))
    });
    candidates
}

/// Whether a candidate must be reached through a relay.
pub fn is_relay(candidate: &TransportCandidate) -> bool {
    candidate.kind == TransportCandidateKind::Relay
        || candidate.mode == TransportMode::Relay
        || candidate.relay.is_some()
}

fn kind_rank(kind: TransportCandidateKind) -> u8 {
    match kind {
        TransportCandidateKind::Host => 3,
        TransportCandidateKind::ServerReflexive => 2,
        TransportCandidateKind::Relay => 1,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ozma_protocol::{TransportCandidate, TransportMode};
    use ozma_transport::offer::{SessionOfferBuilder, TransportDescriptorBuilder};

    fn candidate(
        kind: TransportCandidateKind,
        mode: TransportMode,
        endpoint: &str,
        priority: u32,
        expires_at: u64,
    ) -> TransportCandidate {
        TransportCandidate {
            kind,
            mode,
            endpoint: endpoint.to_owned(),
            priority,
            expires_at,
            certificate_fingerprint: None,
            relay: None,
        }
    }

    fn offer(candidates: Vec<TransportCandidate>) -> SessionOffer {
        let descriptor = TransportDescriptorBuilder::quic("192.0.2.10:4433")
            .candidates(candidates)
            .build();
        SessionOfferBuilder::new("session-candidates")
            .token("token")
            .expires_at(1_700_000_000_000)
            .transport(descriptor)
            .build()
            .unwrap()
    }

    #[test]
    fn direct_candidates_sort_before_relay_candidates() {
        let offer = offer(vec![
            candidate(
                TransportCandidateKind::Relay,
                TransportMode::Relay,
                "198.51.100.20:49152",
                1000,
                0,
            ),
            candidate(
                TransportCandidateKind::ServerReflexive,
                TransportMode::Quic,
                "198.51.100.10:4433",
                10,
                0,
            ),
            candidate(
                TransportCandidateKind::Host,
                TransportMode::Quic,
                "192.0.2.10:4433",
                1000,
                0,
            ),
        ]);
        let ordered = session_candidates(&offer, 0);
        let endpoints: Vec<_> = ordered
            .iter()
            .map(|candidate| candidate.endpoint.as_str())
            .collect();
        assert_eq!(
            endpoints,
            vec![
                "192.0.2.10:4433",
                "198.51.100.10:4433",
                "198.51.100.20:49152"
            ]
        );
    }

    #[test]
    fn expired_and_duplicate_candidates_are_removed() {
        let now = 1_700_000_000_000u64;
        let offer = offer(vec![
            candidate(
                TransportCandidateKind::Host,
                TransportMode::Quic,
                "192.0.2.10:4433",
                100,
                now - 1,
            ),
            candidate(
                TransportCandidateKind::Host,
                TransportMode::Quic,
                "192.0.2.11:4433",
                100,
                0,
            ),
            candidate(
                TransportCandidateKind::Host,
                TransportMode::Quic,
                "192.0.2.11:4433",
                100,
                0,
            ),
        ]);
        let ordered = session_candidates(&offer, now);
        assert_eq!(ordered.len(), 1);
        assert_eq!(ordered[0].endpoint, "192.0.2.11:4433");
        assert!(has_candidates(&offer));
    }

    #[test]
    fn ipv6_candidates_keep_their_bracketed_endpoint() {
        let offer = offer(vec![candidate(
            TransportCandidateKind::Host,
            TransportMode::Quic,
            "[2001:db8::10]:4433",
            100,
            0,
        )]);
        let ordered = session_candidates(&offer, 0);
        assert_eq!(ordered[0].endpoint, "[2001:db8::10]:4433");
    }

    #[test]
    fn legacy_offers_have_no_candidates() {
        let descriptor = TransportDescriptorBuilder::quic("192.0.2.10:4433").build();
        let offer = SessionOfferBuilder::new("session-legacy")
            .token("token")
            .expires_at(1_700_000_000_000)
            .transport(descriptor)
            .build()
            .unwrap();
        assert!(!has_candidates(&offer));
        assert!(session_candidates(&offer, 0).is_empty());
    }
}
