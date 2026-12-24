use std::fmt;

/// Typed host error with a stable code (matches ../channel/src/shared/errors.mjs codes).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CoreError {
    pub code: &'static str,
    pub message: String,
}

impl CoreError {
    pub fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }
}

impl fmt::Display for CoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.code, self.message)
    }
}

impl std::error::Error for CoreError {}

pub type CoreResult<T> = Result<T, CoreError>;

pub const INVALID_ARGUMENT: &str = "INVALID_ARGUMENT";
pub const INVALID_CHANNEL: &str = "INVALID_CHANNEL";
pub const UNKNOWN_CHANNEL: &str = "UNKNOWN_CHANNEL";
pub const INVALID_MESSAGE: &str = "INVALID_MESSAGE";
pub const CORRUPT_MANIFEST: &str = "CORRUPT_MANIFEST";
pub const CORRUPT_TRANSCRIPT: &str = "CORRUPT_TRANSCRIPT";
pub const CORRUPT_INDEX: &str = "CORRUPT_INDEX";
pub const CORRUPT_RECORD: &str = "CORRUPT_RECORD";
pub const RANGE_SCROLL: &str = "RANGE_SCROLL";
pub const NOT_READY: &str = "NOT_READY";
pub const STATE: &str = "STATE";
pub const IO: &str = "IO";
