// SPDX-License-Identifier: AGPL-3.0-only
//! Wire protocol version negotiation (`state.negotiate_protocol`).

/// Protocol major this controller speaks. Nodes advertise the pair through
/// mDNS (`proto_major`/`proto_minor`) and direct registration (`protocol`);
/// the legacy integer `proto` carries the major.
pub const PROTOCOL_MAJOR: i64 = 1;
/// Highest protocol minor this controller implements.
pub const PROTOCOL_MINOR: i64 = 0;

/// The negotiated `(major, minor)`, or `None` for another major.
///
/// Minor gaps are additive: an older minor is accepted unchanged and a newer
/// minor is capped at [`PROTOCOL_MINOR`].
pub fn negotiate_protocol(major: i64, minor: i64) -> Option<(i64, i64)> {
    if major != PROTOCOL_MAJOR {
        return None;
    }
    Some((PROTOCOL_MAJOR, minor.min(PROTOCOL_MINOR)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn same_major_is_accepted_and_newer_minor_is_capped() {
        assert_eq!(negotiate_protocol(1, 0), Some((1, 0)));
        assert_eq!(negotiate_protocol(1, 7), Some((1, 0)));
        assert_eq!(negotiate_protocol(1, -1), Some((1, -1)));
    }

    #[test]
    fn other_major_is_refused() {
        assert_eq!(negotiate_protocol(2, 0), None);
        assert_eq!(negotiate_protocol(0, 9), None);
    }
}
