// SPDX-License-Identifier: AGPL-3.0-only
//! TURN/STUN server and credential configuration.
//!
//! URLs follow the RFC 7065/5928 forms used by browser `iceServers`:
//! `turn:host:port?transport=udp`, `turn:host:port?transport=tcp`,
//! `turns:host:port`, and `stun:host:port`.

use std::fmt;

use crate::error::{Result, TurnError};

/// Client-to-server transport used to reach a TURN server.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum TurnTransport {
    /// TURN over UDP (default).
    #[default]
    Udp,
    /// TURN over TCP with RFC 5766 stream framing.
    Tcp,
    /// TURN over TLS with RFC 5766 stream framing.
    Tls,
}

impl TurnTransport {
    /// Stable label for diagnostics and environment parsing.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Udp => "udp",
            Self::Tcp => "tcp",
            Self::Tls => "tls",
        }
    }

    /// Parse a transport name.
    pub fn parse(value: &str) -> Result<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "udp" => Ok(Self::Udp),
            "tcp" => Ok(Self::Tcp),
            "tls" | "turns" => Ok(Self::Tls),
            _ => Err(TurnError::Config(
                "unknown TURN transport; expected udp, tcp or tls".to_string(),
            )),
        }
    }

    /// True when the transport uses RFC 5766 stream framing.
    pub const fn is_stream(self) -> bool {
        matches!(self, Self::Tcp | Self::Tls)
    }
}

impl fmt::Display for TurnTransport {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

/// A TURN server endpoint.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TurnServer {
    /// Hostname or IP literal without brackets.
    pub host: String,
    /// Server port.
    pub port: u16,
    /// Transport parsed from the URL. The caller may override it when opening
    /// a specific allocation transport.
    pub transport: TurnTransport,
}

impl TurnServer {
    /// Parse `turn:`/`turns:` URLs. A missing port defaults to 3478/5349 and a
    /// missing transport defaults to UDP for `turn:` and TLS for `turns:`.
    pub fn parse(value: &str) -> Result<Self> {
        let parsed = ParsedUrl::parse(value, "turn")?;
        let transport = match parsed.query_transport {
            Some(transport) => transport,
            None if parsed.scheme == "turns" => TurnTransport::Tls,
            None => TurnTransport::Udp,
        };
        Ok(Self {
            host: parsed.host,
            port: parsed
                .port
                .unwrap_or(if parsed.scheme == "turns" { 5349 } else { 3478 }),
            transport,
        })
    }

    /// Canonical `host:port` for resolution and diagnostics.
    pub fn authority(&self) -> String {
        if self.host.contains(':') {
            format!("[{}]:{}", self.host, self.port)
        } else {
            format!("{}:{}", self.host, self.port)
        }
    }
}

/// A STUN server endpoint.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StunServer {
    /// Hostname or IP literal without brackets.
    pub host: String,
    /// Server port, defaulting to 3478.
    pub port: u16,
}

impl StunServer {
    /// Parse `stun:`/`stuns:` URLs.
    pub fn parse(value: &str) -> Result<Self> {
        let parsed = ParsedUrl::parse(value, "stun")?;
        Ok(Self {
            host: parsed.host,
            port: parsed.port.unwrap_or(3478),
        })
    }

    /// Canonical `host:port` for resolution and diagnostics.
    pub fn authority(&self) -> String {
        if self.host.contains(':') {
            format!("[{}]:{}", self.host, self.port)
        } else {
            format!("{}:{}", self.host, self.port)
        }
    }
}

/// Long-term TURN credentials.
///
/// The password is redacted from [`fmt::Debug`]. Callers must not serialize a
/// `TurnCredentials` value or include it in events.
#[derive(Clone, PartialEq, Eq)]
pub struct TurnCredentials {
    /// Username, normally scoped to one allocation or session.
    pub username: String,
    /// Short-lived credential.
    pub password: String,
}

impl TurnCredentials {
    /// Construct credentials.
    pub fn new(username: impl Into<String>, password: impl Into<String>) -> Self {
        Self {
            username: username.into(),
            password: password.into(),
        }
    }

    /// Validate that both fields are non-empty.
    pub fn validate(&self) -> Result<()> {
        if self.username.is_empty() {
            return Err(TurnError::Config("TURN username is empty".to_string()));
        }
        if self.password.is_empty() {
            return Err(TurnError::Config("TURN password is empty".to_string()));
        }
        Ok(())
    }
}

impl fmt::Debug for TurnCredentials {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("TurnCredentials")
            .field("username", &self.username)
            .field("password", &"<redacted>")
            .finish()
    }
}

struct ParsedUrl {
    scheme: String,
    host: String,
    port: Option<u16>,
    query_transport: Option<TurnTransport>,
}

