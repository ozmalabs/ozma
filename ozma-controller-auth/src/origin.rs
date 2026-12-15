// SPDX-License-Identifier: AGPL-3.0-only
//! Externally advertised controller API origins (`controller/api_origin.py`).
//!
//! `OZMA_API_PUBLIC_ORIGIN` and the mDNS `api_origin` property must be an
//! HTTPS origin: scheme `https`, a host, an optional valid port, and no
//! credentials, path (other than `/`), query or fragment. The value is
//! returned trimmed and without a trailing `/`. Without an advertised origin
//! a discovered controller keeps the legacy `http://host:port` endpoint.
//!
//! The split follows `urllib.parse.urlsplit` for the inputs that matter; it
//! refuses control characters inside the value, which `urlsplit` would
//! silently drop.

use std::collections::BTreeMap;

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum OriginError {
    #[error("OZMA_API_PUBLIC_ORIGIN must be a valid HTTPS origin")]
    Malformed,
    #[error("OZMA_API_PUBLIC_ORIGIN must be an HTTPS origin without credentials, path, query, or fragment")]
    NotAnOrigin,
}

struct Split<'a> {
    scheme: &'a str,
    netloc: &'a str,
    path: &'a str,
    has_query: bool,
    has_fragment: bool,
}

fn urlsplit(s: &str) -> Split<'_> {
    let (scheme, rest) = match s.find(':') {
        Some(i)
            if i > 0
                && s[..i].starts_with(|c: char| c.is_ascii_alphabetic())
                && s[..i].chars().all(|c| c.is_ascii_alphanumeric() || "+-.".contains(c)) =>
        {
            (&s[..i], &s[i + 1..])
        }
        _ => ("", s),
    };
    let (netloc, rest) = match rest.strip_prefix("//") {
        Some(r) => {
            let end = r.find(['/', '?', '#']).unwrap_or(r.len());
            (&r[..end], &r[end..])
        }
        None => ("", rest),
    };
    let (rest, fragment) = match rest.split_once('#') {
        Some((a, f)) => (a, !f.is_empty()),
        None => (rest, false),
    };
    let (path, query) = match rest.split_once('?') {
        Some((p, q)) => (p, !q.is_empty()),
        None => (rest, false),
    };
    Split {
        scheme,
        netloc,
        path,
        has_query: query,
        has_fragment: fragment,
    }
}

/// `parse_https_origin`.
pub fn parse_https_origin(value: &str) -> Result<String, OriginError> {
    let text = value.trim_matches(|c: char| c.is_whitespace());
    if text.chars().any(|c| c.is_control()) {
        return Err(OriginError::Malformed);
    }
    let sp = urlsplit(text);
    let (userinfo, hostport) = match sp.netloc.rsplit_once('@') {
        Some((u, h)) => (Some(u), h),
        None => (None, sp.netloc),
    };
    let (host, port) = if let Some(rest) = hostport.strip_prefix('[') {
        let (h, after) = rest.split_once(']').ok_or(OriginError::Malformed)?;
        let port = match after {
            "" => None,
            p => Some(p.strip_prefix(':').ok_or(OriginError::Malformed)?),
        };
        (h, port)
    } else {
        if hostport.contains('[') || hostport.contains(']') {
            return Err(OriginError::Malformed);
        }
        match hostport.rsplit_once(':') {
            Some((h, p)) => (h, Some(p)),
            None => (hostport, None),
        }
    };
    if let Some(p) = port.filter(|p| !p.is_empty()) {
        if !p.bytes().all(|b| b.is_ascii_digit()) || p.parse::<u32>().map_or(true, |n| n > 65535) {
            return Err(OriginError::Malformed);
        }
    }
    if !sp.scheme.eq_ignore_ascii_case("https")
        || host.is_empty()
        || userinfo.is_some()
        || !(sp.path.is_empty() || sp.path == "/")
        || sp.has_query
        || sp.has_fragment
    {
        return Err(OriginError::NotAnOrigin);
    }
    Ok(text.trim_end_matches('/').to_string())
}

/// `discovered_controller_origin`: an advertised TLS origin, or the legacy
/// mDNS HTTP endpoint.
pub fn discovered_controller_origin(properties: &BTreeMap<String, String>, host: &str, port: u16) -> Result<String, OriginError> {
    match properties.get("api_origin").map(|s| s.trim()).filter(|s| !s.is_empty()) {
        Some(advertised) => parse_https_origin(advertised),
        None => Ok(format!("http://{host}:{port}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_https_origins() {
        for (input, want) in [
            ("https://ctrl.example", "https://ctrl.example"),
            ("  https://ctrl.example/ ", "https://ctrl.example"),
            ("HTTPS://Ctrl.Example:8443", "HTTPS://Ctrl.Example:8443"),
            ("https://[fd00::1]:7443", "https://[fd00::1]:7443"),
            ("https://ctrl.example?", "https://ctrl.example?"),
        ] {
            assert_eq!(parse_https_origin(input).as_deref(), Ok(want), "{input}");
        }
    }

    #[test]
    fn refuses_everything_else() {
        for bad in [
            "http://ctrl.example",
            "https://",
            "https://user:pw@ctrl.example",
            "https://u@ctrl.example",
            "https://ctrl.example/api",
            "https://ctrl.example//",
            "https://ctrl.example?x=1",
            "https://ctrl.example#f",
            "ctrl.example",
        ] {
            assert_eq!(parse_https_origin(bad), Err(OriginError::NotAnOrigin), "{bad}");
        }
        for bad in ["https://ctrl.example:99999", "https://ctrl.example:x", "https://[fd00::1", "https://a\tb.example"] {
            assert_eq!(parse_https_origin(bad), Err(OriginError::Malformed), "{bad}");
        }
    }

    #[test]
    fn discovered() {
        let mut props = BTreeMap::new();
        assert_eq!(discovered_controller_origin(&props, "10.0.0.2", 7380).unwrap(), "http://10.0.0.2:7380");
        props.insert("api_origin".into(), "https://c.example/".into());
        assert_eq!(discovered_controller_origin(&props, "10.0.0.2", 7380).unwrap(), "https://c.example");
        props.insert("api_origin".into(), "http://c.example".into());
        assert!(discovered_controller_origin(&props, "h", 1).is_err());
    }
}
