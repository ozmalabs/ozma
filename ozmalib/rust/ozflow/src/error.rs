use thiserror::Error;

/// Errors produced by the `ozflow` workflow engine.
#[derive(Debug, Error)]
pub enum OzflowError {
    #[error("validation error: {0}")]
    Validation(String),

    #[error("workflow graph contains a cycle: {0}")]
    CycleDetected(String),

    #[error("workflow must contain exactly 1 trigger node, found {found}")]
    TriggerCount { found: usize },

    #[error("unknown node type: {0}")]
    UnknownNodeType(String),

    #[error("parameter schema mismatch on node '{node_id}': {message}")]
    SchemaMismatch { node_id: String, message: String },

    #[error("interpolation error: {0}")]
    Interpolation(String),

    #[error("peer.unavailable: peer '{peer}' is not available ({reason})")]
    PeerUnavailable { peer: String, reason: String },

    #[error("peer.version_mismatch: peer '{peer}' contract mismatch (expected {expected}, found {found})")]
    PeerVersionMismatch {
        peer: String,
        expected: String,
        found: String,
    },

    #[error("ssrf.blocked: {0}")]
    SsrfBlocked(String),

    #[error("execution timed out after {max_secs}s")]
    ExecutionTimeout { max_secs: u64 },

    #[error("execution exceeded max node limit ({max_nodes})")]
    MaxNodesExceeded { max_nodes: usize },

    #[error("execution cancelled")]
    Cancelled,

    #[error("execution queue full for workflow '{workflow_id}'")]
    QueueFull { workflow_id: String },

    #[error("node '{node_id}' execution failed: {message}")]
    NodeExecution { node_id: String, message: String },

    #[error("host error: {0}")]
    Host(String),
}

impl OzflowError {
    /// Stable machine-readable error code.
    pub fn code(&self) -> &'static str {
        match self {
            Self::Validation(_) => "validation.error",
            Self::CycleDetected(_) => "validation.cycle",
            Self::TriggerCount { .. } => "validation.trigger_count",
            Self::UnknownNodeType(_) => "validation.unknown_node_type",
            Self::SchemaMismatch { .. } => "validation.schema",
            Self::Interpolation(_) => "interpolation.error",
            Self::PeerUnavailable { .. } => "peer.unavailable",
            Self::PeerVersionMismatch { .. } => "peer.version_mismatch",
            Self::SsrfBlocked(_) => "ssrf.blocked",
            Self::ExecutionTimeout { .. } => "exec.timeout",
            Self::MaxNodesExceeded { .. } => "exec.max_nodes",
            Self::Cancelled => "exec.cancelled",
            Self::QueueFull { .. } => "exec.queue_full",
            Self::NodeExecution { .. } => "node.execution_error",
            Self::Host(_) => "host.error",
        }
    }
}

pub type Result<T> = std::result::Result<T, OzflowError>;
