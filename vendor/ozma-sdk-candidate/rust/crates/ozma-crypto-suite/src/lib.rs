// SPDX-License-Identifier: MIT
//! Crypto-agile building blocks shared by Ozma components.
//!
//! The crate keeps three things apart:
//!
//! * the **algorithm registry** ([`Registry`], `org.ozma.crypto-suite/1`):
//!   stable string IDs, compact numeric codes, sizes, class and status, loaded
//!   from data rather than compiled into an enum;
//! * the **policy** ([`CryptoPolicy`], `org.ozma.crypto-policy/1`): which
//!   registered algorithms a verifier or negotiator accepts, in what
//!   preference order and with which signature-set rule;
//! * the **providers** ([`Providers`]): pluggable implementations of the
//!   purpose traits ([`Verifier`], [`Signer`], [`Kem`], [`Aead`], [`Hash`],
//!   [`Kdf`], [`Mac`]). Backends are feature gated (`aws-lc-rs` by default,
//!   `rustcrypto` as an alternative) and callers can register their own,
//!   including [`ExternalSigner`]s backed by an HSM, KMS or TPM.
//!
//! A registry entry without an installed implementation reports
//! [`CryptoError::Unavailable`]; nothing reports success it did not compute.
//! The normative description is `spec/prose/core/crypto-suite.md` in the SDK.

#![forbid(unsafe_code)]

mod backend;
pub mod error;
pub mod hex;
pub mod id;
pub mod message;
pub mod policy;
pub mod providers;
pub mod registry;
pub mod sigset;
pub mod traits;

pub use error::CryptoError;
pub use id::{AlgorithmId, Class, Purpose, Status};
pub use message::{
    algorithm_id_message, canonical_json_rfc8785, composite_component_message, suite_byte_message,
    CanonicalJsonError,
};
pub use policy::{
    negotiation_transcript, CryptoPolicy, LegacyOptIn, NegotiationError, PolicyError, Rule,
    Unusable, Window,
};
pub use providers::{default_providers, Availability, Providers};
pub use registry::{
    default_registry, AlgorithmEntry, Framing, Registry, RegistryError, SigningDomain,
    SigningDomainFormat, Sizes, Transition,
};
pub use sigset::{
    evaluate as evaluate_signature_set, valid_key_id, DomainTrust, EntryOutcome, IgnoredReason,
    SetRejection, SetVerdict, SignatureEntry, TrustError, TrustStore, TrustedKey,
    MAX_SIGNATURE_SET_ENTRIES,
};
pub use traits::{
    Aead, ExternalSigner, ExternalSignerAdapter, Hash, Kdf, Kem, KemEncapsulation, KemKeyPair, Mac,
    Signer, SignerFactory, SignerLocation, Verifier,
};

/// Feature-gated backend constructors, for callers that need one backend
/// explicitly (for example to cross-check two implementations).
pub mod backends {
    #[cfg(feature = "aws-lc-rs")]
    pub use crate::backend::aws_lc::install as install_aws_lc_rs;
    #[cfg(feature = "rustcrypto")]
    pub use crate::backend::rustcrypto::install as install_rustcrypto;
    #[cfg(feature = "rustcrypto")]
    pub use crate::backend::rustcrypto::ml_kem_from_seed;
    #[cfg(feature = "rustcrypto")]
    pub use crate::backend::rustcrypto::xwing_encapsulate_derand;
    #[cfg(feature = "rustcrypto")]
    pub use crate::backend::rustcrypto::xwing_expand_seed;
}
