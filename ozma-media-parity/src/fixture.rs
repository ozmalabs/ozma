// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
//! Local fixture path helpers. Required inputs stay inside the Ozma checkout;
//! the external SDK checkout is consulted only when explicitly requested by
//! `OZMA_SDK_COHERENCE`. No network or provider access is possible here.

use std::fs;
use std::path::{Path, PathBuf};

use serde::de::DeserializeOwned;

use crate::error::HarnessError;
use crate::wire::parse_strict;

/// Repository root containing this standalone harness (`ozma-integration-...`).
pub fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("ozma-media-parity has a repository parent")
        .to_path_buf()
}

/// Path to the authoritative sanitized M0 `rust-wire-parity.json`.
pub fn m0_source_path() -> PathBuf {
    repo_root().join("docs/media-migration/m0/fixtures/rust-wire-parity.json")
}

/// Path to the generated/copied capability fixture (known stale until the
/// contract owner refreshes provenance; read only to detect drift).
pub fn m0_copied_path() -> PathBuf {
    repo_root().join("capabilities/media/fixtures/m0/rust-wire-parity.json")
}

/// Existing sanitized vendored revision-9 credential context in the
/// production capability crate (required for the default offline run).
pub fn vendored_sdk_revision9_path() -> PathBuf {
    repo_root().join("ozma-capability/tests/fixtures/sdk-capability-wire-revision9.json")
}

/// Minimal verbatim SDK schema/prose excerpts with hash provenance, stored in
/// the harness so the default run does not require a sibling SDK checkout.
pub fn sdk_excerpts_path() -> PathBuf {
    harness_path("fixtures/sdk-capability-revision9-excerpts.json")
}

/// Optional external SDK checkout, selected only when `OZMA_SDK_COHERENCE` is
/// set. No sibling-directory fallback exists, so a clean standalone checkout
/// never reaches outside the repository unless explicitly requested.
pub fn external_sdk_root() -> Option<PathBuf> {
    std::env::var_os("OZMA_SDK_COHERENCE").map(PathBuf::from)
}

pub fn harness_path(relative: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join(relative)
}

pub fn read_text(path: &Path) -> Result<String, HarnessError> {
    fs::read_to_string(path)
        .map_err(|error| HarnessError::new(format!("read {}: {error}", path.display())))
}

/// Read and strict-parse any local JSON file.
pub fn parse_json_file<T: DeserializeOwned>(path: &Path) -> Result<T, HarnessError> {
    let text = read_text(path)?;
    parse_strict(&text)
}
