//! Structured rejection errors shared by the Rust classifier and planner.

use serde::Serialize;
use std::fmt;

#[derive(Debug, Clone, Serialize)]
pub struct OwnershipError {
    pub code: String,
    pub message: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub nodes: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub details: Option<serde_json::Value>,
}

impl OwnershipError {
    pub fn new(code: &str, message: impl Into<String>) -> Self {
        Self {
            code: code.to_string(),
            message: message.into(),
            nodes: Vec::new(),
            details: None,
        }
    }

    pub fn with_nodes(mut self, nodes: impl IntoIterator<Item = String>) -> Self {
        self.nodes = nodes.into_iter().collect();
        self
    }

    pub fn with_details(mut self, details: serde_json::Value) -> Self {
        self.details = Some(details);
        self
    }
}

impl fmt::Display for OwnershipError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "[{}] {}", self.code, self.message)?;
        if !self.nodes.is_empty() {
            write!(formatter, " (nodes: {})", self.nodes.join(", "))?;
        }
        Ok(())
    }
}

impl std::error::Error for OwnershipError {}
