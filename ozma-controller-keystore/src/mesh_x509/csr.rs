// SPDX-License-Identifier: AGPL-3.0-only
//! Node CSR checks of `mesh_ca.py` (`validate_node_id`, `_load_csr`,
//! `_verify_csr_node`), copied from `ozma-mesh-connect/src/mesh_ca.rs`
//! (R-mesh-connect, `4929e3b60`) with the port's error codes and messages.
//! The capability runs them before it builds a TBS; the core uses the node
//! ID rule in the SAN check of [`super::policy`], and the operator command
//! `ozma-keystore mesh-ca-sign-csr` runs all of them.

use super::feed::CodeError;
use super::x509::{self, Csr, CsrError};
use crate::util::py_strip;

pub const MAX_CSR_BYTES: usize = 64 * 1024;

fn e(code: &str, m: impl Into<String>) -> CodeError {
    CodeError::new(code, m)
}

/// `[a-z0-9]([a-z0-9-]{0,61}[a-z0-9])?`.
pub fn is_node_id(b: &str) -> bool {
    let b = b.as_bytes();
    let ok_char = |c: u8| c.is_ascii_lowercase() || c.is_ascii_digit();
    !b.is_empty() && b.len() <= 63 && ok_char(b[0]) && ok_char(b[b.len() - 1]) && b.iter().all(|&c| ok_char(c) || c == b'-')
}

/// `validate_node_id`: one lowercase DNS label.
pub fn validate_node_id(node_id: &str) -> Result<String, CodeError> {
    let t = py_strip(node_id);
    if !is_node_id(t) {
        return Err(e(
            "mesh_ca_node_id_invalid",
            "mesh node id must be a lowercase DNS label: 1-63 chars, letters digits and hyphens, no leading/trailing hyphen",
        ));
    }
    Ok(t.to_string())
}

/// `_load_csr`.
pub fn load_csr(csr_pem: &str) -> Result<Csr, CodeError> {
    if py_strip(csr_pem).is_empty() {
        return Err(e("mesh_ca_csr_missing", "mesh CA enrollment requires a CSR"));
    }
    if csr_pem.len() > MAX_CSR_BYTES {
        return Err(e("mesh_ca_csr_malformed", "mesh CA CSR exceeds the size limit"));
    }
    let der = x509::pem_block(csr_pem, "CERTIFICATE REQUEST")
        .or_else(|| x509::pem_block(csr_pem, "NEW CERTIFICATE REQUEST"))
        .ok_or_else(|| e("mesh_ca_csr_malformed", "mesh CA CSR is not valid PEM"))?;
    x509::parse_csr(&der).map_err(|err| match err {
        CsrError::Malformed => e("mesh_ca_csr_malformed", "mesh CA CSR is not valid PEM"),
        CsrError::SignatureInvalid => e("mesh_ca_csr_signature_invalid", "mesh CA CSR signature is invalid"),
    })
}

/// `_verify_csr_node`: CN and the single DNS SAN are the node ID.
pub fn verify_csr_node(csr: &Csr, node_id: &str) -> Result<(), CodeError> {
    if csr.common_names != [node_id] {
        return Err(e("mesh_ca_node_mismatch", "mesh CA CSR subject CN does not match the registering node id"));
    }
    let Some((dns, total, _)) = &csr.san else {
        return Err(e("mesh_ca_node_mismatch", "mesh CA CSR must contain a DNS SAN"));
    };
    if dns != &[node_id] {
        return Err(e("mesh_ca_node_mismatch", "mesh CA CSR DNS SAN does not match the registering node id"));
    }
    if *total != 1 {
        return Err(e("mesh_ca_node_mismatch", "mesh CA CSR must contain exactly one DNS SAN"));
    }
    Ok(())
}
