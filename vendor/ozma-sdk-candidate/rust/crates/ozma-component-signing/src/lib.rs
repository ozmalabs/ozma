// SPDX-License-Identifier: MIT
//! Signature profiles, component manifests and signed release verification
//! for Ozma components and capabilities.
//!
//! Algorithms, policy and providers come from `ozma-crypto-suite`. A trust
//! store's [`ozma_crypto_suite::CryptoPolicy`] decides which signatures
//! count; schema 2 envelopes can carry a signature set (primary plus
//! `additional_signatures`) for key rotation and hybrid policies. Existing
//! single-signature schema 2 envelopes are byte-compatible. Legacy v1
//! envelopes need an explicit opt-in. Loading and running components is the
//! runtime's job and is not part of this crate.

#![forbid(unsafe_code)]

pub mod distribution;
pub mod manifest;
pub mod signing;

pub use distribution::{
    CatalogPayload, ComponentReleasePayload, DistributionError, SignedComponentCatalog,
    SignedComponentRelease, VerifiedComponentCatalog, VerifiedComponentRelease,
    DISTRIBUTION_SCHEMA_VERSION, MAX_ARTIFACT_BYTES, MAX_CATALOG_RELEASES, MAX_TARGET_TRIPLE_BYTES,
};
pub use manifest::{
    sha256_hex, validate_component_id, ComponentDependency, ComponentManifest, ComponentOrigin,
};
/// The crypto-suite crate, re-exported so callers use the same version.
pub use ozma_crypto_suite;
pub use signing::{
    canonical_json, decode_hex, decode_signature_hex, encode_hex, ml_dsa_65_public_key,
    sign_ml_dsa_65, v2_signing_message, valid_key_id, verify_signature, Ed25519Signer,
    SignatureAlgorithm, SigningError, SigningTrustStore, TrustLookupError, TrustedSigningKey,
    COMPONENT_DISTRIBUTION_DOMAIN, ED25519_PUBLIC_KEY_BYTES, ED25519_SIGNATURE_BYTES,
    ML_DSA_65_PUBLIC_KEY_BYTES, ML_DSA_65_SIGNATURE_BYTES,
};
