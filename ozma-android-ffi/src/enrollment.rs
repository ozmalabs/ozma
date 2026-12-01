// SPDX-License-Identifier: AGPL-3.0-only
//! Enrollment URI parser and validator for Ozma Android onboarding.
//!
//! Parses `ozma-enroll://v1/<token>/<controller_fingerprint>/<endpoint>` URIs
//! scanned from the controller's QR code or entered manually.

use std::net::{Ipv4Addr, Ipv6Addr};

use serde::{Deserialize, Serialize};
use thiserror::Error;

/// URI scheme expected for Ozma mobile enrollment.
pub const ENROLLMENT_SCHEME: &str = "ozma-enroll://";
/// Supported enrollment URI protocol version.
pub const ENROLLMENT_VERSION: &str = "v1";
/// Minimum accepted enrollment token length in characters.
const MIN_TOKEN_LEN: usize = 8;
/// Maximum accepted enrollment token length in characters.
const MAX_TOKEN_LEN: usize = 512;

/// Validation errors returned when parsing an enrollment URI.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum EnrollmentError {
    #[error("enrollment URI must not be empty")]
    EmptyUri,
    #[error("enrollment URI contains control characters or whitespace")]
    ControlOrWhitespace,
    #[error("enrollment URI must start with `{ENROLLMENT_SCHEME}`")]
    InvalidScheme,
    #[error("enrollment URI must have format `ozma-enroll://v1/<token>/<controller_fingerprint>/<endpoint>`")]
    MissingFields,
    #[error("unsupported enrollment URI version `{0}`; expected `{ENROLLMENT_VERSION}`")]
    UnsupportedVersion(String),
    #[error("invalid enrollment token: {0}")]
    InvalidToken(&'static str),
    #[error(
        "invalid controller fingerprint: expected 64 hex characters (optional `sha256:` prefix)"
    )]
    InvalidFingerprint,
    #[error("invalid controller endpoint: {0}")]
    InvalidEndpoint(&'static str),
}

/// Parsed and validated `ozma-enroll://v1/...` URI.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EnrollmentUri {
    pub version: String,
    pub token: String,
    pub controller_fingerprint: String,
    pub endpoint: String,
    pub host: String,
    pub port: u16,
}

impl EnrollmentUri {
    /// Parses and validates an `ozma-enroll://v1/<token>/<controller_fingerprint>/<endpoint>` string.
    pub fn parse(raw: &str) -> Result<Self, EnrollmentError> {
        if raw.is_empty() {
            return Err(EnrollmentError::EmptyUri);
        }
        if raw.chars().any(|c| c.is_control() || c.is_whitespace()) {
            return Err(EnrollmentError::ControlOrWhitespace);
        }

        let rest = raw
            .strip_prefix(ENROLLMENT_SCHEME)
            .ok_or(EnrollmentError::InvalidScheme)?;

        let mut parts = rest.split('/');
        let version = parts.next().ok_or(EnrollmentError::MissingFields)?;
        let token = parts.next().ok_or(EnrollmentError::MissingFields)?;
        let fingerprint_raw = parts.next().ok_or(EnrollmentError::MissingFields)?;
        let endpoint_raw = parts.next().ok_or(EnrollmentError::MissingFields)?;

        if parts.next().is_some() {
            return Err(EnrollmentError::MissingFields);
        }

        if version != ENROLLMENT_VERSION {
            return Err(EnrollmentError::UnsupportedVersion(version.to_string()));
        }

        validate_token(token)?;
        let controller_fingerprint = normalize_fingerprint(fingerprint_raw)?;
        let (host, port) = parse_endpoint(endpoint_raw)?;
        let endpoint = if host.contains(':') {
            format!("[{host}]:{port}")
        } else {
            format!("{host}:{port}")
        };

        Ok(Self {
            version: version.to_string(),
            token: token.to_string(),
            controller_fingerprint,
            endpoint,
            host,
            port,
        })
    }
}

fn validate_token(token: &str) -> Result<(), EnrollmentError> {
    if token.is_empty() {
        return Err(EnrollmentError::InvalidToken("token must not be empty"));
    }
    if token.len() < MIN_TOKEN_LEN {
        return Err(EnrollmentError::InvalidToken("token is too short"));
    }
    if token.len() > MAX_TOKEN_LEN {
        return Err(EnrollmentError::InvalidToken("token is too long"));
    }
    if !token
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '~' | '='))
    {
        return Err(EnrollmentError::InvalidToken(
            "token contains disallowed characters",
        ));
    }
    Ok(())
}

fn normalize_fingerprint(raw: &str) -> Result<String, EnrollmentError> {
    let hex_part = raw
        .strip_prefix("sha256:")
        .or_else(|| raw.strip_prefix("SHA256:"))
        .unwrap_or(raw);

    if hex_part.len() != 64 || !hex_part.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err(EnrollmentError::InvalidFingerprint);
    }

    Ok(hex_part.to_ascii_lowercase())
}

