// SPDX-License-Identifier: AGPL-3.0-only
//! Faults and the one fault → HTTP mapping.
//!
//! Faults are the OzmaOS broker values ([`BrokerFault`]). The core maps them to
//! HTTP once, at the edge ([`http_status`]), and nowhere else.

pub use ozma_broker_contracts::BrokerFault as Fault;
use serde_json::{json, Value};

/// Every fault, in the order of the wire schema's `fault` enum.
pub const FAULTS: [Fault; 9] = [
    Fault::InvalidRequest,
    Fault::Denied,
    Fault::Unsupported,
    Fault::Conflict,
    Fault::NotFound,
    Fault::ResourceExhausted,
    Fault::Unavailable,
    Fault::BackendUnavailable,
    Fault::Uncertain,
];

/// Wire name of a fault (`snake_case`).
pub fn fault_name(fault: Fault) -> &'static str {
    match fault {
        Fault::InvalidRequest => "invalid_request",
        Fault::Denied => "denied",
        Fault::Unsupported => "unsupported",
        Fault::Conflict => "conflict",
        Fault::NotFound => "not_found",
        Fault::ResourceExhausted => "resource_exhausted",
        Fault::Unavailable => "unavailable",
        Fault::BackendUnavailable => "backend_unavailable",
        Fault::Uncertain => "uncertain",
    }
}

/// Parse a wire fault name. Unknown names are `None`.
pub fn parse_fault(name: &str) -> Option<Fault> {
    FAULTS.iter().copied().find(|f| fault_name(*f) == name)
}

/// The HTTP status the core's edge returns for a fault. This is the only
/// place a fault becomes an HTTP status.
pub fn http_status(fault: Fault) -> u16 {
    match fault {
        Fault::InvalidRequest => 400,
        Fault::Denied => 403,
        Fault::NotFound => 404,
        Fault::Conflict => 409,
        Fault::ResourceExhausted => 429,
        Fault::Unsupported => 501,
        Fault::BackendUnavailable => 502,
        Fault::Unavailable => 503,
        Fault::Uncertain => 504,
    }
}

/// The error body for a fault: `{"detail": "<fault>"}`.
pub fn error_body(fault: Fault) -> Value {
    json!({ "detail": fault_name(fault) })
}

/// A fault with a human-readable detail for logs. Only the fault crosses the
/// wire; the detail never does.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{}: {detail}", fault_name(*.fault))]
pub struct FaultError {
    pub fault: Fault,
    pub detail: String,
    /// ABI 1.3 fault code (`[a-z0-9_.]{1,64}`), sent beside the fault on a
    /// 1.3 connection only. The detail never crosses the wire; the code does.
    pub code: Option<String>,
}

impl FaultError {
    pub fn new(fault: Fault, detail: impl Into<String>) -> Self {
        Self {
            fault,
            detail: detail.into(),
            code: None,
        }
    }

    /// Attach a fault code. One that breaks the grammar is never sent.
    pub fn with_code(mut self, code: impl Into<String>) -> Self {
        self.code = Some(code.into());
        self
    }
}

impl From<FaultError> for crate::wire::WireFault {
    fn from(e: FaultError) -> Self {
        match e.code {
            Some(c) => crate::wire::WireFault::coded(e.fault, c),
            None => e.fault.into(),
        }
    }
}

impl From<crate::wire::WireFault> for FaultError {
    fn from(w: crate::wire::WireFault) -> Self {
        let mut e = FaultError::from(w.fault);
        e.code = w.code;
        e
    }
}

impl From<Fault> for FaultError {
    fn from(fault: Fault) -> Self {
        Self::new(fault, fault_name(fault))
    }
}

/// Shorthand for building a [`FaultError`].
pub fn fault(fault: Fault, detail: impl Into<String>) -> FaultError {
    FaultError::new(fault, detail)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mapping_is_total_and_injective() {
        let mut statuses: Vec<u16> = FAULTS.iter().map(|f| http_status(*f)).collect();
        statuses.sort_unstable();
        statuses.dedup();
        assert_eq!(statuses.len(), FAULTS.len());
        assert!(statuses.iter().all(|s| (400..=599).contains(s)));
        assert!(!statuses.contains(&413));
        for f in FAULTS {
            assert_eq!(parse_fault(fault_name(f)), Some(f));
        }
    }
}
