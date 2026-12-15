// SPDX-License-Identifier: AGPL-3.0-only
//! Name grammar of the capability contract (draft 1, revision 2 / A4.2).
//!
//! Every syntactic rule for identifiers lives here, so a later grammar
//! change replaces this module without touching the host.

fn bytes_all(s: &str, ok: impl Fn(u8) -> bool) -> bool {
    s.bytes().all(ok)
}

fn lower_digit(b: u8) -> bool {
    b.is_ascii_lowercase() || b.is_ascii_digit()
}

/// Capability, route and resource IDs: `^[a-z0-9][a-z0-9._-]{0,63}$`.
pub fn valid_id(s: &str) -> bool {
    let b = s.as_bytes();
    !b.is_empty()
        && b.len() <= 64
        && lower_digit(b[0])
        && bytes_all(s, |c| lower_digit(c) || matches!(c, b'.' | b'_' | b'-'))
}

fn name_segment(seg: &str) -> bool {
    let b = seg.as_bytes();
    !b.is_empty()
        && lower_digit(b[0])
        && bytes_all(seg, |c| lower_digit(c) || c == b'_' || c == b'-')
}

/// A4.2 name: dot-separated segments `[a-z0-9][a-z0-9_-]*`, at most 128
/// characters, with at least `min_segments` segments.
fn valid_name(s: &str, min_segments: usize) -> bool {
    s.len() <= 128 && s.split('.').count() >= min_segments && s.split('.').all(name_segment)
}

/// Contract name: two or more segments.
pub fn valid_contract_name(s: &str) -> bool {
    valid_name(s, 2)
}

/// Concrete topic name: two or more segments, no wildcard.
pub fn valid_topic_name(s: &str) -> bool {
    valid_name(s, 2)
}

/// Subscription: a topic name, optionally followed by `.*`.
pub fn valid_subscription(s: &str) -> bool {
    s.len() <= 128
        && match s.strip_suffix(".*") {
            Some(base) => valid_name(base, 2),
            None => valid_name(s, 2),
        }
}

/// Semantic version as the manifest schema's pattern, at most 64 bytes.
pub fn valid_semver(s: &str) -> bool {
    fn num(p: &str) -> bool {
        !p.is_empty() && bytes_all(p, |c| c.is_ascii_digit()) && (p == "0" || !p.starts_with('0'))
    }
    fn ident(p: &str) -> bool {
        !p.is_empty() && bytes_all(p, |c| c.is_ascii_alphanumeric() || c == b'.' || c == b'-')
    }
    if s.len() > 64 {
        return false;
    }
    let (rest, build) = match s.split_once('+') {
        Some((r, b)) => (r, Some(b)),
        None => (s, None),
    };
    if build.is_some_and(|b| !ident(b)) {
        return false;
    }
    let (core, pre) = match rest.split_once('-') {
        Some((c, p)) => (c, Some(p)),
        None => (rest, None),
    };
    if pre.is_some_and(|p| !ident(p)) {
        return false;
    }
    let nums: Vec<&str> = core.split('.').collect();
    nums.len() == 3 && nums.iter().all(|n| num(n))
}

/// Request IDs: 1 to 128 bytes of `[A-Za-z0-9._-]`.
pub fn valid_request_id(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 128
        && bytes_all(s, |c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'_' | b'-'))
}

/// Launch handles: `^[A-Za-z0-9._-]{16,256}$`.
pub fn valid_launch_handle(s: &str) -> bool {
    (16..=256).contains(&s.len())
        && bytes_all(s, |c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'_' | b'-'))
}

/// RPC method names: one or more dotted segments, at most 128 characters.
pub fn valid_method(s: &str) -> bool {
    valid_name(s, 1)
}

/// Signature algorithm IDs: `^[a-z0-9][a-z0-9.-]*(\+[a-z0-9][a-z0-9.-]*)*$`, ≤ 64.
pub fn valid_algorithm_id(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 64
        && s.split('+').all(|p| {
            let b = p.as_bytes();
            !b.is_empty()
                && lower_digit(b[0])
                && bytes_all(p, |c| lower_digit(c) || c == b'.' || c == b'-')
        })
}

/// Key IDs: 1 to 128 bytes of `[A-Za-z0-9._-]`.
pub fn valid_key_id(s: &str) -> bool {
    valid_request_id(s)
}

/// Lowercase HTTP header names (RFC 9110 token, lowercase), 1 to 256 bytes.
pub fn valid_header_name(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 256
        && bytes_all(s, |c| {
            c.is_ascii_lowercase() || c.is_ascii_digit() || b"!#$%&'*+.^_`|~-".contains(&c)
        })
}

fn param_name(name: &str) -> bool {
    let b = name.as_bytes();
    !b.is_empty()
        && (b[0].is_ascii_lowercase() || b[0] == b'_')
        && bytes_all(name, |c| lower_digit(c) || c == b'_')
}

