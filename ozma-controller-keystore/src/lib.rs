// SPDX-License-Identifier: AGPL-3.0-only
//! Controller core key store, plan node C4
//! (`docs/controller-capability-migration-plan.md`, Lane C).
//!
//! One Rust owner for controller key operations, compatible with Python key
//! formats so an existing controller's keys load unchanged. During migration,
//! individual file paths may remain shared until their consumers have moved:
//!
//! * [`at_rest`]: `key_at_rest.py` master keys (generated
//!   `state/controller-master.key`, operator key file, passphrase file) and
//!   AES-256-GCM envelopes;
//! * [`zk_store`]: `key_store.py`'s Argon2id-wrapped master (`key_data/key.json`,
//!   blob MAC, lockout state, HKDF subkeys), with [`bip39`];
//! * [`registry`]: the controller identity and mesh CA keys in
//!   `mesh_registry.json`;
//! * [`jwt_ring`]: the JWT key with rotation and overlapping `kid`s;
//!   [`revocation`]: the JWT deny-list;
//! * [`signing`]: `identity.sign` domains; [`secrets`]: the key store root,
//!   secret keys, the sealed-data format and [`secrets::NodeTokenSealer`];
//! * [`handles`], [`service`]: scoped secret handles and the `secrets.*`
//!   and `identity.*` methods of the core contract;
//! * [`mesh_x509`]: the X.509 mesh CA (ECDSA P-256) of `mesh_ca.py`:
//!   rotation with overlap, the `mesh-x509-tbs-v1` and
//!   `mesh-revocation-feed-v1` signing policies, legacy import and export;
//! * [`audit_key`]: the audit HMAC key;
//! * [`rewrap`]: master key rotation with a crash-safe staged rewrite;
//! * [`store`]: [`KeyStore`], tying them together.
//!
//! New formats (sealed data, scoped signing domains, subkeys) use the A6
//! crypto suite (`ozma-crypto-suite`); existing formats keep their exact
//! Python construction.
//!
//! # Key material that leaves the store
//!
//! No capability API returns key bytes; handles carry IDs, and only
//! `seal`/`unseal`/`sign` results cross the contract. Inside the core:
//!
//! * [`audit_key::AuditKey::expose_to_audit_chain`]: the audit HMAC key, to
//!   the audit chain (`ozma_controller_auth::audit`), which computes and
//!   checks the HMACs over entries and head state;
//! * [`secrets::NodeTokenSealer::unseal`] returns a node's bearer token (a
//!   credential, not a key) to the node registry, which compares or
//!   forwards it;
//! * [`zk_store::ExportWords`]: the `key_store.py` master as recovery words,
//!   once, to the operator who initialises an export-method store (as
//!   `init_export` does);
//! * plaintext from `secrets.unseal`, to the capability that sealed it.
//!
//! The JWT, controller identity, mesh CA (both) and root private keys, MAC
//! keys and both master keys never leave the crate, except the operator's
//! reverse export of the X.509 mesh CA to a legacy `OZMA_MESH_CA_DIR`
//! ([`KeyStore::mesh_ca_x509_export`], plaintext PEM as `mesh_ca.py` reads
//! it, for rollback).

pub mod at_rest;
pub mod audit_key;
pub mod bip39;
pub mod error;
pub mod fsio;
pub mod handles;
pub mod jwt_ring;
pub mod mesh_x509;
pub mod pyjson;
pub mod registry;
pub mod revocation;
pub mod rewrap;
pub mod secrets;
pub mod service;
pub mod signing;
pub mod store;
pub mod stream;
pub mod zk_store;
mod util;

pub use at_rest::{KeyPaths, MasterSource, MasterSpec};
pub use error::KeyError;
pub use jwt_ring::{JwtKeyOrigin, JwtKeyRing};
pub use service::{KeystoreService, LeaseSource};
pub use store::{KeyStore, KeyStoreOptions};
