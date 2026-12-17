// SPDX-License-Identifier: MIT
//! Feature-gated implementations of the purpose traits.

#[cfg(feature = "aws-lc-rs")]
pub(crate) mod aws_lc;
pub(crate) mod generic;
#[cfg(feature = "rustcrypto")]
pub(crate) mod rustcrypto;
