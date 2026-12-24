// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Isolated offline contract and parity harness for the upcoming R-media
//! capability contract.
//!
//! This crate is intentionally not a controller worker, host adapter or
//! production edge. It consumes sanitized M0 acceptance vectors and the SDK
//! A4.9 revision-9 (ABI 1.6) draft fixtures, checks wire fidelity, ordered
//! credential extraction/validation/redaction, and compares small playback
//! lifecycle models against the repository Python references.
//!
//! The shadow qualification tests exercise a test-only in-process worker
//! through the real `ozma-capability` host at negotiated contract ABI 1.6,
//! but nothing here is `R-media.impl`, production wiring, separate-process or
//! socket host/worker interoperability, live provider behaviour or cutover
//! readiness.

pub mod abi;
pub mod error;
pub mod fixture;
pub mod m0;
pub mod owner_trace;
pub mod playback;
pub mod sdk;
pub mod shadow;
pub mod trace;
pub mod wire;
