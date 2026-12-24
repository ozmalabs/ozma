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
//! Qualification uses in-process and Unix workers through an ABI 1.6 Host.
//! Effects run only in isolated tests. No production registration is provided.

pub mod abi;
pub mod error;
pub mod fixture;
#[cfg(unix)]
pub mod hls_jobs;
#[cfg(unix)]
pub mod jellyfin;
pub mod m0;
pub mod owner_trace;
pub mod playback;
#[cfg(unix)]
pub mod playback_writer;
#[cfg(unix)]
pub mod receiver;
pub mod sdk;
pub mod shadow;
pub mod trace;
pub mod wire;
