// SPDX-License-Identifier: AGPL-3.0-only
//! Grid capability in Rust (plan node R-grid.impl): the contract
//! `org.ozma.controller.grid` 1.0 (`capabilities/grid/` in the ozma
//! repository: manifest, `contract.md`, fixtures), implemented with the
//! behaviour of `controller/grid.py` and its handlers in `controller/api.py`,
//! including the nine documented legacy defects (none is marked as an
//! intended fix by the fixtures).
//!
//! * [`capability::GridCapability`]: the [`ozma_capability::Capability`];
//!   run it as a process (`ozma-grid-capability`) or attach it in process.
//! * [`model`]: Desks, claims and Feeds with Python value semantics
//!   ([`pyvalue`]) and output in Python's key order ([`ordered`]).
//! * [`store`] and [`leases`]: `grid_state.json` in the leased storage
//!   directory, fenced by the lease marker; the granted settings, mDNS and
//!   egress leases.
//! * [`health`]: the Desk health loop under the `grid-desks` egress profile.
//! * [`mdns`]: the `_ozma-grid._tcp` announcement.

pub mod capability;
pub mod health;
pub mod leases;
pub mod mdns;
pub mod model;
pub mod ordered;
pub mod pyvalue;
pub mod store;

pub use capability::{GridCapability, GridConfig};
pub use leases::{EgressGrant, LeaseGrant, LeaseMarker};

/// Capability ID of the grid manifest.
pub const CAPABILITY_ID: &str = "grid";
