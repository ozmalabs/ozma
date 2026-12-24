// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Contract ABI 1.6 draft gate, adapted from the SDK A4.9 revision 9 draft.
//!
//! The A4.9 SDK candidate declares ABI 1.6 for `http.context.credentials`.
//! This module models only that additive field's gate and stripping rule; it
//! does not change the repository's served ABI or claim host compatibility.

use serde::{Deserialize, Serialize};

use crate::error::ProtocolError;
use crate::wire::HttpContextRecord;

/// Contract ABI major/minor pair.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Abi {
    pub major: u16,
    pub minor: u16,
}

pub const ABI_1_2: Abi = Abi { major: 1, minor: 2 };
pub const ABI_1_5: Abi = Abi { major: 1, minor: 5 };
pub const ABI_1_6: Abi = Abi { major: 1, minor: 6 };

impl Abi {
    pub const fn new(major: u16, minor: u16) -> Self {
        Self { major, minor }
    }
}

/// Revision 9 / ABI 1.6 draft: `http.context.credentials` is available at
/// minor 6 and above on the same major (1).
pub fn supports_ordered_credentials(abi: Abi) -> bool {
    abi.major == 1 && abi.minor >= 6
}

/// The ABI feature list for one HTTP request context, matching the SDK draft
/// `abi16_features`: only the presence of `context.credentials` requires 1.6.
pub fn abi16_features(context: &HttpContextRecord) -> Vec<&'static str> {
    if context.credentials.is_some() {
        vec!["http context credentials"]
    } else {
        Vec::new()
    }
}

/// Reject a context carrying ABI 1.6 features on a connection negotiated below
/// contract ABI 1.6. The error mirrors the draft's `check_abi` wording.
pub fn check_abi_features(abi: Abi, context: &HttpContextRecord) -> Result<(), ProtocolError> {
    let used = abi16_features(context);
    if !used.is_empty() && abi.major == 1 && abi.minor < 6 {
        return Err(ProtocolError::invalid_request(format!(
            "{} needs contract ABI 1.6",
            used.join(", ")
        )));
    }
    if !used.is_empty() && abi.major != 1 {
        return Err(ProtocolError::new(
            crate::error::Fault::Unsupported,
            format!("contract major {} is not 1", abi.major),
        ));
    }
    Ok(())
}

/// What the core sends to a worker that negotiated `abi`: the additive
/// `credentials` list is omitted below ABI 1.6, while the singular
/// `credential` compatibility field (ABI 1.2+) remains the first entry.
pub fn context_at_minor(context: &HttpContextRecord, abi: Abi) -> HttpContextRecord {
    let mut out = context.clone();
    if !supports_ordered_credentials(abi) {
        out.credentials = None;
        if out.credential.is_none() {
            out.credential = context
                .credentials
                .as_ref()
                .and_then(|items| items.first().cloned());
        }
    }
    out
}
