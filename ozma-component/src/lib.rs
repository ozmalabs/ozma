//! Kernel-style dynamic, versioned, third-party-capable component system for Ozma.

pub const CORE_ABI_VERSION: u32 = 1;
pub const CORE_VERSION: &str = env!("CARGO_PKG_VERSION");

pub mod distribution;
pub mod dynamic;
pub mod manifest;
pub mod registry;
pub mod signing;
pub mod update_contract;

pub use distribution::{
    CatalogPayload, ComponentReleasePayload, DistributionError, SignedComponentCatalog,
    SignedComponentRelease, VerifiedComponentCatalog, VerifiedComponentRelease, MAX_ARTIFACT_BYTES,
    MAX_CATALOG_RELEASES, MAX_TARGET_TRIPLE_BYTES,
};
pub use dynamic::{
    DynamicLibraryDriver, OzmaComponentEntryFn, OzmaComponentV1, DEFAULT_ENTRYPOINT,
};
pub use manifest::{sha256_hex, ComponentDependency, ComponentManifest, ComponentOrigin};
pub use registry::{
    ComponentContext, ComponentDriver, ComponentError, ComponentInfo, ComponentRegistry,
    ThirdPartyPolicy,
};
pub use signing::{
    canonical_json, decode_hex, decode_signature_hex, encode_hex, ml_dsa_65_public_key,
    sign_ml_dsa_65, v2_signing_message, verify_signature, SignatureAlgorithm, SigningError,
    SigningTrustStore, TrustLookupError, TrustedSigningKey, ML_DSA_65_PUBLIC_KEY_BYTES,
    ML_DSA_65_SIGNATURE_BYTES,
};
