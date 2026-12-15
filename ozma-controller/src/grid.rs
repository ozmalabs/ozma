// SPDX-License-Identifier: AGPL-3.0-only
//! The grid capability (plan node P1), now one entry of the generic
//! selection ([`crate::selection`], [`crate::catalog`]).
//!
//! What remains grid-specific is data: its contract copy
//! (`capabilities/grid/`), the Python worker (`capabilities/grid-python/`,
//! S-grid), the Rust worker binary and in-process factory (`ozma-grid`,
//! R-grid.impl), the legacy location of its storage (`controller/grid_data`)
//! and its legacy exclusion entry (`legacy/split_services.json`:
//! `main.GridService`). P1's `grid` section of the core config is still
//! read, as an alias of `capabilities.grid` (`implementation: rust` with
//! `rust_mode: process | in-process` → `rust-process | rust-inproc`).

pub const GRID_ID: &str = "grid";
