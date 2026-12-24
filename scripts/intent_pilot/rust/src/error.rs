use std::fmt;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PilotError(pub String);

impl fmt::Display for PilotError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for PilotError {}

pub fn err(message: impl Into<String>) -> PilotError {
    PilotError(message.into())
}

pub type Result<T> = std::result::Result<T, PilotError>;
