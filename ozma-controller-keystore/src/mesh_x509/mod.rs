// SPDX-License-Identifier: AGPL-3.0-only
//! The X.509 mesh CA of `mesh_ca.py` in the core (plan node C4.1).
//!
//! The CA key (ECDSA P-256) never leaves the key store; mesh-connect builds
//! the to-be-signed certificates and revocation bodies and the core signs
//! them after checking them:
//!
//! * [`x509`]: a verbatim copy of `ozma-mesh-connect/src/x509.rs`
//!   (R-mesh-connect `4929e3b60`, SHA-256 [`X509_RS_SHA256`]; a unit test
//!   fails if the copy changes, so it is synced, never edited here). It
//!   builds the CA certificate exactly as the port's mock core and
//!   `_generate_ca_pair` do, and holds the port's `leaf_tbs_policy`.
//! * [`policy`]: `mesh-x509-tbs-v1` = the port's policy plus the core's rules.
//! * [`feed`]: `mesh-revocation-feed-v1` = the port's (and Python's)
//!   canonical body, byte for byte.
//! * [`csr`]: the port's node CSR checks.
//! * [`ca`]: the CA at rest, rotation with overlap, recovery, and import and
//!   export of the legacy `OZMA_MESH_CA_DIR`.

pub mod ca;
pub mod csr;
pub mod feed;
pub mod policy;
pub mod x509;

use serde_json::Value;

pub use ca::{CaState, Imported, Recovery, RotationResult};

/// SHA-256 of `ozma-mesh-connect/src/x509.rs` at `4929e3b60`.
pub const X509_RS_SHA256: &str = "f7758f536e4afb343f218a6bb41f205bc95c83bd6cdb27a7e1e2b9505cd0bada";

/// `mesh_ca._format_timestamp` of a whole second.
pub fn format_timestamp(secs: i64) -> String {
    crate::util::rfc3339(secs)
}

/// `mesh_revocations.parse_timestamp`, to epoch seconds with the fraction.
pub fn parse_timestamp(s: &str) -> Option<f64> {
    crate::util::parse_rfc3339_frac(s)
}

/// Signing domains.
pub const DOMAIN_TBS: &str = "mesh-x509-tbs-v1";
pub const DOMAIN_FEED: &str = "mesh-revocation-feed-v1";

/// Configuration, resolved like `config.py` resolves `OZMA_MESH_CA_*`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MeshCaX509Options {
    /// Serve the X.509 mesh CA (`OZMA_MESH_CA_ENABLED`; unset: enabled when
    /// `OZMA_MESH_CA_DIR` is set).
    pub enabled: bool,
    /// The legacy directory imported on first use when the store has no CA
    /// (`OZMA_MESH_CA_DIR`, or `<controller>/mesh_ca` as `DEFAULT_CA_DIR`).
    pub legacy_dir: Option<std::path::PathBuf>,
    /// Create a CA on first use when neither the store nor the legacy
    /// directory has one (as `MeshCaIssuer.initialise`).
    pub create_if_missing: bool,
}

impl MeshCaX509Options {
    pub fn from_env(controller_dir: &std::path::Path) -> Self {
        let dir = std::env::var("OZMA_MESH_CA_DIR").unwrap_or_default();
        let dir = dir.trim();
        let enabled = match std::env::var("OZMA_MESH_CA_ENABLED") {
            Ok(v) => ["1", "true", "yes", "on"].contains(&v.to_lowercase().as_str()),
            Err(_) => !dir.is_empty(),
        };
        let legacy_dir = Some(if dir.is_empty() { controller_dir.join("mesh_ca") } else { std::path::PathBuf::from(dir) });
        Self { enabled, legacy_dir: legacy_dir.filter(|_| enabled), create_if_missing: enabled }
    }

    /// Enabled, no legacy directory, no creation (operator commands).
    pub fn existing_only() -> Self {
        Self { enabled: true, legacy_dir: None, create_if_missing: false }
    }
}

/// One CA as `identity.public_keys` lists it.
#[derive(Debug, Clone, PartialEq)]
pub struct X509Key {
    pub key_id: String,
    pub spki_der: Vec<u8>,
    pub certificate_der: Vec<u8>,
    pub current: bool,
    pub not_after: i64,
    /// Previous CA only: the overlap deadline as written, and whether its key signs.
    pub overlap_until: Option<String>,
    pub can_sign: bool,
}

/// `MeshCaIssuer.sign_revocation_feed` through `sign`: the current CA
/// signs, and during an active overlap the previous CA signs its own body
/// too (`signatures`), as the port's `mesh_ca::sign_feed` does.
pub fn build_feed(
    keys: &[X509Key],
    entries: &[feed::RevocationEntry],
    ttl_seconds: i64,
    now: i64,
    mut sign: impl FnMut(&str, &[u8]) -> Result<Vec<u8>, crate::KeyError>,
) -> Result<Value, crate::KeyError> {
    if !(1..=feed::MAX_FEED_TTL_SECONDS).contains(&ttl_seconds) {
        return Err(crate::KeyError::Invalid(format!("revocation feed TTL must be between 1 and {} seconds", feed::MAX_FEED_TTL_SECONDS)));
    }
    let current = keys.iter().find(|k| k.current).ok_or_else(|| crate::KeyError::Missing("no mesh CA".into()))?;
    let (issued_at, expires_at) = (crate::util::rfc3339(now), crate::util::rfc3339(now + ttl_seconds));
    let body = |kid: &str| feed::canonical_body(&issued_at, &expires_at, kid, entries).map_err(|e| crate::KeyError::Invalid(e.message));
    let payload = body(&current.key_id)?;
    let primary = feed::signature_entry(&payload, &current.key_id, &sign(&current.key_id, &payload)?);
    let mut all = vec![primary.clone()];
    for p in keys.iter().filter(|k| !k.current && k.can_sign) {
        let pp = body(&p.key_id)?;
        all.push(feed::signature_entry(&pp, &p.key_id, &sign(&p.key_id, &pp)?));
    }
    Ok(feed::build_feed(&issued_at, &expires_at, &primary, &payload, all))
}

#[cfg(test)]
mod tests {
    #[test]
    fn x509_rs_is_the_ports_file() {
        assert_eq!(
            crate::util::sha256_hex(include_bytes!("x509.rs")),
            super::X509_RS_SHA256,
            "src/mesh_x509/x509.rs differs from ozma-mesh-connect's x509.rs: change it there and copy it, do not edit the copy"
        );
    }
}