fn parse_endpoint(raw: &str) -> Result<(String, u16), EnrollmentError> {
    if raw.is_empty() {
        return Err(EnrollmentError::InvalidEndpoint(
            "endpoint must not be empty",
        ));
    }
    if raw.contains('?') || raw.contains('#') || raw.contains('@') || raw.contains('\\') {
        return Err(EnrollmentError::InvalidEndpoint(
            "endpoint contains disallowed URI delimiters",
        ));
    }

    let (host, port_str) = if let Some(after_bracket) = raw.strip_prefix('[') {
        let Some((ipv6_str, port_part)) = after_bracket.split_once("]:") else {
            return Err(EnrollmentError::InvalidEndpoint(
                "bracketed IPv6 endpoint must have `]:<port>`",
            ));
        };
        if ipv6_str.parse::<Ipv6Addr>().is_err() {
            return Err(EnrollmentError::InvalidEndpoint("invalid IPv6 address"));
        }
        (ipv6_str, port_part)
    } else {
        let Some((host_str, port_str)) = raw.rsplit_once(':') else {
            return Err(EnrollmentError::InvalidEndpoint(
                "endpoint must include `:<port>`",
            ));
        };
        if host_str.contains(':') {
            return Err(EnrollmentError::InvalidEndpoint(
                "IPv6 host must be enclosed in `[...]`",
            ));
        }
        validate_host(host_str)?;
        (host_str, port_str)
    };

    let port: u16 = port_str
        .parse()
        .map_err(|_| EnrollmentError::InvalidEndpoint("invalid port number"))?;
    if port == 0 {
        return Err(EnrollmentError::InvalidEndpoint("port must be 1..=65535"));
    }

    Ok((host.to_string(), port))
}

fn validate_host(host: &str) -> Result<(), EnrollmentError> {
    if host.is_empty() || host.len() > 253 {
        return Err(EnrollmentError::InvalidEndpoint("invalid host length"));
    }
    if host.parse::<Ipv4Addr>().is_ok() {
        return Ok(());
    }
    for label in host.split('.') {
        if label.is_empty() || label.len() > 63 {
            return Err(EnrollmentError::InvalidEndpoint("invalid hostname label"));
        }
        if label.starts_with('-') || label.ends_with('-') {
            return Err(EnrollmentError::InvalidEndpoint(
                "hostname label cannot start or end with `-`",
            ));
        }
        if !label.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') {
            return Err(EnrollmentError::InvalidEndpoint(
                "hostname contains invalid characters",
            ));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const VALID_FP: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

    #[test]
    fn parses_valid_hostname_uri() {
        let uri =
            format!("ozma-enroll://v1/AbCdEfGhIjKlMnOpQrStUv/{VALID_FP}/ctrl.ozma.internal:8443");
        let parsed = EnrollmentUri::parse(&uri).expect("valid enrollment URI");
        assert_eq!(parsed.version, "v1");
        assert_eq!(parsed.token, "AbCdEfGhIjKlMnOpQrStUv");
        assert_eq!(parsed.controller_fingerprint, VALID_FP);
        assert_eq!(parsed.host, "ctrl.ozma.internal");
        assert_eq!(parsed.port, 8443);
        assert_eq!(parsed.endpoint, "ctrl.ozma.internal:8443");
    }

    #[test]
    fn parses_valid_ipv6_and_sha256_prefix() {
        let upper_fp = VALID_FP.to_ascii_uppercase();
        let uri = format!("ozma-enroll://v1/tok_1234567890/sha256:{upper_fp}/[::1]:9443");
        let parsed = EnrollmentUri::parse(&uri).expect("valid IPv6 enrollment URI");
        assert_eq!(parsed.controller_fingerprint, VALID_FP);
        assert_eq!(parsed.host, "::1");
        assert_eq!(parsed.port, 9443);
        assert_eq!(parsed.endpoint, "[::1]:9443");
    }

    #[test]
    fn rejects_malformed_uris() {
        assert_eq!(EnrollmentUri::parse(""), Err(EnrollmentError::EmptyUri));
        assert_eq!(
            EnrollmentUri::parse("https://example.com"),
            Err(EnrollmentError::InvalidScheme)
        );
        assert_eq!(
            EnrollmentUri::parse("ozma-enroll://v1/onlytoken"),
            Err(EnrollmentError::MissingFields)
        );
        assert_eq!(
            EnrollmentUri::parse(&format!("ozma-enroll://v2/tok_12345678/{VALID_FP}/h:8443")),
            Err(EnrollmentError::UnsupportedVersion("v2".to_string()))
        );
        assert_eq!(
            EnrollmentUri::parse(&format!("ozma-enroll://v1/tok\n12345/{VALID_FP}/h:8443")),
            Err(EnrollmentError::ControlOrWhitespace)
        );
        assert_eq!(
            EnrollmentUri::parse("ozma-enroll://v1/tok_12345678/nothex/h:8443"),
            Err(EnrollmentError::InvalidFingerprint)
        );
        assert_eq!(
            EnrollmentUri::parse(&format!("ozma-enroll://v1/tok_12345678/{VALID_FP}/h:0")),
            Err(EnrollmentError::InvalidEndpoint("port must be 1..=65535"))
        );
        assert_eq!(
            EnrollmentUri::parse(&format!(
                "ozma-enroll://v1/tok_12345678/{VALID_FP}/bad..host:8443"
            )),
            Err(EnrollmentError::InvalidEndpoint("invalid hostname label"))
        );
        assert_eq!(
            EnrollmentUri::parse(&format!(
                "ozma-enroll://v1/tok_12345678/{VALID_FP}/host:8443/extra"
            )),
            Err(EnrollmentError::MissingFields)
        );
    }
}
