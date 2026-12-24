// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Protocol faults and fixture errors. No I/O or network behaviour lives here.

use serde::{Deserialize, Serialize};
use std::fmt;

/// Capability-wire fault names used by the ABI 1.6 draft rules.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Fault {
    InvalidRequest,
    Unsupported,
    Denied,
    NotFound,
    Conflict,
}

impl Fault {
    pub const fn as_str(self) -> &'static str {
        match self {
            Fault::InvalidRequest => "invalid_request",
            Fault::Unsupported => "unsupported",
            Fault::Denied => "denied",
            Fault::NotFound => "not_found",
            Fault::Conflict => "conflict",
        }
    }
}

/// A typed protocol fault for a frame/context rejected before a handler runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProtocolError {
    pub fault: Fault,
    pub message: String,
}

impl ProtocolError {
    pub fn new(fault: Fault, message: impl Into<String>) -> Self {
        Self {
            fault,
            message: message.into(),
        }
    }

    pub fn invalid_request(message: impl Into<String>) -> Self {
        Self::new(Fault::InvalidRequest, message)
    }
}

impl fmt::Display for ProtocolError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.fault.as_str(), self.message)
    }
}

impl std::error::Error for ProtocolError {}

/// An error reading or validating a checked-in fixture or typed wire value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HarnessError(pub String);

impl HarnessError {
    pub fn new(message: impl Into<String>) -> Self {
        Self(message.into())
    }
}

impl fmt::Display for HarnessError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for HarnessError {}

impl From<serde_json::Error> for HarnessError {
    fn from(value: serde_json::Error) -> Self {
        Self(value.to_string())
    }
}