impl ParsedUrl {
    fn parse(value: &str, expected_scheme: &str) -> Result<Self> {
        let value = value.trim();
        let (scheme, rest) = value.split_once(':').ok_or_else(|| {
            TurnError::Config(format!(
                "TURN URL is not a {expected_scheme}: URL (missing scheme)"
            ))
        })?;
        let scheme = scheme.to_ascii_lowercase();
        let accepted = if expected_scheme == "turn" {
            scheme == "turn" || scheme == "turns"
        } else {
            scheme == "stun" || scheme == "stuns"
        };
        if !accepted {
            // Do not echo the operator-supplied URL or its scheme: a pasted
            // URL can contain credentials or other sensitive authority data.
            return Err(TurnError::Config(format!(
                "TURN URL does not use the expected {expected_scheme}: scheme"
            )));
        }
        let rest = rest.strip_prefix("//").unwrap_or(rest);
        if rest.is_empty() {
            return Err(TurnError::Config("TURN URL has no host".to_string()));
        }
        let (authority, query) = match rest.split_once('?') {
            Some((authority, query)) => (authority, Some(query)),
            None => (rest, None),
        };
        if authority.contains('@') {
            return Err(TurnError::Config(
                "TURN URL must not embed credentials".to_string(),
            ));
        }
        if authority.is_empty() {
            return Err(TurnError::Config("TURN URL has no host".to_string()));
        }

        let (host, port) = split_authority(authority)?;
        let mut query_transport = None;
        if let Some(query) = query {
            for pair in query.split('&').filter(|pair| !pair.is_empty()) {
                let (key, raw) = pair.split_once('=').unwrap_or((pair, ""));
                if key.eq_ignore_ascii_case("transport") {
                    query_transport = Some(TurnTransport::parse(raw)?);
                }
            }
        }
        Ok(Self {
            scheme,
            host,
            port,
            query_transport,
        })
    }
}

fn split_authority(authority: &str) -> Result<(String, Option<u16>)> {
    let (host, port) = if let Some(after_bracket) = authority.strip_prefix('[') {
        let (host, tail) = after_bracket.split_once(']').ok_or_else(|| {
            TurnError::Config("TURN URL has an unterminated IPv6 address".to_string())
        })?;
        let port = match tail {
            "" => None,
            rest => Some(parse_port(rest.trim_start_matches(':'))?),
        };
        (host.to_string(), port)
    } else if let Some((host, port)) = authority.rsplit_once(':') {
        // A bare IPv6 address without brackets has more than one colon and no
        // unambiguous port; require brackets in that case.
        if host.contains(':') {
            return Err(TurnError::Config(
                "TURN URL must bracket an IPv6 address and port".to_string(),
            ));
        }
        (host.to_string(), Some(parse_port(port)?))
    } else {
        (authority.to_string(), None)
    };
    if host.is_empty() {
        return Err(TurnError::Config("TURN URL has no host".to_string()));
    }
    Ok((host, port))
}

fn parse_port(value: &str) -> Result<u16> {
    value
        .parse::<u16>()
        .map_err(|_| TurnError::Config("TURN URL has an invalid port".to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn turn_urls_parse_transport_and_defaults() {
        let server = TurnServer::parse("turn:relay.example:3478?transport=udp").unwrap();
        assert_eq!(server.host, "relay.example");
        assert_eq!(server.port, 3478);
        assert_eq!(server.transport, TurnTransport::Udp);

        let server = TurnServer::parse("turn://relay.example?transport=tcp").unwrap();
        assert_eq!(server.port, 3478);
        assert_eq!(server.transport, TurnTransport::Tcp);

        let server = TurnServer::parse("turns:relay.example").unwrap();
        assert_eq!(server.port, 5349);
        assert_eq!(server.transport, TurnTransport::Tls);

        let server = TurnServer::parse("turn:[2001:db8::1]:3478?transport=udp").unwrap();
        assert_eq!(server.host, "2001:db8::1");
        assert_eq!(server.port, 3478);
    }

    #[test]
    fn stun_urls_parse_and_default() {
        let server = StunServer::parse("stun:stun.example").unwrap();
        assert_eq!(server.host, "stun.example");
        assert_eq!(server.port, 3478);
        assert_eq!(server.authority(), "stun.example:3478");

        let server = StunServer::parse("stun:[2001:db8::2]:3479").unwrap();
        assert_eq!(server.authority(), "[2001:db8::2]:3479");
    }

    #[test]
    fn invalid_urls_are_rejected() {
        assert!(TurnServer::parse("https://relay.example").is_err());
        assert!(TurnServer::parse("turn:").is_err());
        assert!(TurnServer::parse("turn:relay.example:not-a-port").is_err());
        assert!(TurnServer::parse("turn:user:pass@relay.example").is_err());
        assert!(TurnServer::parse("turn:relay.example?transport=sctp").is_err());
        assert!(StunServer::parse("turn:relay.example").is_err());
    }

    #[test]
    fn parse_errors_redact_urls_and_credentials() {
        let cases = [
            "turn:alice:hunter2@relay.example:3478",
            "https://alice:hunter2@relay.example",
            "turn:relay.example:not-a-port",
            "turn:relay.example?transport=alice-hunter2",
            "alice:hunter2@relay.example",
        ];
        for value in cases {
            let error = TurnServer::parse(value)
                .expect_err("malformed URL must be rejected")
                .to_string();
            assert!(!error.contains(value), "raw URL leaked: {error}");
            for needle in ["alice", "hunter2", "relay.example"] {
                assert!(!error.contains(needle), "{needle:?} leaked: {error}");
            }
        }
    }

    #[test]
    fn credentials_redact_the_password() {
        let credentials = TurnCredentials::new("session-1", "super-secret");
        let debug = format!("{credentials:?}");
        assert!(debug.contains("session-1"));
        assert!(!debug.contains("super-secret"));
        assert!(debug.contains("<redacted>"));
    }

    #[test]
    fn empty_credentials_are_rejected() {
        assert!(TurnCredentials::new("", "pass").validate().is_err());
        assert!(TurnCredentials::new("user", "").validate().is_err());
        assert!(TurnCredentials::new("user", "pass").validate().is_ok());
    }
}
