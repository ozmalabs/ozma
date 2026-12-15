// SPDX-License-Identifier: AGPL-3.0-only
//! Controller core auth, plan node C1 (`docs/controller-capability-migration-plan.md`).
//!
//! What `controller/auth.py`, `users.py`, `permissions.py`, `api_origin.py`,
//! `audit_log.py` and the local-login part of `idp.py` did, in the Rust
//! core, compatible with their files and tokens:
//!
//! * [`users`]: the `users.json` store, Argon2id records ([`password`]);
//! * [`keyfile`]: the JWT signing key in `state/controller-jwt.key`
//!   (AES-256-GCM under the controller master key) and, read-only, the
//!   controller identity key in `mesh_registry.json`;
//! * [`jwt`]: Ed25519 JWTs, `kid` and JWKS;
//! * [`scopes`]: roles, scopes and the hierarchy admin ⊇ write ⊇ read;
//! * [`authn`]: request authentication with per-request revalidation
//!   (D3), WireGuard bypass, WebSocket `?token=`, node credentials,
//!   auth-disabled mode, and the `ozma_capability` edge authenticator;
//! * [`api`]: `POST /api/v1/auth/token`, the user routes (D6) and local
//!   login ([`sessions`]);
//! * [`permissions`]: per-node permission levels and the owner-change
//!   check (D11);
//! * [`origin`]: externally advertised API origins;
//! * [`audit`]: the v2 HMAC/SHA-256 audit chain;
//! * [`rpc`]: `users.authenticate`, `users.find`, `users.get` and
//!   `identity.public_keys` of the core contract;
//! * [`legacy_policy`], [`edge`]: the route classes of the `legacy`
//!   capability and the edge step that authenticates for it.
//!
//! [`pyjson`] reproduces CPython's `json.dumps` byte for byte where the
//! Python controller hashes or stores JSON.

pub mod api;
pub mod audit;
pub mod authn;
pub mod edge;
pub mod jwt;
pub mod keyfile;
pub mod legacy_policy;
pub mod origin;
pub mod password;
pub mod permissions;
/// Moved to the key store crate (C4), which writes the same Python JSON forms.
pub use ozma_controller_keystore::pyjson;
pub mod rpc;
pub mod scopes;
pub mod sessions;
pub mod users;

pub use authn::{AuthConfig, CoreAuth, CoreAuthenticator, Identity};