/// Route path template syntax (A4.2): `/`-separated segments, each static
/// `[A-Za-z0-9._~-]+` or `{name}`, and optionally a final `{name:path}`.
/// No trailing slash. At most 512 bytes.
pub fn valid_path_template(s: &str) -> bool {
    if s.len() > 512 || !s.starts_with('/') {
        return false;
    }
    // ABI 1.1: the root template `/` and a trailing slash (also after a
    // tail); no empty segment anywhere else.
    if s == "/" {
        return true;
    }
    let body = s.strip_suffix('/').unwrap_or(s);
    if body.len() <= 1 {
        return false;
    }
    let segments: Vec<&str> = body[1..].split('/').collect();
    let last = segments.len() - 1;
    segments.iter().enumerate().all(|(i, seg)| {
        if let Some(inner) = seg.strip_prefix('{').and_then(|r| r.strip_suffix('}')) {
            match inner.strip_suffix(":path") {
                Some(name) => i == last && param_name(name),
                None => param_name(inner),
            }
        } else {
            !seg.is_empty()
                && bytes_all(seg, |c| c.is_ascii_alphanumeric() || b"._~-".contains(&c))
        }
    })
}

/// A Host claim: a lowercase DNS name of at least two labels, or `*.`
/// followed by one.
pub fn valid_host_pattern(s: &str) -> bool {
    let name = s.strip_prefix("*.").unwrap_or(s);
    if s.is_empty() || s.len() > 253 {
        return false;
    }
    let labels: Vec<&str> = name.split('.').collect();
    labels.len() >= 2
        && labels.iter().all(|l| {
            let b = l.as_bytes();
            !b.is_empty()
                && b.iter().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == b'-')
                && b[0] != b'-'
                && b[b.len() - 1] != b'-'
        })
}

/// Egress host: lowercase DNS name or IPv4 address, or a bracketed IPv6
/// address, at most 253 characters.
pub fn valid_egress_host(s: &str) -> bool {
    if s.is_empty() || s.len() > 253 {
        return false;
    }
    if let Some(inner) = s.strip_prefix('[').and_then(|r| r.strip_suffix(']')) {
        return !inner.is_empty()
            && bytes_all(inner, |c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c) || c == b':' || c == b'.');
    }
    s.split('.').all(|label| {
        let b = label.as_bytes();
        !b.is_empty()
            && lower_digit(b[0])
            && lower_digit(b[b.len() - 1])
            && bytes_all(label, |c| lower_digit(c) || c == b'-')
    })
}

/// Raw request path as forwarded: `^/([unreserved/sub-delims:@/]|%HH)*$`,
/// 1 to 2048 bytes. Still percent-encoded, never decoded or normalised.
pub fn valid_raw_path(s: &str) -> bool {
    if s.is_empty() || s.len() > 2048 || !s.starts_with('/') {
        return false;
    }
    let b = s.as_bytes();
    let mut i = 1;
    while i < b.len() {
        let c = b[i];
        if c == b'%' {
            if !(b.get(i + 1).is_some_and(u8::is_ascii_hexdigit)
                && b.get(i + 2).is_some_and(u8::is_ascii_hexdigit))
            {
                return false;
            }
            i += 3;
            continue;
        }
        if !(c.is_ascii_alphanumeric() || b"._~!$&'()*+,;=:@/-".contains(&c)) {
            return false;
        }
        i += 1;
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn grammar() {
        assert!(valid_id("example.terminal"));
        assert!(!valid_id("Audio"));
        assert!(valid_contract_name("org.ozma.controller.audio"));
        assert!(valid_topic_name("org.ozma.controller.core.node.token_changed"));
        assert!(!valid_contract_name("org"));
        assert!(!valid_contract_name("org..x"));
        assert!(valid_subscription("org.ozma.controller.media.*"));
        assert!(!valid_subscription("org.*"));
        assert!(!valid_subscription("org.ozma.*.x"));
        assert!(!valid_subscription("org.ozma.controller.media*"));
        assert!(valid_semver("1.4.0"));
        assert!(valid_semver("1.0.0-rc.1+b2"));
        assert!(!valid_semver("01.0.0"));
        assert!(valid_path_template("/api/v1/media/items/{item}"));
        assert!(valid_path_template("/api/v1/media/files/{file_path:path}"));
        assert!(!valid_path_template("/api/v1/audio/{rest:path}/x"));
        assert!(!valid_path_template("/api/v1/audio/{n:int}"));
        // ABI 1.1: root and trailing slash; no other empty segment.
        assert!(valid_path_template("/api/v1/audio/"));
        assert!(valid_path_template("/"));
        assert!(valid_path_template("/p/{rest:path}/"));
        assert!(!valid_path_template("/api//audio"));
        assert!(!valid_path_template("/api/audio//"));
        assert!(!valid_path_template("//"));
        assert!(!valid_path_template("/api/*"));
        assert!(valid_egress_host("[fd00::1]"));
        assert!(valid_egress_host("metadata.example.org"));
        assert!(valid_raw_path("/api/v1/audio/volume%2Fmain"));
        assert!(!valid_raw_path("/api/v1/audio/volume%2"));
        assert!(!valid_raw_path("/api/v1/audio/volume main"));
        assert!(valid_method("set_volume"));
        assert!(valid_method("focus.activate"));
        assert!(!valid_method("nodes..list"));
        assert!(!valid_method("Secret-Handle"));
        assert!(valid_algorithm_id("ml-dsa-65+ed25519"));
        assert!(!valid_algorithm_id("ML-DSA 65"));
    }
}
