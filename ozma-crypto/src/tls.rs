// SPDX-License-Identifier: AGPL-3.0-only
//! TLS key-establishment profiles for Ozma-controlled QUIC endpoints.

use std::sync::Arc;

use rustls::crypto::{aws_lc_rs, CryptoProvider};

/// TLS 1.3 key-establishment profile using the RFC 10024 X25519MLKEM768 group.
/// Callers still choose their own certificate trust policy and must require TLS 1.3.
pub fn hybrid_v1_provider() -> Arc<CryptoProvider> {
    let mut provider = aws_lc_rs::default_provider();
    provider.kx_groups = vec![aws_lc_rs::kx_group::X25519MLKEM768];
    Arc::new(provider)
}
